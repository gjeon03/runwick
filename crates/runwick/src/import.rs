//! `runwick import`, run by Claude Code or Codex in an ordinary terminal (or with `!` in it):
//! asks the person in the Runwick window whether to continue this conversation there. It sends no
//! id; the host sees which CLI the command runs in.

use crate::agent::{Client, Fail, exit, finish};
use runwick_core::api::import::{Asked, ImportAsk};

pub fn run() -> i32 {
    finish(ask(), &mut std::io::stderr())
}

fn ask() -> Result<i32, Fail> {
    let asked = Client::connect(None).map_err(not_running)?.call::<ImportAsk>(())?;
    println!("{}", next_steps(&asked));
    Ok(exit::OK)
}

fn not_running(f: Fail) -> Fail {
    if f.0 != exit::NO_HOST {
        return f;
    }
    // Codex may forbid its commands to connect: then the app can still do it.
    Fail(
        f.0,
        format!(
            "Runwick에 연결하지 못했어요. Runwick이 켜져 있는지 확인하거나, Runwick의 ＋ 옆 메뉴에서 \
             '터미널 대화 가져오기…'를 눌러 주세요 / cannot reach Runwick; open it, or import from its menu\n{}",
            f.1
        ),
    )
}

fn next_steps(a: &Asked) -> String {
    format!(
        "Runwick 창에 물어봤어요: {} 대화 \"{}\" ({})\n\
         1. Runwick 창에서 '가져오기'를 누르세요 / press 가져오기 in the Runwick window\n\
         2. 여기서 이 대화를 끝내면(/exit) Runwick에서 이어서 열려요 / then end this conversation here",
        a.tool.label(),
        a.title,
        a.folder
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_host_points_to_the_menu_and_keeps_the_reason() {
        let Fail(code, text) = not_running(Fail(exit::NO_HOST, "permission denied".into()));
        assert_eq!(code, exit::NO_HOST);
        assert!(text.contains("터미널 대화 가져오기") && text.contains("permission denied"), "{text}");
        assert_eq!(not_running(Fail(exit::ERROR, "x".into())).1, "x");
    }
}
