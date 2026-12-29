<p align="center">
  <img src="assets/icons/runwick-512.png" alt="Runwick 아이콘" width="120" height="120">
</p>
<h1 align="center">Runwick · 런윅</h1>
<p align="center">AI 코딩 CLI의 실행과 기록을 한곳에서 이어 가는 macOS 네이티브 작업실</p>
<p align="center">
  <a href="https://gjeon03.github.io/runwick/">사이트</a> ·
  <a href="https://github.com/gjeon03/runwick/releases">다운로드</a> ·
  <a href="#english">English</a>
</p>

![산책 지도 예제의 기본 공간에서 산책로 검색 결과와 핀을 남긴 답변을 함께 연 Runwick 화면](site/assets/history.png)

Runwick은 Claude Code·Codex·셸을 원래 CLI 화면 그대로 쓰면서, 프로젝트마다 실행과 대화 맥락을 이어 가는 앱입니다. Rust와 egui로 만들었으며 UI는 한국어입니다.

## 무엇을 하나요

- **터미널·실행 유지** — 프로젝트 → 작업 공간 → 세션으로 이동하고, 폴더를 열면 기본 공간에서 바로 시작합니다. 한글 입력·색·붙여넣기·마우스를 지원하며, 창을 닫아도 CLI 실행은 유지됩니다. 다시 열면 같은 실행에 연결하고 메뉴 막대에서 확인할 일과 실행 수를 봅니다.
- **모아 보기** — 여러 프로젝트의 세션을 골라 한 화면에서 탭으로 전환하거나 나눠서 봅니다. 탭을 닫으면 모아 보기에서만 빠지고 실행은 계속됩니다.
- **터미널 대화 가져오기** — 일반 터미널에서 하던 Claude Code·Codex 대화를 같은 대화로 이어서 합니다. `＋` 옆 메뉴에서 고르거나, 설정에서 켠 뒤 터미널의 CLI에게 "이 대화를 Runwick에서 이어서 하게 해줘"라고 말합니다. 터미널에서 대화를 끝낸 뒤에 열리고 원래 기록은 바꾸지 않습니다.
- **채팅과 터미널** — Claude·Codex 세션과 비서를 채팅 화면이나 원래 터미널로 씁니다. 채팅에서는 메시지와 이미지를 보내고, 답변을 서식대로 읽고, 승인 요청에 답합니다. 대화에 나온 작업 공간 파일을 열거나 로컬 웹 앱을 미리 볼 수 있습니다.
- **노트** — 프로젝트별 노트를 CLI 옆 탭에 열고, 모든 프로젝트에서 같은 빠른 메모를 오른쪽 패널에서 씁니다. 자동으로 저장하며 내용을 CLI에 바로 붙여 넣을 수 있습니다.
- **기록·검색·핀** — CLI가 남기는 대화 파일을 읽어 기록을 만들고 한국어 부분 검색을 지원합니다. 메시지와 터미널 발췌를 핀으로 고정할 수 있습니다.
- **파일·문서** — 파일 트리와 이름 검색, Markdown·텍스트 편집과 미리보기, 코드 보기를 제공합니다. CLI가 같은 파일을 바꾸면 덮어쓰지 않고 3열 비교로 확인합니다.
- **타임라인·이어하기** — 세션·대화 활동·핀·커밋·파일·협업 기록을 날짜별로 모아 보고, 이어하기 카드로 다음 작업을 시작합니다. 관측한 기록만 보여 주며 AI 요약은 만들지 않습니다.
- **협업** — CLI 안에서 다른 CLI에 일을 맡기고 결과를 받습니다. 맡긴 일을 원래 대화 옆에서 보거나 입력권을 가져와 직접 대화할 수 있고, Git worktree로 작업을 분리하고 통합 충돌을 처리할 수 있습니다.
- **환경변수·새로고침** — 환경변수는 전체 공통 설정으로 관리하고 비밀값은 macOS 키체인에 저장합니다(리눅스 기기에서는 본인만 읽을 수 있는 파일). 설정 변경은 같은 대화를 유지하는 세션 새로고침으로 적용합니다.
- **GitHub 백업·동기화** — 비공개 저장소에 기록·핀·타임라인·역할·설정을 백업하고 다른 컴퓨터에서 이어 씁니다. 비밀값은 동기화에서 제외합니다.
- **여러 기기** — SSH로 다른 Mac이나 **리눅스 컴퓨터**의 Runwick에 연결해 같은 사이드바에서 원격 작업 공간을 사용합니다. 각 기기가 자신의 실행을 유지하므로 연결이 끊겨도 작업은 계속됩니다. 리눅스에는 기기를 추가할 때 창 없는 Runwick을 앱이 설치합니다. 앱을 업데이트한 뒤에는 **설정 → 기기**에서 기기도 같은 버전으로 올립니다. [검증 범위](#알려진-한계)

창을 닫는 것과 작업을 끝내는 것은 별개입니다. **작업까지 종료**는 관리 중인 실행이 실제로 멈췄는지 확인한 뒤 끝냅니다. 재부팅 후에는 기록과 마지막 화면을 복원하고, 재개할 세션은 사용자가 직접 고릅니다.

## 설치

배포 ZIP은 **Apple Silicon(arm64), macOS 11 이상**용입니다. Claude Code나 Codex를 사용하려면 해당 CLI를 별도로 설치해야 합니다.

1. [GitHub Releases](https://github.com/gjeon03/runwick/releases)에서 ZIP 파일을 다운로드합니다.
2. 압축을 풀고 `Runwick.app`을 `/Applications`로 옮깁니다.
3. 현재 배포 번들은 **ad-hoc 서명**을 사용합니다. 처음 실행할 때 Finder에서 앱을 우클릭하고 **열기**를 선택하세요. 실행이 차단되면 다음 명령으로 해당 앱의 격리 속성을 제거한 뒤 다시 엽니다.

```sh
xattr -dr com.apple.quarantine /Applications/Runwick.app
```

Developer ID 서명과 공증은 아직 적용하지 않았습니다.

앱을 교체한 뒤 이전 실행 관리자에 연결하면 새 창은 세션을 읽기 전용으로 표시합니다. 작업을 마친 뒤 상단의 **업데이트 적용**에서 멈출 실행을 확인하고 실행 관리자를 갱신하면 대화 보기와 입력을 사용할 수 있습니다.

## 소스에서 빌드

[rustup](https://rustup.rs)으로 설치한 **Rust stable**과 **Xcode 또는 Command Line Tools**가 필요합니다. 저장소 루트에서 실행하세요.

```sh
RUNWICK_HOME="$(mktemp -d)" cargo run -p runwick
sh scripts/bundle-macos.sh
```

앱에 넣는 리눅스용 실행 파일도 함께 빌드하므로 두 번째 명령에는 `zig`, `cargo-zigbuild`와 리눅스 Rust 타깃이 필요합니다. 설치 명령은 [scripts/build-linux-host.sh](scripts/build-linux-host.sh) 맨 위에 있습니다.

첫 명령은 임시 데이터 폴더로 개발용 앱을 실행하며, 호스트는 자동으로 시작합니다. 두 번째 명령은 release 빌드와 ad-hoc 서명을 거쳐 `dist/Runwick.app`을 만듭니다. 평소 사용에는 이 번들을 사용하세요. 개발 중 번들을 시험할 때도 임시 `RUNWICK_HOME`을 사용합니다.

명시한 `RUNWICK_HOME`이 소켓 경로로 쓰기에 길면, macOS의 `confstr(_CS_DARWIN_USER_TEMP_DIR)`로 얻은 사용자 전용 임시 폴더에 `runwick-<hash>.sock`을 둡니다. 현재 사용자 소유이고 그룹·다른 사용자가 쓸 수 없는 폴더인지, 소켓 경로가 104바이트 미만인지 확인합니다. 이 검증에 실패할 때만 기존 `~/.runwick/run/<hash>.sock`을 사용합니다. 기본 홈의 경로와 명시한 `RUNWICK_SOCKET`은 그대로 유지됩니다. 개발 환경에서 전용 임시 폴더를 사용할 수 없다면 짧은 임시 `RUNWICK_HOME`을 지정하세요.

Xcode 사용권에 아직 동의하지 않았다면 링크 단계가 실패할 수 있습니다. `sudo xcodebuild -license accept`로 동의하거나, 명령 앞에 다음처럼 `DEVELOPER_DIR`를 지정해 Command Line Tools로 빌드합니다.

```sh
DEVELOPER_DIR=/Library/Developer/CommandLineTools sh scripts/bundle-macos.sh
```

워크스페이스 테스트:

```sh
RUNWICK_HOME="$(mktemp -d)" cargo test --workspace
```

## CLI 안에서 쓰는 명령

Runwick이 띄운 터미널에서는 `runwick` 명령이 `PATH`에 있습니다.

Codex는 새 실행과 재개 모두 `--no-daemon`으로 시작해, 도구 명령이 Runwick 세션 안에서 실행됩니다(0.167.0 기준). 협업 안내를 켜면 `runwick`의 절대 경로와 사용법을 실행 시 전달하고, `inherit = "core"` 설정에서도 필요한 공개 환경값을 넘깁니다. Codex가 위임할 때는 로컬 소켓 접근을 위해 Codex의 권한 승격을 요청하므로, 사람이 화면에서 승인해야 합니다. 읽기·대기 명령(`wait`, `result`, `workers`, `status`)은 하위 명령 단위 접두어(`prefix_rule`)를 제안하므로, 처음 승인할 때 "다시 묻지 않기"를 고르면 그 명령은 다시 묻지 않습니다. 작업자를 만들거나 지시하는 `delegate`·`send`는 매번 승인합니다. `runwick` 경로에 공백·특수문자가 있으면 접두어가 맞지 않아 매번 승인해야 합니다. Codex 작업자는 `runwick report` 대신 최종 답변에 결과를 남기고, Runwick이 대화 기록에서 읽어 갑니다. 2026-11-07에 실제 Claude Code 2.1.319와 codex-cli 0.167.0으로 양방향 위임, 재개 후 위임, `wait` 접두어 허용 후 재승인 없는 호출을 확인했습니다.

위임 결과의 변경 파일은 전달 직전 저장한 경로별 상태와 비교합니다. 기존 수정·미추적 파일은 이후 다시 바뀐 경우에만 포함하며, 호스트 재시작 뒤에도 같은 기준을 씁니다. 동시에 같은 폴더에서 작업한 실행이 있으면 변경 출처 확인 표시를 유지합니다. 기준 상태를 읽지 못했거나 수집 한도를 넘으면 파일을 추정해 나열하지 않습니다.

| 명령 | 내용 |
| --- | --- |
| `runwick delegate --tool codex "할 일"` | 다른 CLI에 일을 맡기고 작업자 ID 출력 |
| `runwick workers` · `runwick status` | 맡긴 작업자 목록과 협업 상태 확인 |
| `runwick wait <id>` · `runwick result <id>` | 완료 대기와 결과 확인: 요약·바뀐 파일·검증·남은 일 |
| `runwick send <id> "후속 지시"` | 자기 작업자에게 후속 지시 전달 |
| `runwick report --summary "…"` | 작업자가 결과 보고 |
| `runwick import` | 일반 터미널의 CLI에서 실행: 이 대화를 Runwick으로 가져올지 창에 물어봄 |

## 데이터와 동기화

- **로컬 저장** — 데이터는 `~/.runwick`에 저장하며 폴더 권한은 `0700`입니다. 기록은 SQLite로 보관합니다. `RUNWICK_HOME`으로 다른 위치를 지정할 수 있습니다.
- **GitHub 동기화** — 비공개 저장소에 기록·핀·타임라인·역할·설정을 올립니다. 키체인에 저장한 비밀값은 제외하며, 다른 컴퓨터에서 받은 환경변수 값은 검토한 뒤에만 적용합니다.
- **겹친 변경** — 두 컴퓨터에서 같은 항목을 수정하면 적용되지 않은 쪽의 내용을 **겹친 변경**에 남깁니다.
- **로컬 백업** — 이 컴퓨터 디스크에 서명된 백업을 만들 수 있습니다.

프로젝트별 환경 설정은 `.env` 등 프로젝트 도구에서 관리합니다. Runwick의 환경변수 설정은 전체 공통입니다.

## 보안 범위

- 호스트 소켓과 데이터 폴더는 사용자 본인만 접근할 수 있습니다.
- **Runwick 창**은 환경변수·동기화·백업·세션 입력을 다룹니다. 호스트는 창 토큰, 연결한 프로세스의 실행 파일과 실행 계보를 확인합니다. 원격 창은 SSH 로그인 여부도 확인합니다.
- **일반 CLI 세션**은 자기 협업 범위에서 작업자를 만들고, 지시·대기·결과 보고를 할 수 있습니다. 명령마다 호출 세션과 작업자 관계를 확인합니다.
- **비서 세션**은 v0.2.0부터 쓸 수 있습니다. 호스트가 프로세스 계보로 확인한 비서만 `runwick ctl`로 다른 프로젝트를 조회하거나 작업을 맡길 수 있습니다. 민감한 조작은 창에서 확인 카드를 승인해야 하며, 비밀값·설정·동기화·백업·기기 관리는 창 전용입니다. [비서의 권한과 확인 절차](docs/assistant.md)
- 동기화로 받은 환경변수는 검토 전까지 적용하지 않습니다. 호스트가 프로젝트 폴더에서 Git을 실행할 때는 저장소 설정의 hook·fsmonitor·filter를 끕니다.
- **완전한 격리는 아닙니다.** 같은 사용자로 실행되는 프로그램은 키체인과 데이터 파일을 직접 읽을 수 있습니다. 이 경계는 실수와 프롬프트 주입을 줄이기 위한 장치입니다.
- Runwick 터미널 안에서 띄운 Runwick 창에는 창 권한을 부여하지 않습니다. 개발 중 앱 창은 `open`이나 Finder로 실행하세요.
- `scripts/bundle-macos.sh`로 만든 번들은 hardened runtime으로 서명하며 검증용 훅을 제외한 release 빌드입니다. `cargo run` 개발 빌드에는 이 보호가 없으므로 임시 `RUNWICK_HOME`과 함께 사용하세요.

## 구조

| 경로 | 역할 |
| --- | --- |
| [crates/runwick-core](crates/runwick-core) | 통신 규격·기능별 API 타입·데이터 경로·터미널 출력 안전장치 |
| [crates/runwick-host](crates/runwick-host) | 실행 호스트: PTY·터미널 상태·SQLite·기록 수집·타임라인·협업·동기화·백업·기기 |
| [crates/runwick-app](crates/runwick-app) | egui UI: 제목 막대·사이드바·탭·패널·터미널·기능별 화면 |
| [crates/runwick](crates/runwick) | 실행 파일: 앱·`host`·`menubar`·에이전트용 하위 명령 |
| [assets](assets) | 앱 아이콘과 글꼴·아이콘 자산(Geist·JetBrains Mono·Lucide, 각 라이선스 동봉) |

## 문서

배포 기준은 **v0.2.5**입니다. [v0.2.5 릴리스](https://github.com/gjeon03/runwick/releases/tag/v0.2.5) · [요청 권한 코드](crates/runwick-host/src/router.rs)

기획 문서와 디자인 시안에는 구현 전 제안이 포함되어 있습니다. 확정된 결정과 구현 상태, 남은 검증은 결정 기록에서 확인할 수 있습니다. [결정 기록](docs/decisions.md)

| 문서 | 내용 |
| --- | --- |
| [결정 기록](docs/decisions.md) | 사용자 결정·구현 기술 선택·남은 검증 |
| [UI 디자인 시안](docs/design/README.md) | 51개 흐름 화면과 공통 부품, Graphite Wick 시각 기준 |
| [전체 제품 기획](docs/product-spec.md) | 제품 범위와 기록·설정·책임 경계 |
| [협업·오케스트레이션](docs/orchestration.md) | 위임·입력권·작업 공간·결과·실패·복구 |
| [화면 명세](docs/ui-spec.md) | 화면과 패널의 정보·행동·상태·반응형 |
| [사용 흐름·수용 기준](docs/user-flows.md) | 사용 흐름·예외 처리·검증 기준 |
| [제품 방향](docs/product-direction.md) | 사용 흐름과 차별점 가설 |
| [데이터 이전 검토](docs/data-migration.md) | 초기 설계 검토 기록이며 앱 기능에는 포함되지 않음 |
| [Herdr 조사](docs/research/herdr.md) · [협업 코드 비교](docs/research/collaboration-models.md) · [원격 조사](docs/research/orca-remote.md) · [세션 새로고침 조사](docs/research/session-refresh.md) | 설계 근거와 검증 과제 |

## 알려진 한계

- **배포 번들** — v0.2.3 ZIP의 SHA-256을 배포 체크섬과 대조했습니다. 압축 안의 실행 파일은 arm64이며 `codesign --verify --strict --deep`을 통과했습니다. 서명 플래그는 `adhoc,runtime`, 번들의 최소 OS는 11.0입니다. Developer ID 서명과 공증은 미적용 상태입니다. [배포 파일](https://github.com/gjeon03/runwick/releases/tag/v0.2.3) · [릴리스 스크립트](scripts/release.sh) · [번들 스크립트](scripts/bundle-macos.sh)
- **로컬 검증** — macOS 27.0.1(arm64) 한 대에서 임시 데이터 폴더와 합성 기록으로 대화 검색, 핀 표시, 원래 공간의 대화 원문을 확인했습니다. 대표 화면은 이 개발 빌드에서 캡처했습니다.
- **실제 CLI 검증** — Claude Code 2.1.319와 codex-cli 0.167.0으로 양방향 위임, Codex 간 위임, 호스트 재시작 후 대화 재개를 확인했습니다. 개발판의 Claude Code 2.1.346 비서는 세션 시작·이동·종료 확인을 통과했습니다. codex-cli 0.177.1 비서는 신뢰 표시가 없는 폴더에서 권한 상승이 거절돼 `ctl`에 연결하지 못했습니다. [협업 시험 기록](docs/decisions.md) · [비서 시험 기록](docs/assistant.md)
- **원격 연결 검증** — 한 Mac에서 시뮬레이션 기기로 원격 경로를 시험했습니다. 두 Mac 사이 실제 SSH 연결은 실기기 검증이 남아 있습니다.
- **리눅스 기기** — Ubuntu 24.04(x86_64) 한 대에 실제 SSH로 설치·연결하고, 셸 작업 중 연결을 끊었다가 다시 이어 결과를 확인했습니다. Claude Code 2.1.358과 codex-cli 0.164.0의 채팅 답변과 기록 저장, 실행이 있는 이전 버전의 업데이트도 확인했습니다. glibc 2.28 이상이 필요하며(Alpine 제외), ARM64용 파일은 빌드만 하고 실행해 보지 않았습니다. 리눅스에서 창을 띄우는 것은 지원하지 않습니다. 로그아웃할 때 사용자 프로세스를 끝내도록 설정한 서버(`KillUserProcesses=yes`)에서는 연결이 끊기면 실행도 끝날 수 있습니다.
- **세션 새로고침 검증** — 설정을 바꾼 뒤 새로고침하는 경로의 Claude Code `--resume`은 가짜 CLI로 시험했습니다. 이 설정 변경 경로는 실제 CLI 검증이 남아 있습니다.
- **분리된 프로세스** — 실행 종료 시 세션에서 완전히 떨어져 나간 프로그램은 종료하지 않고 **계속 실행 중**으로 알립니다. 새 Codex 실행은 공유 서버를 사용하지 않아 자식 도구·MCP 서버가 종료 대상 계보에 포함됩니다. 다른 실행의 공유 서버는 건드리지 않습니다. 다만 Apple 기본 프로그램(예: `/usr/bin/perl`)으로 떨어져 나간 경우에는 macOS가 정보를 숨겨 알리지 못합니다.
- **Git 설정 경쟁** — 호스트가 저장소 설정의 실행 항목을 끄더라도, 같은 순간에 설정 파일을 바꿔 치는 경쟁은 완전히 막지 못합니다. 해당 폴더에 쓸 수 있는 프로그램이 계속 경쟁하는 경우에 해당합니다.
- **Codex 상태 표시** — 입력창에 번호 목록을 쓰는 동안에는 전송 전까지 **선택 필요**로 보일 수 있습니다.
- **미구현 범위** — 밝은 테마와 모바일 앱은 제공하지 않습니다.
- **범위 밖** — 위키, AI 요약, 임베딩·의미 검색, AI 자동 작업은 넣지 않습니다. 여러 프로젝트에 걸친 지식은 CLI 대화 기록을 모으는 별도 메모리 앱이 맡습니다([결정 기록](docs/decisions.md#2026-12-10-지식-기능-제거)).

## 라이선스

[MIT License](LICENSE) · Copyright (c) 2026 gjeon03. 동봉한 글꼴과 아이콘 자산에는 각 자산의 라이선스가 적용됩니다.

## English

Runwick is a macOS-native workroom for Claude Code, Codex, and shell sessions, built with Rust and egui. It keeps the original CLI experience while organizing projects, workspaces, conversations, and files in one place. The UI is in Korean.

- Keep CLI runs alive after closing the window; reconnect when you reopen it.
- Search conversation history, pin messages, and browse or edit Markdown and text files.
- Browse a daily timeline of sessions, pins, commits, files, and collaboration, then pick up where you left off. Runwick does not analyze records with AI.
- Delegate work between CLIs and separate work with Git worktrees.
- Back up and sync records through a private GitHub repository, excluding stored secrets.
- Use another Mac's or a Linux computer's workspaces over SSH; the app installs a windowless Runwick on Linux. Real two-Mac connectivity still needs validation.

**Install:** Download the ZIP from [Releases](https://github.com/gjeon03/runwick/releases), move `Runwick.app` to `/Applications`, then right-click → Open on first launch (ad-hoc signed; not notarized). If blocked, run `xattr -dr com.apple.quarantine /Applications/Runwick.app`. The ZIP contains an Apple Silicon (arm64) binary for macOS 11+. It requires separately installed Claude Code and/or Codex CLI to use those tools. See [known limitations](#알려진-한계) before use.
