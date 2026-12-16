//! Detection of installed CLI tools: where each is on the login PATH, its version, and whether
//! it looks logged in. Login is judged from files and variables on this computer, never by asking
//! the provider; secret values are not kept or logged. When that cannot tell, the state is
//! `Unknown`.

use crate::host::Ctx;
use crate::router::Router;
use crate::sessions::env::{LoginEnv, login_env, managed_path, refresh_login_path};
use runwick_core::api::sessions::Tool;
use runwick_core::api::tools::*;
use runwick_core::josa;
use runwick_core::rpc::{RpcError, topic};
use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;

const VERSION_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Default)]
pub struct ToolCache {
    cached: Mutex<Option<Vec<ToolInfo>>>,
}

pub fn register(r: &mut Router) {
    r.add::<ToolsList, _, _>(|ctx: Ctx, q: ToolsQuery| async move {
        // Coalesce first reads and prevent an older probe overwriting an explicit refresh.
        let mut cached = ctx.host.tools.cached.lock().await;
        if !q.refresh
            && let Some(list) = cached.as_ref()
        {
            return Ok(list.clone());
        }
        let list = tokio::task::spawn_blocking(move || {
            let env = if q.refresh { refresh_login_path() } else { login_env() };
            detect_all(env)
        })
        .await
        .map_err(RpcError::internal)?;
        *cached = Some(list.clone());
        drop(cached);
        if q.refresh {
            ctx.host.bus.changed(&[topic::TOOLS]);
        }
        Ok(list)
    });
}

fn detect_all(mut env: Arc<LoginEnv>) -> Vec<ToolInfo> {
    let path = managed_path(env.path());
    Arc::make_mut(&mut env).vars.insert("PATH".into(), path);
    let handles: Vec<_> = Tool::ALL
        .into_iter()
        .map(|tool| {
            let env = env.clone();
            std::thread::spawn(move || detect(tool, &env))
        })
        .collect();
    handles.into_iter().zip(Tool::ALL).map(|(h, tool)| h.join().unwrap_or_else(|_| missing(tool, None))).collect()
}

fn detect(tool: Tool, env: &LoginEnv) -> ToolInfo {
    let path = match tool {
        Tool::Shell => Some(PathBuf::from(env.shell())).filter(|p| is_executable(p)),
        Tool::Claude => resolve("claude", env.path()),
        Tool::Codex => resolve("codex", env.path()),
    };
    let Some(path) = path else {
        return missing(tool, Some(env));
    };
    let version = version_of(&path, env);
    let (auth, note) = match tool {
        Tool::Claude => (claude_auth(env), None),
        Tool::Codex => (codex_auth(env), None),
        Tool::Shell => (AuthState::LoggedIn, Some("로그인이 필요 없는 기본 셸이에요".to_string())),
    };
    ToolInfo {
        tool,
        installed: true,
        path: Some(runwick_core::paths::display_path(&path)),
        version,
        auth,
        support: support(tool),
        note,
        checked_at: runwick_core::now(),
    }
}

fn missing(tool: Tool, env: Option<&LoginEnv>) -> ToolInfo {
    let name = match tool {
        Tool::Claude => "claude".to_string(),
        Tool::Codex => "codex".to_string(),
        Tool::Shell => env.map(|e| e.shell()).unwrap_or_else(|| "셸".into()),
    };
    ToolInfo {
        tool,
        installed: false,
        path: None,
        version: None,
        auth: AuthState::Unknown,
        support: support(tool),
        note: Some(format!("이 기기의 실행 경로에서 {} 찾지 못했어요", josa::eul_reul(&format!("‘{name}’")))),
        checked_at: runwick_core::now(),
    }
}

fn support(tool: Tool) -> ToolSupport {
    let agent = tool.is_agent();
    ToolSupport { resume: agent, transcript: agent, delegate: agent, refresh: agent }
}

/// First executable named `name` on a `PATH` string.
pub fn resolve(name: &str, path: &str) -> Option<PathBuf> {
    path.split(':').filter(|d| !d.is_empty()).map(|d| Path::new(d).join(name)).find(|p| is_executable(p))
}

fn is_executable(p: &Path) -> bool {
    std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// `--version`, first version-looking word of the first line ("2.1.319 (Claude Code)",
/// "codex-cli 0.164.0", "zsh 5.9 (…)").
fn version_of(path: &Path, env: &LoginEnv) -> Option<String> {
    let mut child = Command::new(path)
        .arg("--version")
        .env_clear()
        .envs(env.vars.iter().filter(|(k, _)| !crate::sessions::env::is_stripped(k)))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .ok()?;
    let deadline = Instant::now() + VERSION_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                unsafe {
                    libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL);
                }
                let _ = child.wait();
                return None;
            }
        }
    }
    let mut out = String::new();
    child.stdout.take()?.take(4096).read_to_string(&mut out).ok()?;
    parse_version(&out)
}

fn parse_version(out: &str) -> Option<String> {
    let line = out.lines().find(|l| !l.trim().is_empty())?;
    line.split_whitespace()
        .map(|w| w.trim_matches(|c: char| c == ',' || c == '(' || c == ')'))
        .find(|w| w.chars().next().is_some_and(|c| c.is_ascii_digit()))
        .map(str::to_string)
}

/// Logged in when the account is recorded in Claude's config or an API key is set (only the
/// presence of the key or variable is checked).
fn claude_auth(env: &LoginEnv) -> AuthState {
    if env.get("ANTHROPIC_API_KEY").is_some_and(|v| !v.is_empty()) {
        return AuthState::LoggedIn;
    }
    let config = match env.get("CLAUDE_CONFIG_DIR").filter(|d| !d.is_empty()) {
        Some(dir) => PathBuf::from(dir).join(".claude.json"),
        None => runwick_core::paths::user_home().join(".claude.json"),
    };
    let has_account = std::fs::File::open(&config)
        .ok()
        .and_then(|f| serde_json::from_reader::<_, serde_json::Value>(std::io::BufReader::new(f)).ok())
        .is_some_and(|v| v.get("oauthAccount").is_some_and(|a| !a.is_null()));
    if has_account { AuthState::LoggedIn } else { AuthState::Unknown }
}

/// Logged in when Codex has a login file whose ChatGPT token has not run out. After that only
/// Codex can tell: it renews the token on its next run, or finds that the login was ended.
fn codex_auth(env: &LoginEnv) -> AuthState {
    let home = env
        .get("CODEX_HOME")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| runwick_core::paths::user_home().join(".codex"));
    let file = home.join("auth.json");
    if !file.is_file() || codex_token_expiry(&file).is_some_and(|at| at <= runwick_core::now().timestamp()) {
        return AuthState::Unknown;
    }
    AuthState::LoggedIn
}

/// When the saved ChatGPT access token runs out (Unix seconds). `None` for other kinds of login
/// and for tokens that do not say.
fn codex_token_expiry(auth_file: &Path) -> Option<i64> {
    let auth: serde_json::Value = serde_json::from_slice(&std::fs::read(auth_file).ok()?).ok()?;
    let chatgpt = match auth.get("auth_mode").and_then(|m| m.as_str()) {
        Some(mode) => mode == "chatgpt",
        None => auth.get("OPENAI_API_KEY").is_none_or(|k| k.is_null()),
    };
    if !chatgpt {
        return None;
    }
    let payload = auth.get("tokens")?.get("access_token")?.as_str()?.split('.').nth(1)?;
    let claims: serde_json::Value = serde_json::from_slice(&decode_base64url(payload)?).ok()?;
    claims.get("exp")?.as_i64()
}

/// Unpadded URL-safe base64, as used in JSON Web Tokens.
fn decode_base64url(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0u32);
    for b in text.bytes() {
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'-' => 62,
            b'_' => 63,
            _ => return None,
        };
        acc = (acc << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_are_read_from_common_formats() {
        assert_eq!(parse_version("2.1.319 (Claude Code)\n").as_deref(), Some("2.1.319"));
        assert_eq!(parse_version("codex-cli 0.164.0\n").as_deref(), Some("0.164.0"));
        assert_eq!(parse_version("zsh 5.9 (arm64-apple-darwin24.0)\n").as_deref(), Some("5.9"));
        assert_eq!(parse_version("GNU bash, version 3.2.57(1)-release").as_deref(), Some("3.2.57(1)-release"));
        assert_eq!(parse_version("\n"), None);
    }

    /// `codex_auth` for a Codex home holding this `auth.json`.
    fn codex_auth_with(auth_json: &str) -> AuthState {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("auth.json"), auth_json).unwrap();
        codex_auth(&codex_home_env(d.path()))
    }

    fn codex_home_env(home: &Path) -> LoginEnv {
        LoginEnv {
            vars: [("CODEX_HOME".to_string(), home.display().to_string())].into_iter().collect(),
            source: crate::sessions::env::Source::LoginShell,
        }
    }

    // Unsigned tokens whose payloads are {"exp":1}, {"exp":4102444800} (year 2100) and {"sub":"a"}.
    const EXPIRED: &str = "e30.eyJleHAiOjF9.sig";
    const CURRENT: &str = "e30.eyJleHAiOjQxMDI0NDQ4MDB9.sig";
    const NO_EXPIRY: &str = "e30.eyJzdWIiOiJhIn0.sig";

    #[test]
    fn an_expired_codex_login_is_not_reported_as_logged_in() {
        let chatgpt = |token: &str| {
            format!(r#"{{"auth_mode":"chatgpt","OPENAI_API_KEY":null,"tokens":{{"access_token":"{token}"}}}}"#)
        };
        assert_eq!(codex_auth_with(&chatgpt(EXPIRED)), AuthState::Unknown);
        assert_eq!(codex_auth_with(&chatgpt(CURRENT)), AuthState::LoggedIn);
        // Files from older Codex versions have no `auth_mode`.
        let older = format!(r#"{{"OPENAI_API_KEY":null,"tokens":{{"access_token":"{EXPIRED}"}}}}"#);
        assert_eq!(codex_auth_with(&older), AuthState::Unknown);
    }

    #[test]
    fn a_codex_login_without_a_known_expiry_still_counts() {
        let d = tempfile::tempdir().unwrap();
        assert_eq!(codex_auth(&codex_home_env(d.path())), AuthState::Unknown);
        for token in [NO_EXPIRY, "opaque-token", "e30.!!!.sig"] {
            let json = format!(r#"{{"auth_mode":"chatgpt","tokens":{{"access_token":"{token}"}}}}"#);
            assert_eq!(codex_auth_with(&json), AuthState::LoggedIn, "{token}");
        }
    }

    #[test]
    fn a_codex_api_key_login_ignores_leftover_tokens() {
        for mode in [r#""auth_mode":"apikey","#, ""] {
            let json = format!(r#"{{{mode}"OPENAI_API_KEY":"k","tokens":{{"access_token":"{EXPIRED}"}}}}"#);
            assert_eq!(codex_auth_with(&json), AuthState::LoggedIn, "{mode}");
        }
    }

    #[test]
    fn resolves_on_the_given_path_only() {
        let d = tempfile::tempdir().unwrap();
        let bin = d.path().join("faketool");
        std::fs::write(&bin, "#!/bin/sh\necho 1.2.3\n").unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        let path = format!("/nonexistent:{}", d.path().display());
        assert_eq!(resolve("faketool", &path), Some(bin.clone()));
        assert_eq!(resolve("faketool", "/usr/bin"), None);
        let env = LoginEnv {
            vars: [("PATH".to_string(), path)].into_iter().collect(),
            source: crate::sessions::env::Source::LoginShell,
        };
        assert_eq!(version_of(&bin, &env).as_deref(), Some("1.2.3"));
    }
}
