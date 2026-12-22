//! Claude Code's structured mode (`claude -p --input-format stream-json --output-format
//! stream-json`): one JSON message per line in both directions. Checked with 2.1.352. Questions
//! for permission arrive only with `--permission-prompt-tool stdio`, which `--help` does not list.

use super::steps;
use super::timeline::Timeline;
use super::{Out, deny_text};
use runwick_core::api::chat::{Answer, Ask, AskEnd, Body, ChatImage, Choice, Question, StepState, Turn};
use serde_json::{Value, json};
use std::collections::HashMap;
use uuid::Uuid;

pub const ARGS: [&str; 9] = [
    "-p",
    "--input-format",
    "stream-json",
    "--output-format",
    "stream-json",
    "--verbose",
    "--include-partial-messages",
    "--permission-prompt-tool",
    "stdio",
];

const ASKS_PERSON: &str = "AskUserQuestion";

#[derive(Default)]
pub struct Claude {
    /// The answer that is being written.
    open: Option<u64>,
    /// Tool calls by the CLI's id.
    steps: HashMap<String, u64>,
    asks: HashMap<Uuid, Pending>,
    stops: u64,
}

struct Pending {
    request: String,
    input: Value,
}

impl Claude {
    pub fn start(&self) -> Vec<Value> {
        vec![json!({"type": "control_request", "request_id": "start",
            "request": {"subtype": "initialize", "hooks": null}})]
    }

    pub fn say(&mut self, text: &str, images: &[ChatImage]) -> Vec<Value> {
        self.open = None;
        let content = if images.is_empty() {
            json!(text)
        } else {
            let text = Some(json!({"type": "text", "text": text})).filter(|_| !text.is_empty());
            let image = |i: &ChatImage| {
                json!({"type": "image",
                    "source": {"type": "base64", "media_type": i.media_type, "data": i.data}})
            };
            text.into_iter().chain(images.iter().map(image)).collect()
        };
        vec![json!({"type": "user", "message": {"role": "user", "content": content},
            "parent_tool_use_id": null, "session_id": ""})]
    }

    pub fn stop(&mut self) -> Vec<Value> {
        self.stops += 1;
        vec![json!({"type": "control_request", "request_id": format!("stop-{}", self.stops),
            "request": {"subtype": "interrupt"}})]
    }

    pub fn answer(&mut self, ask: &Ask, answer: &Answer) -> Vec<Value> {
        let Some(Pending { request, mut input }) = self.asks.remove(&ask.id) else { return Vec::new() };
        let decision = match answer {
            Answer::Allow | Answer::AllowAlways => json!({"behavior": "allow", "updatedInput": input}),
            Answer::Deny => json!({"behavior": "deny", "message": deny_text()}),
            Answer::Choose(chosen) => {
                let answers: serde_json::Map<String, Value> =
                    ask.questions.iter().zip(chosen).map(|(q, a)| (q.text.clone(), a.join(", ").into())).collect();
                input["answers"] = answers.into();
                json!({"behavior": "allow", "updatedInput": input})
            }
        };
        vec![json!({"type": "control_response",
            "response": {"subtype": "success", "request_id": request, "response": decision}})]
    }

    pub fn line(&mut self, t: &mut Timeline, v: &Value) -> Out {
        // What a helper of the AI writes is a part of the step that started it.
        let inner = v["parent_tool_use_id"].is_string();
        let mut out = Out::default();
        match v["type"].as_str().unwrap_or("") {
            "control_response" if v["response"]["request_id"] == "start" => out.ready = true,
            "stream_event" if !inner => self.partial(t, &v["event"]),
            "assistant" if !inner => self.message(t, &v["message"]),
            "user" if !inner => self.results(t, &v["message"]["content"]),
            "result" => self.result(t, v),
            "control_request" => out.send = self.request(t, v),
            "control_cancel_request" => {
                let request = v["request_id"].as_str().unwrap_or("");
                if let Some(id) = self.asks.iter().find(|(_, p)| p.request == request).map(|(id, _)| *id) {
                    self.asks.remove(&id);
                    t.end_ask(id, AskEnd::Gone, Vec::new());
                }
            }
            "system" if v["subtype"] == "compact_boundary" => {
                t.note("대화가 길어져 앞부분을 줄여서 이어 가요", false);
            }
            "rate_limit_event" if v["rate_limit_info"]["status"] == "rejected" => {
                let until =
                    v["rate_limit_info"]["resetsAt"].as_i64().and_then(|s| chrono::DateTime::from_timestamp(s, 0));
                let until =
                    until.map(|u| u.with_timezone(&chrono::Local).format(" · %-m월 %-d일 %H:%M부터 다시 쓸 수 있어요"));
                t.note(
                    format!("Claude Code 사용 한도에 닿았어요{}", until.map(|u| u.to_string()).unwrap_or_default()),
                    true,
                );
            }
            _ => {}
        }
        out
    }

    /// The CLI can begin a turn by itself, when something it left running has ended.
    fn works(t: &mut Timeline) {
        if t.turn() == Turn::Idle {
            t.set_turn(Turn::Working);
        }
    }

    fn partial(&mut self, t: &mut Timeline, event: &Value) {
        match event["type"].as_str().unwrap_or("") {
            "message_start" => {
                Self::works(t);
                self.open = None;
            }
            "content_block_start" => self.open = None,
            "content_block_delta" if event["delta"]["type"] == "text_delta" => {
                let text = event["delta"]["text"].as_str().unwrap_or("");
                match self.open {
                    Some(id) => t.grow(id, text),
                    None if text.trim().is_empty() => {}
                    None => self.open = Some(t.push(Body::Answer { text: text.into() })),
                }
            }
            _ => {}
        }
    }

    /// A finished block: the whole of the text that came in parts, or a tool call.
    fn message(&mut self, t: &mut Timeline, message: &Value) {
        Self::works(t);
        for block in message["content"].as_array().into_iter().flatten() {
            match block["type"].as_str().unwrap_or("") {
                "text" => {
                    let text = block["text"].as_str().unwrap_or("");
                    match self.open.take() {
                        Some(id) => t.settle(id, text),
                        None if text.trim().is_empty() => {}
                        None => {
                            t.push(Body::Answer { text: text.into() });
                        }
                    }
                }
                "tool_use" => {
                    let name = block["name"].as_str().unwrap_or("");
                    if name == ASKS_PERSON {
                        continue;
                    }
                    let (title, detail) = steps::claude(name, &block["input"]);
                    let detail = steps::head(&detail, steps::SHOWN);
                    let id = t.push(Body::Step { title, detail, output: String::new(), state: StepState::Running });
                    self.steps.insert(block["id"].as_str().unwrap_or("").into(), id);
                }
                _ => {}
            }
        }
    }

    fn results(&mut self, t: &mut Timeline, content: &Value) {
        for block in content.as_array().into_iter().flatten().filter(|b| b["type"] == "tool_result") {
            let Some(id) = block["tool_use_id"].as_str().and_then(|id| self.steps.remove(id)) else { continue };
            let failed = block["is_error"].as_bool().unwrap_or(false);
            let text = match &block["content"] {
                Value::String(s) => s.clone(),
                parts => {
                    let texts = parts.as_array().into_iter().flatten().filter_map(|p| p["text"].as_str());
                    texts.collect::<Vec<_>>().join("\n")
                }
            };
            t.edit(id, |body| {
                let Body::Step { output, state, .. } = body else { return false };
                *output = steps::head(text.trim_end(), steps::SHOWN);
                *state = if failed { StepState::Failed } else { StepState::Done };
                true
            });
        }
    }

    fn result(&mut self, t: &mut Timeline, v: &Value) {
        let text = v["result"].as_str().unwrap_or("").trim();
        if t.turn() == Turn::Stopping {
            t.note("답을 멈췄어요", false);
        } else if v["is_error"].as_bool().unwrap_or(false) || v["subtype"] != "success" {
            let errors: Vec<&str> = v["errors"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
            let why = if text.is_empty() { errors.join("\n") } else { text.to_string() };
            let shown = t.items().iter().rev().any(|i| matches!(&i.body, Body::Answer { text } if text.trim() == why));
            if !shown {
                let why = if why.is_empty() { "답을 끝내지 못했어요".into() } else { why };
                t.note(why, true);
            }
        } else if !text.is_empty() && !t.answered() {
            t.push(Body::Answer { text: text.into() });
        }
        (self.open, self.steps) = (None, HashMap::new());
        self.asks.clear();
        t.close();
    }

    fn request(&mut self, t: &mut Timeline, v: &Value) -> Vec<Value> {
        let (request, what) = (v["request_id"].as_str().unwrap_or(""), &v["request"]);
        if what["subtype"] != "can_use_tool" {
            // Without an answer the CLI would wait for ever.
            return vec![json!({"type": "control_response", "response":
                {"subtype": "error", "request_id": request, "error": "not supported by this client"}})];
        }
        let (tool, input) = (what["tool_name"].as_str().unwrap_or(""), what["input"].clone());
        let questions = if tool == ASKS_PERSON { questions(&input) } else { Vec::new() };
        let (title, text) =
            if questions.is_empty() { steps::claude_whole(tool, &input) } else { ("질문".into(), String::new()) };
        let reason = input["description"].as_str().filter(|_| tool == "Bash").map(str::to_string);
        let id = Uuid::new_v4();
        self.asks.insert(id, Pending { request: request.into(), input });
        t.push(Body::Ask(Ask { id, title, text, reason, always: None, questions, end: None, chosen: Vec::new() }));
        Vec::new()
    }
}

fn questions(input: &Value) -> Vec<Question> {
    let text = |v: &Value| v.as_str().unwrap_or("").to_string();
    let choice = |o: &Value| Choice { label: text(&o["label"]), description: text(&o["description"]) };
    let list = |v: &Value| v.as_array().cloned().unwrap_or_default();
    list(&input["questions"])
        .iter()
        .map(|q| Question {
            text: text(&q["question"]),
            choices: list(&q["options"]).iter().map(choice).collect(),
            multiple: q["multiSelect"].as_bool().unwrap_or(false),
            secret: false,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Feed what a real run wrote, in its order.
    fn feed(c: &mut Claude, t: &mut Timeline, lines: &[Value]) -> Vec<Value> {
        lines.iter().flat_map(|l| c.line(t, l).send).collect()
    }

    fn event(event: Value) -> Value {
        json!({"type": "stream_event", "event": event, "parent_tool_use_id": null})
    }

    fn delta(text: &str) -> Value {
        event(json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": text}}))
    }

    fn assistant(block: Value) -> Value {
        json!({"type": "assistant", "message": {"id": "m", "content": [block]}, "parent_tool_use_id": null})
    }

    fn done(text: &str) -> Value {
        json!({"type": "result", "subtype": "success", "is_error": false, "result": text})
    }

    fn working() -> (Claude, Timeline) {
        let mut t = Timeline::new();
        t.push(Body::Sent { text: "q".into(), by_runwick: false, images: 0 });
        t.set_turn(Turn::Working);
        (Claude::default(), t)
    }

    fn bodies(t: &Timeline) -> Vec<&Body> {
        t.items().iter().skip(1).map(|i| &i.body).collect()
    }

    fn ask(tool: &str, input: Value) -> Value {
        json!({"type": "control_request", "request_id": "r1",
            "request": {"subtype": "can_use_tool", "tool_name": tool, "input": input}})
    }

    #[test]
    fn an_answer_grows_and_its_steps_get_their_results() {
        let (mut c, mut t) = working();
        feed(
            &mut c,
            &mut t,
            &[
                event(json!({"type": "message_start"})),
                event(json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text"}})),
                delta("찾아"),
                delta("볼게요."),
            ],
        );
        assert!(matches!(bodies(&t)[..], [Body::Answer { text }] if text == "찾아볼게요."));
        feed(
            &mut c,
            &mut t,
            &[
                assistant(json!({"type": "text", "text": "찾아볼게요."})),
                event(json!({"type": "content_block_stop", "index": 0})),
                event(json!({"type": "content_block_start", "index": 1, "content_block": {"type": "tool_use"}})),
                assistant(json!({"type": "tool_use", "id": "t1", "name": "Bash", "input": {"command": "ls"}})),
                event(json!({"type": "content_block_stop", "index": 1})),
            ],
        );
        assert!(matches!(bodies(&t)[1], Body::Step { state: StepState::Running, .. }));
        feed(
            &mut c,
            &mut t,
            &[
                json!({"type": "user", "message": {"content": [{"type": "tool_result", "tool_use_id": "t1", "content": "a.rs\n"}]}}),
                event(json!({"type": "message_start"})),
                delta("하나 있어요"),
                assistant(json!({"type": "text", "text": "하나 있어요."})),
                done("하나 있어요."),
            ],
        );
        let Body::Step { output, state, detail, .. } = bodies(&t)[1] else { panic!() };
        assert_eq!((output.as_str(), *state, detail.as_str()), ("a.rs", StepState::Done, "ls"));
        assert!(matches!(bodies(&t)[2], Body::Answer { text } if text == "하나 있어요."));
        assert_eq!((bodies(&t).len(), t.turn()), (3, Turn::Idle));
    }

    #[test]
    fn what_a_helper_writes_is_not_an_answer() {
        let (mut c, mut t) = working();
        let mut inner = assistant(json!({"type": "text", "text": "helper"}));
        inner["parent_tool_use_id"] = "t1".into();
        feed(&mut c, &mut t, &[inner]);
        assert!(bodies(&t).is_empty());
    }

    #[test]
    fn permission_is_asked_whole_and_answered() {
        let (mut c, mut t) = working();
        let input = json!({"command": "touch a\ntouch b", "description": "Make files", "run_in_background": true});
        assert!(feed(&mut c, &mut t, &[ask("Bash", input.clone())]).is_empty());
        let (a, _) = t.open_ask().unwrap();
        assert_eq!(a.text, "touch a\ntouch b\n\nrun_in_background: true");
        assert_eq!(a.reason.as_deref(), Some("Make files"));
        let a = a.clone();
        let sent = c.answer(&a, &Answer::Allow);
        assert_eq!(sent[0]["response"]["request_id"], "r1");
        assert_eq!(sent[0]["response"]["response"], json!({"behavior": "allow", "updatedInput": input}));
        assert!(c.answer(&a, &Answer::Allow).is_empty(), "answered once");

        feed(&mut c, &mut t, &[ask("Write", json!({"file_path": "/x", "content": "y"}))]);
        let a = t.items().iter().rev().find_map(|i| if let Body::Ask(a) = &i.body { Some(a.clone()) } else { None });
        let sent = c.answer(&a.unwrap(), &Answer::Deny);
        assert_eq!(sent[0]["response"]["response"]["behavior"], "deny");
    }

    #[test]
    fn a_choice_goes_back_with_the_question() {
        let (mut c, mut t) = working();
        let input = json!({"questions": [
            {"question": "색?", "header": "h", "options": [{"label": "빨강", "description": "d"}, {"label": "파랑", "description": ""}], "multiSelect": true},
        ]});
        feed(&mut c, &mut t, &[ask("AskUserQuestion", input)]);
        let a = t.open_ask().unwrap().0.clone();
        assert!(a.questions[0].multiple && a.questions[0].choices[1].label == "파랑");
        let sent = c.answer(&a, &Answer::Choose(vec![vec!["빨강".into(), "파랑".into()]]));
        assert_eq!(sent[0]["response"]["response"]["updatedInput"]["answers"], json!({"색?": "빨강, 파랑"}));
    }

    #[test]
    fn a_question_the_cli_takes_back_waits_no_more() {
        let (mut c, mut t) = working();
        feed(&mut c, &mut t, &[ask("Bash", json!({"command": "x"}))]);
        feed(&mut c, &mut t, &[json!({"type": "control_cancel_request", "request_id": "r1"})]);
        assert!(t.open_ask().is_none());
    }

    #[test]
    fn an_unknown_request_is_refused_and_not_left_open() {
        let (mut c, mut t) = working();
        let sent = feed(
            &mut c,
            &mut t,
            &[json!({"type": "control_request", "request_id": "r9", "request": {"subtype": "hook_callback"}})],
        );
        assert_eq!(
            (&sent[0]["response"]["subtype"], &sent[0]["response"]["request_id"]),
            (&json!("error"), &json!("r9"))
        );
    }

    #[test]
    fn a_stopped_answer_is_no_error_and_a_failed_one_is() {
        let (mut c, mut t) = working();
        feed(
            &mut c,
            &mut t,
            &[delta("길게"), assistant(json!({"type": "tool_use", "id": "t1", "name": "Bash", "input": {}}))],
        );
        t.set_turn(Turn::Stopping);
        let aborted =
            json!({"type": "result", "subtype": "error_during_execution", "is_error": true, "errors": ["aborted"]});
        feed(&mut c, &mut t, std::slice::from_ref(&aborted));
        assert!(matches!(bodies(&t).last(), Some(Body::Note { error: false, .. })));
        assert!(matches!(bodies(&t)[1], Body::Step { state: StepState::Failed, .. }));
        assert_eq!(t.turn(), Turn::Idle);

        let (mut c, mut t) = working();
        feed(&mut c, &mut t, &[aborted]);
        assert!(matches!(bodies(&t)[..], [Body::Note { text, error: true }] if text == "aborted"));
        // The CLI writes some failures as an answer as well: they are shown once.
        let (mut c, mut t) = working();
        let login = "Please run /login";
        feed(
            &mut c,
            &mut t,
            &[
                assistant(json!({"type": "text", "text": login})),
                json!({"type": "result", "subtype": "success", "is_error": true, "result": login}),
            ],
        );
        assert_eq!(bodies(&t).len(), 1);
    }

    #[test]
    fn what_only_the_result_says_is_shown() {
        let (mut c, mut t) = working();
        feed(&mut c, &mut t, &[done("command output")]);
        assert!(matches!(bodies(&t)[..], [Body::Answer { text }] if text == "command output"));
    }

    #[test]
    fn images_stand_after_the_text() {
        let image = ChatImage { media_type: "image/png".into(), data: "AAAA".into() };
        let block = json!({"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "AAAA"}});
        let content =
            |text: &str, images: &[ChatImage]| Claude::default().say(text, images)[0]["message"]["content"].clone();
        assert_eq!(content("q", &[]), json!("q"));
        assert_eq!(content("q", std::slice::from_ref(&image)), json!([{"type": "text", "text": "q"}, block]));
        assert_eq!(content("", &[image]), json!([block]), "an empty text is refused");
    }
}
