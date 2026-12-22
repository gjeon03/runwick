//! What a step of the AI is called, in the person's words.

use serde_json::Value;

/// Of a command or its parameters, and of what came back, a step shows this much.
pub const SHOWN: usize = 4096;

/// The beginning of a text, at most `max` bytes.
pub fn head(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}\n…", &text[..end])
}

fn line(text: &str) -> String {
    let first = text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
    let mut short: String = first.chars().take(80).collect();
    if first.chars().count() > 80 || text.trim().lines().nth(1).is_some() {
        short.push('…');
    }
    short
}

fn file(path: &str) -> &str {
    path.rsplit('/').find(|p| !p.is_empty()).unwrap_or(path)
}

/// `runwick ctl …` is what the assistant works with: it is named by what it does.
fn runwick(command: &str) -> Option<&'static str> {
    let mut words = command.split_whitespace();
    let program = words.next()?.trim_matches(['"', '\'']);
    if file(program) != "runwick" {
        return None;
    }
    // A pipe or a second command could do anything: such a command is shown as it is.
    if command.contains(['|', ';', '&', '>', '<', '`', '\n']) || command.contains("$(") {
        return None;
    }
    if words.next()? != "ctl" {
        return None;
    }
    Some(match words.next()? {
        "where" => "지금 보는 화면 확인",
        "projects" => "프로젝트 확인",
        "workspaces" => "작업 공간 확인",
        "sessions" => "세션 확인",
        "search" => "기록 검색",
        "read" => "기록 읽기",
        "show" => "화면 열기",
        "wait" => "끝나기를 기다리기",
        "notes" => "노트 확인",
        _ => return None,
    })
}

pub fn command(command: &str, description: Option<&str>) -> String {
    if let Some(name) = runwick(command) {
        return name.into();
    }
    match description.map(str::trim).filter(|d| !d.is_empty()) {
        Some(d) => format!("명령 실행 · {}", line(d)),
        None => format!("명령 실행 · {}", line(command)),
    }
}

/// The title of a Claude Code tool call, and its parameters as text.
pub fn claude(tool: &str, input: &Value) -> (String, String) {
    let text = |key: &str| input.get(key).and_then(Value::as_str);
    let path = || text("file_path").or_else(|| text("notebook_path")).or_else(|| text("path")).unwrap_or("");
    let whole = || pretty(input);
    match tool {
        "Bash" => {
            let run = text("command").unwrap_or("");
            (command(run, text("description")), run.to_string())
        }
        "Read" => (format!("파일 읽기 · {}", file(path())), path().to_string()),
        "Write" => {
            (format!("파일 쓰기 · {}", file(path())), format!("{}\n\n{}", path(), text("content").unwrap_or("")))
        }
        "Edit" => {
            let lines = |s: &str, mark: char| s.lines().map(|l| format!("{mark} {l}\n")).collect::<String>();
            let change = lines(text("old_string").unwrap_or(""), '-') + &lines(text("new_string").unwrap_or(""), '+');
            (format!("파일 고치기 · {}", file(path())), format!("{}\n\n{change}", path()))
        }
        "NotebookEdit" | "MultiEdit" => (format!("파일 고치기 · {}", file(path())), whole()),
        "Grep" | "Glob" => {
            let pattern = text("pattern").unwrap_or("");
            (format!("파일 찾기 · {}", line(pattern)), whole())
        }
        "WebSearch" => {
            let query = text("query").unwrap_or("");
            (format!("웹 검색 · {}", line(query)), query.to_string())
        }
        "WebFetch" => {
            let url = text("url").unwrap_or("");
            (format!("웹 페이지 읽기 · {}", line(url)), whole())
        }
        "Task" | "Agent" => {
            let what = text("description").unwrap_or("");
            (format!("하위 작업 · {}", line(what)), text("prompt").unwrap_or("").to_string())
        }
        "TodoWrite" | "TaskCreate" | "TaskUpdate" => ("할 일 정리".into(), whole()),
        "ExitPlanMode" => ("계획 확인".into(), text("plan").unwrap_or("").to_string()),
        _ => (mcp(tool), whole()),
    }
}

/// Everything a Claude Code tool call would do, for the person to allow: [`claude`] and the
/// parameters it leaves out.
pub fn claude_whole(tool: &str, input: &Value) -> (String, String) {
    let shown: &[&str] = match tool {
        "Bash" => &["command", "description"],
        "Read" => &["file_path"],
        "Write" => &["file_path", "content"],
        "Edit" => &["file_path", "old_string", "new_string"],
        "WebSearch" => &["query"],
        "Task" | "Agent" => &["description", "prompt"],
        "ExitPlanMode" => &["plan"],
        _ => return claude(tool, input),
    };
    let (title, mut text) = claude(tool, input);
    let mut rest = input.clone();
    if let Some(fields) = rest.as_object_mut() {
        fields.retain(|key, _| !shown.contains(&key.as_str()));
    }
    let rest = pretty(&rest);
    if !rest.is_empty() {
        text = format!("{}\n\n{rest}", text.trim_end());
    }
    (title, text)
}

/// `mcp__server__tool` as the two names.
fn mcp(tool: &str) -> String {
    match tool.strip_prefix("mcp__").and_then(|t| t.split_once("__")) {
        Some((server, name)) => format!("{server} · {name}"),
        None => tool.to_string(),
    }
}

/// Parameters as `name: value` lines; nested ones as JSON.
pub fn pretty(input: &Value) -> String {
    let Some(fields) = input.as_object() else {
        return if input.is_null() { String::new() } else { input.to_string() };
    };
    let show = |v: &Value| v.as_str().map_or_else(|| v.to_string(), str::to_string);
    fields.iter().map(|(k, v)| format!("{k}: {}", show(v))).collect::<Vec<_>>().join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_commands_of_the_assistant_are_named_by_what_they_do() {
        assert_eq!(command("runwick ctl sessions --json", Some("List sessions")), "세션 확인");
        assert_eq!(command("\"/Users/a/.runwick/bin/runwick\" ctl search 배포", None), "기록 검색");
        assert_eq!(command("ls -la", Some("List files")), "명령 실행 · List files");
        assert_eq!(command("\n  echo a\n  echo b", None), "명령 실행 · echo a…");
    }

    #[test]
    fn a_command_that_does_more_is_not_named_by_its_beginning() {
        for more in [
            "runwick ctl sessions; rm -rf x",
            "runwick ctl sessions | sh",
            "runwick ctl sessions && rm x",
            "runwick ctl search $(rm x)",
            "runwick ctl search `rm x`",
            "runwick ctl sessions\nrm x",
            "runwick ctl read a > b",
        ] {
            assert!(command(more, None).starts_with("명령 실행"), "{more}");
        }
        assert!(command("runwick ctl delegate x", None).starts_with("명령 실행"), "what changes something is shown");
    }

    #[test]
    fn tools_are_named_in_korean_and_keep_their_parameters() {
        assert_eq!(
            claude("Read", &json!({"file_path": "/a/b/main.rs"})),
            ("파일 읽기 · main.rs".into(), "/a/b/main.rs".into())
        );
        let (title, detail) = claude("Edit", &json!({"file_path": "/a/b.rs", "old_string": "x\ny", "new_string": "z"}));
        assert_eq!((title.as_str(), detail.as_str()), ("파일 고치기 · b.rs", "/a/b.rs\n\n- x\n- y\n+ z\n"));
        assert_eq!(
            claude("mcp__docs__search", &json!({"q": "a", "n": 3})),
            ("docs · search".into(), "n: 3\nq: a".into())
        );
    }

    #[test]
    fn what_is_asked_for_leaves_no_parameter_out() {
        let input = json!({"command": "make", "description": "Build", "dangerouslyDisableSandbox": true});
        assert_eq!(claude_whole("Bash", &input).1, "make\n\ndangerouslyDisableSandbox: true");
        let input = json!({"file_path": "/a", "old_string": "x", "new_string": "y", "replace_all": true});
        assert_eq!(claude_whole("Edit", &input).1, "/a\n\n- x\n+ y\n\nreplace_all: true");
        assert_eq!(claude_whole("Bash", &json!({"command": "ls"})).1, "ls");
    }

    #[test]
    fn a_long_text_is_cut_between_letters() {
        assert_eq!(head("가나다", 7), "가나\n…");
        assert_eq!(head("가나다", 9), "가나다");
    }
}
