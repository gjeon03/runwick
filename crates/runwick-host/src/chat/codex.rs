//! Codex's structured mode (`codex app-server`): JSON-RPC messages, one per line. Written against
//! the schema and the handshake of codex-cli 0.177.4.

use super::steps;
use super::timeline::Timeline;
use super::{Out, deny_text};
use runwick_core::api::chat::{Answer, Ask, AskEnd, Body, ChatImage, Choice, Question, StepState, Turn};
use serde_json::{Value, json};
use std::collections::HashMap;
use uuid::Uuid;

const START: &str = "start";
const ACCOUNT: &str = "account";
const THREAD: &str = "thread";
const TURN: &str = "turn";
const STOP: &str = "stop";

pub const LOGIN: &str = "Codex 로그인이 필요해요. 터미널에서 codex login을 실행한 뒤 다시 보내 주세요.";

pub struct Codex {
    cwd: String,
    /// The conversation to go on with.
    resume: Option<String>,
    guidance: Option<String>,
    thread: Option<String>,
    turn: Option<String>,
    /// Sent by the person before the conversation was open.
    waiting: Vec<(String, Vec<ChatImage>)>,
    /// Stop asked before the turn had its id.
    stop: bool,
    /// Answers and steps by the CLI's id.
    items: HashMap<String, u64>,
    /// What a file change does, whole: the request for permission names only its id.
    changes: HashMap<String, String>,
    asks: HashMap<Uuid, Pending>,
    ask_first: bool,
    /// Whether this process has a login that works; unknown until it says so. It never notices one
    /// that is made while it runs.
    pub login: Option<bool>,
}

struct Pending {
    request: Value,
    kind: Kind,
}

enum Kind {
    /// A command or a file change; with the rule that would allow more like it.
    Decision(Option<Value>),
    Permissions(Value),
    /// The ids of the questions.
    Questions(Vec<String>),
}

impl Codex {
    pub fn new(cwd: String, resume: Option<String>, guidance: Option<String>, ask_first: bool) -> Self {
        Self {
            cwd,
            resume,
            guidance,
            thread: None,
            turn: None,
            waiting: Vec::new(),
            stop: false,
            items: HashMap::new(),
            changes: HashMap::new(),
            asks: HashMap::new(),
            ask_first,
            login: None,
        }
    }

    pub fn start(&self) -> Vec<Value> {
        let client = json!({"name": "runwick", "title": "Runwick", "version": env!("CARGO_PKG_VERSION")});
        vec![json!({"id": START, "method": "initialize", "params": {"clientInfo": client}})]
    }

    pub fn say(&mut self, text: &str, images: &[ChatImage]) -> Vec<Value> {
        let Some(thread) = &self.thread else {
            self.waiting.push((text.into(), images.to_vec()));
            return Vec::new();
        };
        (self.turn, self.stop) = (None, false);
        let text = (!text.is_empty()).then(|| json!({"type": "text", "text": text, "text_elements": []}));
        // In the message itself, so that no file of it stays on the disk.
        let image = |i: &ChatImage| json!({"type": "image", "url": format!("data:{};base64,{}", i.media_type, i.data)});
        let input: Vec<Value> = text.into_iter().chain(images.iter().map(image)).collect();
        vec![json!({"id": TURN, "method": "turn/start", "params": {"threadId": thread, "input": input}})]
    }

    pub fn stop(&mut self) -> Vec<Value> {
        let (Some(thread), Some(turn)) = (&self.thread, &self.turn) else {
            self.stop = true;
            return Vec::new();
        };
        vec![json!({"id": STOP, "method": "turn/interrupt", "params": {"threadId": thread, "turnId": turn}})]
    }

    pub fn answer(&mut self, ask: &Ask, answer: &Answer) -> Vec<Value> {
        let Some(Pending { request, kind }) = self.asks.remove(&ask.id) else { return Vec::new() };
        let deny = matches!(answer, Answer::Deny);
        let result = match kind {
            Kind::Decision(Some(rule)) if matches!(answer, Answer::AllowAlways) => {
                json!({"decision": {"acceptWithExecpolicyAmendment": {"execpolicy_amendment": rule}}})
            }
            Kind::Decision(_) => json!({"decision": if deny { "decline" } else { "accept" }}),
            Kind::Permissions(_) if deny => json!({"permissions": {}}),
            Kind::Permissions(wanted) => json!({"permissions": wanted, "scope": "turn"}),
            Kind::Questions(ids) => {
                let chosen = if let Answer::Choose(chosen) = answer { chosen.as_slice() } else { &[] };
                let answers: serde_json::Map<String, Value> =
                    ids.into_iter().zip(chosen).map(|(id, a)| (id, json!({"answers": a}))).collect();
                json!({"answers": answers})
            }
        };
        vec![json!({"id": request, "result": result})]
    }

    pub fn line(&mut self, t: &mut Timeline, v: &Value) -> Out {
        match (v.get("id"), v["method"].as_str()) {
            (Some(id), Some(method)) => Out { send: self.request(t, id, method, &v["params"]), ..Out::default() },
            (Some(id), None) => self.response(t, id.as_str().unwrap_or(""), v),
            (None, Some(method)) => {
                let params = &v["params"];
                // Helpers of the AI have conversations of their own.
                let other =
                    params["threadId"].as_str().is_some_and(|id| self.thread.as_deref().is_some_and(|t| t != id));
                if !other {
                    self.event(t, method, params);
                }
                // Saved, and so there to go on with, only from its first message on.
                let begun = !other && method == "turn/started";
                let thread = self.thread.as_deref().filter(|_| begun).and_then(|id| Uuid::parse_str(id).ok());
                Out { send: self.stop_now(), thread, ..Out::default() }
            }
            (None, None) => Out::default(),
        }
    }

    /// The stop that waited for the id of the turn.
    fn stop_now(&mut self) -> Vec<Value> {
        if self.stop && self.turn.is_some() {
            self.stop = false;
            return self.stop();
        }
        Vec::new()
    }

    fn response(&mut self, t: &mut Timeline, id: &str, v: &Value) -> Out {
        let mut out = Out::default();
        if let Some(error) = v.get("error") {
            match id {
                START | THREAD | TURN => self.failed(t, error),
                ACCOUNT => self.login = Some(true),
                _ => {}
            }
            return out;
        }
        let result = &v["result"];
        match id {
            START => {
                out.ready = true;
                out.send = vec![
                    json!({"method": "initialized"}),
                    json!({"id": ACCOUNT, "method": "account/read", "params": {}}),
                ];
                let mut params = json!({});
                if let Some(text) = &self.guidance {
                    params["developerInstructions"] = text.as_str().into();
                }
                let method = match &self.resume {
                    Some(thread) => {
                        params["cwd"] = self.cwd.as_str().into();
                        params["threadId"] = thread.as_str().into();
                        params["excludeTurns"] = true.into();
                        if !self.ask_first {
                            // The conversation may have been saved with other rules.
                            params["approvalPolicy"] = "never".into();
                            params["sandbox"] = "danger-full-access".into();
                        }
                        "thread/resume"
                    }
                    // Not told the folder, which is where it runs: when it is told one in which it
                    // may write, it saves that the person trusts the project (0.179.0;
                    // resuming does not).
                    None => "thread/start",
                };
                out.send.push(json!({"id": THREAD, "method": method, "params": params}));
            }
            ACCOUNT => {
                let missing = result["account"].is_null() && result["requiresOpenaiAuth"] == true;
                self.login = Some(!missing);
                if missing {
                    self.tell(t, LOGIN);
                }
            }
            THREAD => {
                let Some(thread) = result["thread"]["id"].as_str() else {
                    self.failed(t, &json!({"message": "대화를 열지 못했어요"}));
                    return out;
                };
                self.thread = Some(thread.into());
                let stop = self.stop;
                out.send = std::mem::take(&mut self.waiting)
                    .iter()
                    .flat_map(|(text, images)| self.say(text, images))
                    .collect();
                self.stop = stop && !out.send.is_empty();
            }
            TURN => {
                self.turn = result["turn"]["id"].as_str().map(str::to_string).or(self.turn.take());
                out.send = self.stop_now();
            }
            _ => {}
        }
        out
    }

    fn failed(&mut self, t: &mut Timeline, error: &Value) {
        self.waiting.clear();
        self.tell(t, &why(error));
        self.end(t);
    }

    /// Say why it does not go on, once.
    fn tell(&mut self, t: &mut Timeline, text: &str) {
        if text == LOGIN {
            self.login = Some(false);
        }
        if !matches!(t.items().last().map(|i| &i.body), Some(Body::Note { text: last, .. }) if last == text) {
            t.note(text, true);
        }
    }

    fn end(&mut self, t: &mut Timeline) {
        (self.turn, self.stop) = (None, false);
        self.items.clear();
        self.changes.clear();
        self.asks.clear();
        t.close();
    }

    fn event(&mut self, t: &mut Timeline, method: &str, p: &Value) {
        let text = |v: &Value| v.as_str().unwrap_or("").to_string();
        match method {
            "turn/started" => {
                self.turn = p["turn"]["id"].as_str().map(str::to_string);
                if t.turn() == Turn::Idle {
                    t.set_turn(Turn::Working);
                }
            }
            "item/started" => self.item(t, &p["item"], false),
            "item/completed" => self.item(t, &p["item"], true),
            "item/agentMessage/delta" => {
                let (id, more) = (text(&p["itemId"]), text(&p["delta"]));
                match self.items.get(&id) {
                    Some(item) => t.grow(*item, &more),
                    None if more.trim().is_empty() => {}
                    None => {
                        let item = t.push(Body::Answer { text: more });
                        self.items.insert(id, item);
                    }
                }
            }
            "item/commandExecution/outputDelta" => {
                if let Some(item) = self.items.get(&text(&p["itemId"])) {
                    let more = text(&p["delta"]);
                    t.edit(*item, |body| {
                        let Body::Step { output, .. } = body else { return false };
                        let full = output.len() >= steps::SHOWN;
                        if !full {
                            *output = steps::head(&format!("{output}{more}"), steps::SHOWN);
                        }
                        !full
                    });
                }
            }
            "serverRequest/resolved" => {
                if let Some(id) = self.asks.iter().find(|(_, a)| a.request == p["requestId"]).map(|(id, _)| *id) {
                    self.asks.remove(&id);
                    t.end_ask(id, AskEnd::Gone, Vec::new());
                }
            }
            "turn/completed" => match p["turn"]["status"].as_str() {
                Some("failed") => self.failed(t, &p["turn"]["error"]),
                status => {
                    if status == Some("interrupted") {
                        t.note("답을 멈췄어요", false);
                    }
                    self.end(t);
                }
            },
            "error" if p["willRetry"] != true => {
                // `turn/completed` ends the turn; the reason may only be here.
                self.tell(t, &why(&p["error"]));
            }
            _ => {}
        }
    }

    fn item(&mut self, t: &mut Timeline, item: &Value, ended: bool) {
        let id = item["id"].as_str().unwrap_or("").to_string();
        let text = |key: &str| item[key].as_str().unwrap_or("").to_string();
        let mut output = String::new();
        let (title, detail) = match item["type"].as_str().unwrap_or("") {
            kind @ ("agentMessage" | "plan") => {
                let whole = text("text");
                match self.items.get(&id) {
                    Some(at) if ended => t.settle(*at, &whole),
                    None if ended && !whole.trim().is_empty() => {
                        let at = t.push(Body::Answer { text: whole });
                        self.items.insert(id, at);
                    }
                    _ => tracing::trace!(kind, "nothing to show yet"),
                }
                return;
            }
            "commandExecution" => {
                output = text("aggregatedOutput");
                let run = text("command");
                (steps::command(&run, None), run)
            }
            "fileChange" => {
                let changes = item["changes"].as_array().cloned().unwrap_or_default();
                let part = |c: &Value, key: &str| c[key].as_str().unwrap_or("").to_string();
                let whole: Vec<String> = changes
                    .iter()
                    .map(|c| {
                        let kind = match c["kind"]["type"].as_str() {
                            Some("add") => "새 파일",
                            Some("delete") => "삭제",
                            _ => "고치기",
                        };
                        let moved = c["kind"]["move_path"].as_str().map(|to| format!(" → {to}")).unwrap_or_default();
                        format!("{kind} {}{moved}\n{}", part(c, "path"), part(c, "diff"))
                    })
                    .collect();
                let first = changes.first().map(|c| part(c, "path")).unwrap_or_default();
                let name = first.rsplit('/').next().unwrap_or("").to_string();
                let more = if changes.len() > 1 { format!(" 외 {}개", changes.len() - 1) } else { String::new() };
                self.changes.insert(id.clone(), whole.join("\n\n"));
                (format!("파일 고치기 · {name}{more}"), whole.join("\n\n"))
            }
            "mcpToolCall" => {
                output = match item["error"]["message"].as_str() {
                    Some(error) => error.into(),
                    None => {
                        let parts = item["result"]["content"].as_array().into_iter().flatten();
                        parts.filter_map(|p| p["text"].as_str()).collect::<Vec<_>>().join("\n")
                    }
                };
                (format!("{} · {}", text("server"), text("tool")), steps::pretty(&item["arguments"]))
            }
            "dynamicToolCall" => (text("tool"), steps::pretty(&item["arguments"])),
            "webSearch" => (format!("웹 검색 · {}", text("query")), text("query")),
            "collabAgentToolCall" => ("하위 작업".into(), text("prompt")),
            "contextCompaction" if ended => {
                t.note("대화가 길어져 앞부분을 줄여서 이어 가요", false);
                return;
            }
            _ => return,
        };
        let state = match (ended, item["status"].as_str()) {
            (_, Some("failed" | "declined")) => StepState::Failed,
            (true, _) => StepState::Done,
            (false, _) => StepState::Running,
        };
        let detail = steps::head(&detail, steps::SHOWN);
        match self.items.get(&id) {
            Some(at) => t.edit(*at, |body| {
                let Body::Step { output: old, .. } = body else { return false };
                let output =
                    if output.is_empty() { std::mem::take(old) } else { steps::head(output.trim_end(), steps::SHOWN) };
                *body = Body::Step { title, detail, output, state };
                true
            }),
            None => {
                let output = steps::head(output.trim_end(), steps::SHOWN);
                let at = t.push(Body::Step { title, detail, output, state });
                self.items.insert(id, at);
            }
        }
    }

    fn request(&mut self, t: &mut Timeline, request: &Value, method: &str, p: &Value) -> Vec<Value> {
        let text = |key: &str| p[key].as_str().unwrap_or("").to_string();
        let mut questions = Vec::new();
        let mut always = None;
        let (title, whole, kind) = match method {
            "item/commandExecution/requestApproval" => {
                let run = text("command");
                let mut whole = run.clone();
                if let Some(to) = p["networkApprovalContext"]["host"].as_str() {
                    let protocol = p["networkApprovalContext"]["protocol"].as_str().unwrap_or("");
                    whole.push_str(&format!("\n\n네트워크 연결: {protocol} {to}"));
                }
                if let Some(cwd) = p["cwd"].as_str().filter(|cwd| *cwd != self.cwd) {
                    whole.push_str(&format!("\n\n실행할 폴더: {cwd}"));
                }
                let rule = p["proposedExecpolicyAmendment"].as_array().filter(|r| !r.is_empty());
                let words = rule.map(|r| r.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(" "));
                always = words.map(|w| format!("`{w}`(으)로 시작하는 명령은 다시 묻지 않기"));
                let rule = rule.map(|_| p["proposedExecpolicyAmendment"].clone());
                (steps::command(&run, None), whole.trim_start().to_string(), Kind::Decision(rule))
            }
            "item/fileChange/requestApproval" => {
                // Never ask to allow a change the person cannot see.
                let Some(mut whole) = self.changes.get(&text("itemId")).filter(|w| !w.trim().is_empty()).cloned()
                else {
                    t.note("Codex가 무엇을 고칠지 알 수 없는 파일 수정을 요청해서 거절했어요. 다시 시켜 보세요.", true);
                    return vec![json!({"id": request, "result": {"decision": "decline"}})];
                };
                if let Some(root) = p["grantRoot"].as_str() {
                    whole.push_str(&format!("\n\n앞으로 쓸 수 있게 되는 폴더: {root}"));
                }
                ("파일 고치기".into(), whole.trim_start().to_string(), Kind::Decision(None))
            }
            "item/permissions/requestApproval" => {
                let wanted = p["permissions"].clone();
                ("권한 요청".into(), steps::pretty(&wanted), Kind::Permissions(wanted))
            }
            "item/tool/requestUserInput" => {
                let list = p["questions"].as_array().cloned().unwrap_or_default();
                let of = |v: &Value, key: &str| v[key].as_str().unwrap_or("").to_string();
                questions = list
                    .iter()
                    .map(|q| Question {
                        text: of(q, "question"),
                        choices: q["options"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .map(|o| Choice { label: of(o, "label"), description: of(o, "description") })
                            .collect(),
                        multiple: false,
                        secret: q["isSecret"] == true,
                    })
                    .collect();
                ("질문".into(), String::new(), Kind::Questions(list.iter().map(|q| of(q, "id")).collect()))
            }
            "mcpServer/elicitation/request" => {
                t.note(
                    "MCP 서버가 입력을 요청했지만 채팅에서는 답할 수 없어 거절했어요. 터미널 보기에서 다시 해 보세요.",
                    true,
                );
                return vec![json!({"id": request, "result": {"action": "decline"}})];
            }
            _ => {
                return vec![json!({"id": request, "error": {"code": -32601, "message": deny_text()}})];
            }
        };
        let id = Uuid::new_v4();
        self.asks.insert(id, Pending { request: request.clone(), kind });
        let reason = p["reason"].as_str().filter(|r| !r.trim().is_empty()).map(str::to_string);
        t.push(Body::Ask(Ask { id, title, text: whole, reason, always, questions, end: None, chosen: Vec::new() }));
        Vec::new()
    }
}

fn why(error: &Value) -> String {
    let message = error["message"].as_str().unwrap_or("").trim();
    let info = &error["codexErrorInfo"];
    // A login that is missing or no longer good comes as the status of the connection.
    let refused = info.as_object().is_some_and(|o| o.values().any(|v| v["httpStatusCode"] == 401));
    match info.as_str() {
        _ if refused => LOGIN.into(),
        Some("unauthorized") => LOGIN.into(),
        Some("usageLimitExceeded") => format!("Codex 사용 한도에 닿았어요. {message}").trim_end().into(),
        _ if message.is_empty() => "Codex가 답을 끝내지 못했어요".into(),
        _ => message.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "0199a213-81c0-7800-8aa1-bbab2a035a53";

    fn open() -> (Codex, Timeline) {
        let (mut c, mut t) = (Codex::new("/w".into(), None, Some("guide".into()), true), Timeline::new());
        c.line(&mut t, &json!({"id": "start", "result": {}}));
        c.line(&mut t, &json!({"id": "thread", "result": {"thread": {"id": ID}}}));
        t.push(Body::Sent { text: "q".into(), by_runwick: false, images: 0 });
        t.set_turn(Turn::Working);
        c.say("q", &[]);
        (c, t)
    }

    fn event(c: &mut Codex, t: &mut Timeline, method: &str, mut params: Value) -> Vec<Value> {
        params["threadId"] = ID.into();
        c.line(t, &json!({"method": method, "params": params})).send
    }

    fn bodies(t: &Timeline) -> Vec<&Body> {
        t.items().iter().skip(1).map(|i| &i.body).collect()
    }

    #[test]
    fn a_message_waits_until_the_conversation_is_open() {
        let (mut c, mut t) = (Codex::new("/w".into(), None, Some("guide".into()), true), Timeline::new());
        assert_eq!(c.start()[0]["method"], "initialize");
        assert!(c.say("안녕", &[]).is_empty());
        let out = c.line(&mut t, &json!({"id": "start", "result": {"userAgent": "x"}}));
        let methods: Vec<&str> = out.send.iter().map(|m| m["method"].as_str().unwrap()).collect();
        assert_eq!((out.ready, methods), (true, vec!["initialized", "account/read", "thread/start"]));
        assert_eq!(out.send[2]["params"], json!({"developerInstructions": "guide"}));
        let out = c.line(&mut t, &json!({"id": "thread", "result": {"thread": {"id": ID}}}));
        assert_eq!(out.thread, None, "nothing is saved yet");
        assert_eq!(out.send[0]["params"]["input"][0]["text"], "안녕");
        assert_eq!(out.send.len(), 1);
        let params = json!({"threadId": ID, "turn": {"id": "u"}});
        let out = c.line(&mut t, &json!({"method": "turn/started", "params": params}));
        assert_eq!(out.thread, Uuid::parse_str(ID).ok());
    }

    #[test]
    fn a_conversation_goes_on_under_its_id() {
        let (mut c, mut t) = (Codex::new("/w".into(), Some(ID.into()), None, true), Timeline::new());
        let out = c.line(&mut t, &json!({"id": "start", "result": {}}));
        assert_eq!(out.send[2]["method"], "thread/resume");
        assert_eq!(out.send[2]["params"], json!({"cwd": "/w", "threadId": ID, "excludeTurns": true}));
        c.say("계속", &[]);
        t.set_turn(Turn::Working);
        c.line(&mut t, &json!({"id": "thread", "error": {"code": -1, "message": "no rollout found"}}));
        assert_eq!(t.turn(), Turn::Idle, "nothing waits for an answer that cannot come");
        assert!(matches!(&t.items()[0].body, Body::Note { text, error: true } if text == "no rollout found"));
    }

    #[test]
    fn without_a_login_it_says_so_once() {
        let (mut c, mut t) = open();
        c.line(&mut t, &json!({"id": "account", "result": {"account": null, "requiresOpenaiAuth": true}}));
        let error = json!({"message": "401", "codexErrorInfo": "unauthorized"});
        event(&mut c, &mut t, "turn/completed", json!({"turn": {"id": "u", "status": "failed", "error": error}}));
        assert!(matches!(bodies(&t)[..], [Body::Note { text, error: true }] if text == LOGIN));
        assert_eq!(c.login, Some(false));
        let (mut c, mut t) = open();
        c.line(
            &mut t,
            &json!({"id": "account", "result": {"account": {"type": "chatgpt"}, "requiresOpenaiAuth": true}}),
        );
        assert!(bodies(&t).is_empty());
        assert_eq!(c.login, Some(true));
        // The login was there but is refused: so 0.177.4 says it, after it tried some times.
        let error = json!({"message": "unexpected status 401 Unauthorized: …", "codexErrorInfo": {"httpConnectionFailed": {"httpStatusCode": 401}}});
        event(&mut c, &mut t, "error", json!({"error": error, "willRetry": false}));
        event(&mut c, &mut t, "turn/completed", json!({"turn": {"id": "u", "status": "failed", "error": error}}));
        assert!(matches!(bodies(&t)[..], [Body::Note { text, error: true }] if text == LOGIN));
        assert_eq!((c.login, t.turn()), (Some(false), Turn::Idle));
    }

    #[test]
    fn an_answer_grows_and_a_command_gets_its_output() {
        let (mut c, mut t) = open();
        event(&mut c, &mut t, "turn/started", json!({"turn": {"id": "u"}}));
        event(
            &mut c,
            &mut t,
            "item/started",
            json!({"item": {"type": "commandExecution", "id": "c", "command": "ls", "status": "inProgress"}}),
        );
        event(&mut c, &mut t, "item/commandExecution/outputDelta", json!({"itemId": "c", "delta": "a\n"}));
        assert!(matches!(bodies(&t)[0], Body::Step { output, state: StepState::Running, .. } if output == "a\n"));
        event(
            &mut c,
            &mut t,
            "item/completed",
            json!({"item": {"type": "commandExecution", "id": "c", "command": "ls", "status": "completed", "aggregatedOutput": "a\nb\n"}}),
        );
        event(&mut c, &mut t, "item/started", json!({"item": {"type": "agentMessage", "id": "m", "text": ""}}));
        event(&mut c, &mut t, "item/agentMessage/delta", json!({"itemId": "m", "delta": "두 "}));
        event(&mut c, &mut t, "item/agentMessage/delta", json!({"itemId": "m", "delta": "개"}));
        event(
            &mut c,
            &mut t,
            "item/completed",
            json!({"item": {"type": "agentMessage", "id": "m", "text": "두 개예요"}}),
        );
        event(&mut c, &mut t, "turn/completed", json!({"turn": {"id": "u", "status": "completed"}}));
        assert!(matches!(bodies(&t)[0], Body::Step { output, state: StepState::Done, .. } if output == "a\nb"));
        assert!(matches!(bodies(&t)[1], Body::Answer { text } if text == "두 개예요"));
        assert_eq!((bodies(&t).len(), t.turn()), (2, Turn::Idle));
    }

    #[test]
    fn a_helper_has_a_conversation_of_its_own() {
        let (mut c, mut t) = open();
        let params = json!({"threadId": "other", "itemId": "m", "delta": "helper"});
        c.line(&mut t, &json!({"method": "item/agentMessage/delta", "params": params}));
        c.line(
            &mut t,
            &json!({"method": "turn/completed", "params": {"threadId": "other", "turn": {"status": "completed"}}}),
        );
        assert!(bodies(&t).is_empty() && t.turn() == Turn::Working);
    }

    #[test]
    fn a_stop_before_the_turn_has_its_id_is_not_lost() {
        let (mut c, mut t) = open();
        assert!(c.stop().is_empty());
        let sent = c.line(&mut t, &json!({"id": "turn", "result": {"turn": {"id": "u"}}})).send;
        assert_eq!(sent[0]["params"], json!({"threadId": ID, "turnId": "u"}));
        assert!(event(&mut c, &mut t, "turn/started", json!({"turn": {"id": "u"}})).is_empty(), "asked once");
        event(&mut c, &mut t, "turn/completed", json!({"turn": {"id": "u", "status": "interrupted"}}));
        assert!(matches!(bodies(&t)[..], [Body::Note { error: false, .. }]));
    }

    #[test]
    fn a_stop_while_the_conversation_opens_is_not_lost() {
        let (mut c, mut t) = (Codex::new("/w".into(), None, None, true), Timeline::new());
        c.say("q", &[]);
        c.stop();
        c.line(&mut t, &json!({"id": "start", "result": {}}));
        c.line(&mut t, &json!({"id": "thread", "result": {"thread": {"id": ID}}}));
        let sent = c.line(&mut t, &json!({"id": "turn", "result": {"turn": {"id": "u"}}})).send;
        assert_eq!(sent[0]["method"], "turn/interrupt");
    }

    #[test]
    fn a_command_is_allowed_once_or_with_its_rule() {
        let (mut c, mut t) = open();
        let rule = json!(["/r/runwick", "ctl", "where"]);
        let params = json!({"threadId": ID, "itemId": "c", "command": "'/r/runwick' ctl where", "cwd": "/w",
            "reason": "연결", "proposedExecpolicyAmendment": rule});
        let ask = json!({"id": 7, "method": "item/commandExecution/requestApproval", "params": params});
        c.line(&mut t, &ask);
        let a = t.open_ask().unwrap().0.clone();
        assert_eq!((a.title.as_str(), a.text.as_str()), ("지금 보는 화면 확인", "'/r/runwick' ctl where"));
        assert!(a.always.as_deref().unwrap().contains("/r/runwick ctl where"));
        let sent = c.answer(&a, &Answer::AllowAlways);
        assert_eq!(
            sent,
            [
                json!({"id": 7, "result": {"decision": {"acceptWithExecpolicyAmendment": {"execpolicy_amendment": rule}}}})
            ]
        );
        for (answer, word) in [(Answer::Allow, "accept"), (Answer::Deny, "decline")] {
            c.line(&mut t, &ask);
            let a =
                t.items().iter().rev().find_map(|i| if let Body::Ask(a) = &i.body { Some(a.clone()) } else { None });
            assert_eq!(c.answer(&a.unwrap(), &answer)[0]["result"]["decision"], word);
        }
    }

    #[test]
    fn a_file_change_is_asked_with_all_it_changes() {
        let (mut c, mut t) = open();
        let diff = "+x\n".repeat(4000);
        let changes = json!([{"path": "/w/a.rs", "kind": {"type": "add"}, "diff": diff}]);
        event(
            &mut c,
            &mut t,
            "item/started",
            json!({"item": {"type": "fileChange", "id": "f", "changes": changes, "status": "inProgress"}}),
        );
        c.line(
            &mut t,
            &json!({"id": "r", "method": "item/fileChange/requestApproval", "params": {"threadId": ID, "itemId": "f"}}),
        );
        assert_eq!(t.open_ask().unwrap().0.text, format!("새 파일 /w/a.rs\n{diff}"));
        c.line(&mut t, &json!({"method": "serverRequest/resolved", "params": {"threadId": ID, "requestId": "r"}}));
        assert!(t.open_ask().is_none());
    }

    #[test]
    fn a_file_change_not_seen_is_declined_instead_of_asked_blank() {
        let (mut c, mut t) = open();
        // Never announced, and announced with nothing in it: there is nothing to show.
        event(&mut c, &mut t, "item/started", json!({"item": {"type": "fileChange", "id": "e", "changes": []}}));
        for (n, item) in [(1, "unknown"), (2, "e")] {
            let params = json!({"threadId": ID, "itemId": item, "grantRoot": "/"});
            let sent =
                c.line(&mut t, &json!({"id": n, "method": "item/fileChange/requestApproval", "params": params})).send;
            assert_eq!(sent, [json!({"id": n, "result": {"decision": "decline"}})]);
            assert!(t.open_ask().is_none());
            let last = t.items().last().map(|i| i.body.clone());
            assert!(matches!(last, Some(Body::Note { error: true, .. })), "{last:?}");
        }
    }

    #[test]
    fn questions_and_permissions_are_answered_in_their_form() {
        let (mut c, mut t) = open();
        let questions = json!([{"id": "q1", "header": "h", "question": "어느 쪽?", "options": [{"label": "A", "description": ""}]}]);
        c.line(&mut t, &json!({"id": 1, "method": "item/tool/requestUserInput", "params": {"threadId": ID, "questions": questions}}));
        let a = t.open_ask().unwrap().0.clone();
        let sent = c.answer(&a, &Answer::Choose(vec![vec!["A".into()]]));
        assert_eq!(sent[0]["result"], json!({"answers": {"q1": {"answers": ["A"]}}}));
        t.end_ask(a.id, AskEnd::Answered, Vec::new());
        let wanted = json!({"network": {"enabled": true}});
        c.line(&mut t, &json!({"id": 2, "method": "item/permissions/requestApproval", "params": {"threadId": ID, "permissions": wanted}}));
        let a = t.open_ask().unwrap().0.clone();
        assert_eq!(c.answer(&a, &Answer::Allow)[0]["result"], json!({"permissions": wanted, "scope": "turn"}));
        let sent = c.line(&mut t, &json!({"id": 3, "method": "attestation/generate", "params": {}})).send;
        assert_eq!(sent[0]["error"]["code"], -32601);
    }

    #[test]
    fn images_go_in_the_message_also_when_it_waits() {
        let images = [ChatImage { media_type: "image/png".into(), data: "AAAA".into() }];
        let url = json!({"type": "image", "url": "data:image/png;base64,AAAA"});
        let (mut c, _) = open();
        let text = json!({"type": "text", "text": "q", "text_elements": []});
        assert_eq!(c.say("q", &images)[0]["params"]["input"], json!([text, url]));
        assert_eq!(c.say("", &images)[0]["params"]["input"], json!([url]));
        let (mut c, mut t) = (Codex::new("/w".into(), None, None, true), Timeline::new());
        assert!(c.say("q", &images).is_empty());
        c.line(&mut t, &json!({"id": "start", "result": {}}));
        let sent = c.line(&mut t, &json!({"id": "thread", "result": {"thread": {"id": ID}}})).send;
        assert_eq!(sent[0]["params"]["input"], json!([text, url]));
    }
}
