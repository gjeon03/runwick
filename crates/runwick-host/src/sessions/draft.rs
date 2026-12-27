//! Window-requested delivery of a held draft. Receipts live with their run so even a second
//! window after reconnecting can look up an attempt without putting it on the writer twice.

use super::rt::{Rt, RtState, typed_line_after};
use crate::host::{ClientId, Ctx};
use runwick_core::api::sessions::{DraftDelivery, DraftInput, RunIdentity, SendDraft};
use runwick_core::rpc::RpcError;
use std::collections::HashMap;
use std::io::{ErrorKind, Write};
use std::time::{Duration, Instant};
use tokio::sync::watch;
use uuid::Uuid;

pub(super) type Attempts = HashMap<Uuid, watch::Receiver<Option<DraftDelivery>>>;

pub(super) enum Input {
    /// Nothing more comes: close the input.
    End,
    Bytes(Vec<u8>),
    Window {
        client: ClientId,
        run: RunIdentity,
        data: Vec<u8>,
    },
    Draft(DraftWrite),
}

pub(super) struct DraftWrite {
    run: RunIdentity,
    client: ClientId,
    input: DraftInput,
    queued: Instant,
    reply: Option<watch::Sender<Option<DraftDelivery>>>,
}

const CHANGED: &str = "대상 실행이 바뀌었어요. 현재 터미널에서 초안을 확인해 주세요.";
const OWNER: &str = "이 창에 입력권이 없어요. 터미널에서 입력권을 확인해 주세요.";

pub(super) async fn send(ctx: Ctx, p: SendDraft) -> Result<DraftDelivery, RpcError> {
    let Some(rt) = ctx.host.sessions.get(p.id) else { return Ok(DraftDelivery::Rejected(CHANGED.into())) };
    let mut receipt = {
        let mut st = rt.lock();
        if st.chatting().is_some() {
            return Ok(DraftDelivery::Rejected(CHANGED.into()));
        }
        let allowed = st.may_control(ctx.client.id);
        let Some(run) = st.run.as_mut().filter(|r| r.identity == p.run) else {
            return Ok(DraftDelivery::Rejected(CHANGED.into()));
        };
        if let Some(receipt) = run.attempts.get(&p.attempt) {
            receipt.clone()
        } else {
            let (reply, receipt) = watch::channel(None);
            run.attempts.insert(p.attempt, receipt.clone());
            if !allowed {
                reply.send_replace(Some(DraftDelivery::Rejected(OWNER.into())));
            } else {
                let draft = DraftWrite {
                    run: p.run,
                    client: ctx.client.id,
                    input: p.text,
                    queued: Instant::now(),
                    reply: Some(reply),
                };
                // Dropping an undelivered queue entry resolves its receipt without a write.
                let _ = run.input.send(Input::Draft(draft));
            }
            receipt
        }
    };

    // Neither a blocked PTY write nor a duplicate request holds the runtime lock.
    let wait = receipt.wait_for(Option::is_some);
    match tokio::time::timeout(Duration::from_secs(5), wait).await {
        Ok(Ok(answer)) => Ok(answer.clone().unwrap()),
        _ => Ok(DraftDelivery::Uncertain),
    }
}

impl DraftWrite {
    fn denied(&self, st: &RtState) -> Option<&'static str> {
        if st.run.as_ref().is_none_or(|r| r.identity != self.run) {
            Some(CHANGED)
        } else if !st.may_control(self.client) {
            Some(OWNER)
        } else {
            None
        }
    }

    pub(super) fn write(mut self, rt: &Rt, writer: &mut impl Write) {
        // If the writer itself disappears after this point, a closed receipt means uncertain.
        let reply = self.reply.take().expect("one writer per draft");
        let bracketed = {
            let st = rt.lock();
            if let Some(reason) = self.denied(&st) {
                reply.send_replace(Some(DraftDelivery::Rejected(reason.into())));
                return;
            }
            st.brackets_pastes()
        };
        let bytes = match self.input.encode(bracketed) {
            Ok(bytes) => bytes,
            Err(decision) => {
                reply.send_replace(Some(decision));
                return;
            }
        };
        let mut written = 0;
        let outcome = loop {
            {
                let mut st = rt.lock();
                if let Some(reason) = self.denied(&st) {
                    break incomplete(written, reason);
                }
                if matches!(self.input, DraftInput::Mixed { .. }) && bracketed != st.brackets_pastes() {
                    break incomplete(written, "터미널의 붙여넣기 모드가 바뀌었어요. 현재 화면을 확인해 주세요.");
                }
                st.owner = Some(self.client);
                // Before the write: the answer can be here before the write returns.
                st.has_input = true;
            }
            match writer.write(&bytes[written..]) {
                Ok(0) => break incomplete(written, "터미널이 입력을 받지 않았어요."),
                Ok(n) => {
                    written += n;
                    let mut st = rt.lock();
                    if st.run.as_ref().is_some_and(|r| r.identity == self.run) {
                        // A newer key already queued by a window has newer input-line state.
                        if st.last_input.is_none_or(|last| last <= self.queued) {
                            st.last_input = Some(self.queued);
                            st.last_input_but_focus = Some(self.queued);
                            st.typed_line = typed_line_after(st.typed_line, &bytes[written - n..written]);
                            st.bell_at = None;
                        }
                    }
                    if written == bytes.len() {
                        break DraftDelivery::Written;
                    }
                }
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) => break incomplete(written, &format!("터미널에 쓰지 못했어요. {e}")),
            }
        };
        reply.send_replace(Some(outcome));
    }
}

impl Drop for DraftWrite {
    fn drop(&mut self) {
        if let Some(reply) = self.reply.take() {
            reply.send_replace(Some(DraftDelivery::Rejected("터미널 입력이 닫혔어요.".into())));
        }
    }
}

fn incomplete(written: usize, reason: &str) -> DraftDelivery {
    if written == 0 { DraftDelivery::Rejected(reason.into()) } else { DraftDelivery::Uncertain }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sessions::{run::Run, term::Size};
    use runwick_core::api::sessions::Tool;
    use std::io;

    struct Writer {
        room: usize,
        bytes: Vec<u8>,
    }

    impl Write for Writer {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            if self.room == 0 {
                return Err(ErrorKind::BrokenPipe.into());
            }
            let n = self.room.min(data.len()).min(2);
            self.bytes.extend_from_slice(&data[..n]);
            self.room -= n;
            Ok(n)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn send_input(input: DraftInput, bracketed: bool, room: usize, owner: ClientId) -> (Vec<u8>, DraftDelivery) {
        let run = RunIdentity { instance: Uuid::new_v4(), seq: 1 };
        let rt = Rt::new(Uuid::new_v4(), Tool::Shell, Size::clamped(80, 24));
        let mut writer = Writer { room, bytes: Vec::new() };
        let (reply, receipt) = watch::channel(None);
        let draft = DraftWrite { run, input, client: 1, queued: Instant::now(), reply: Some(reply) };
        {
            let mut st = rt.lock();
            st.run = Some(Run {
                identity: run,
                attempts: Default::default(),
                pid: 1,
                input: std::sync::mpsc::channel().0,
                master: std::fs::File::open("/dev/null").unwrap().into(),
                chat: false,
                stopped: false,
            });
            st.owner = Some(owner);
            if bracketed {
                st.screen.model_mut().advance(b"\x1b[?2004h");
            }
        }
        draft.write(&rt, &mut writer);
        (writer.bytes, receipt.borrow().clone().unwrap())
    }

    fn write(room: usize, owner: ClientId) -> (Vec<u8>, DraftDelivery) {
        send_input("hello".into(), false, room, owner)
    }

    #[test]
    fn mixed_draft_checks_the_current_pty_mode_before_writing_any_keys() {
        use runwick_core::api::sessions::DraftPart;
        let parts = vec![DraftPart::Keys("x".into()), DraftPart::Paste("한\n글".into()), DraftPart::Keys("\n".into())];
        let draft = DraftInput::Mixed { parts: parts.clone(), confirm_lines: false };
        assert_eq!(send_input(draft.clone(), false, 100, 1), (vec![], DraftDelivery::ConfirmPaste));
        assert_eq!(
            send_input(draft, true, 100, 1),
            ("x\x1b[200~한\n글\x1b[201~\r".as_bytes().to_vec(), DraftDelivery::Written)
        );
        let confirmed = DraftInput::Mixed { parts, confirm_lines: true };
        assert_eq!(send_input(confirmed, false, 100, 1), ("x한\r글\r".as_bytes().to_vec(), DraftDelivery::Written));
    }

    #[test]
    fn only_a_full_write_confirms_the_draft() {
        let (bytes, status) = write(0, 1);
        assert!(bytes.is_empty() && matches!(status, DraftDelivery::Rejected(_)));
        assert_eq!(write(3, 1), (b"hel".to_vec(), DraftDelivery::Uncertain));
        assert_eq!(write(5, 1), (b"hello".to_vec(), DraftDelivery::Written));
        let (bytes, status) = write(5, 2);
        assert!(bytes.is_empty() && matches!(status, DraftDelivery::Rejected(_)));
    }
}
