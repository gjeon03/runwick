use super::*;
use crate::client::{FrameWriter, Transport};
use crate::views::docs::{
    Entry,
    model::{Body, Doc},
};
use runwick_core::rpc::{Message, ResBody};
use runwick_core::wire::{Decoder, Frame, write_frame};
use serde_json::{Value, json};
use std::io::{self, Read};
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex};

struct Socket(UnixStream);

impl Transport for Socket {
    fn open(&self) -> io::Result<(Box<dyn Read + Send>, Box<dyn FrameWriter>)> {
        Ok((Box::new(self.0.try_clone()?), Box::new(self.0.try_clone()?)))
    }

    fn describe(&self) -> String {
        "저장 시험".into()
    }
}

/// The peer chooses when each RPC commits. Pumping the normal callbacks also lets a
/// shutdown request overlap an autosave and a later edit without depending on timing.
struct Peer {
    socket: UnixStream,
    decoder: Decoder,
}

impl Peer {
    fn next(&mut self, app: &mut App, method: &str) -> (u64, Value) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            for task in app.hub.pump().1 {
                task(app);
            }
            if let Some(Frame::Message(Message::Req { id, method: got, params })) = self.decoder.next_frame().unwrap() {
                assert_eq!(got, method);
                return (id, params);
            }
            let mut buf = [0; 8192];
            match self.socket.read(&mut buf) {
                Ok(0) => panic!("peer closed"),
                Ok(n) => self.decoder.push(&buf[..n]),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(1)),
                Err(e) => panic!("{e}"),
            }
            assert!(Instant::now() < deadline, "waiting for {method}");
        }
    }

    fn reply(&mut self, id: u64, body: ResBody) {
        write_frame(&mut self.socket, &Frame::Message(Message::Res { id, body })).unwrap();
    }

    fn connect(app: &mut App) -> Self {
        let (socket, client) = UnixStream::pair().unwrap();
        socket.set_nonblocking(true).unwrap();
        app.hub.connect(HostKey::Local, Arc::new(Socket(client)));
        let mut peer = Self { socket, decoder: Decoder::new() };
        let (hello, _) = peer.next(app, "host.hello");
        peer.reply(
            hello,
            ResBody::Ok(json!({
                "host_id": uuid::Uuid::nil(), "device_name": "test", "version": "test", "os": "test",
                "arch": "test", "home": "", "started_at": "2026-12-01T00:00:00Z", "pid": 1, "client_id": 7
            })),
        );
        let deadline = Instant::now() + Duration::from_secs(10);
        while !app.hub.state(HostKey::Local).is_connected() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
        peer
    }
}

#[test]
fn shutdown_waits_for_the_latest_drafts_and_layout_and_propagates_write_failure() {
    for fail_layout in [false, true] {
        let mut app = App::offline(&egui::Context::default());
        let mut host = Peer::connect(&mut app);
        let ws = WsKey { host: HostKey::Local, id: uuid::Uuid::new_v4() };
        let key = (ws, "work.md".to_owned());
        let mut doc = Doc::new(ws, &key.1);
        doc.body = Body::Text;
        doc.text = "first".into();
        app.feat.docs.entries.insert(key.clone(), Entry::new(doc));
        app.ui.sidebar_width = 276.0;

        on_connected(&mut app);
        let (layout_read, _) = host.next(&mut app, "kv.get");
        host.reply(layout_read, ResBody::Ok(Value::Null));
        // Handled before the drafts are asked for, so the next callback is the one of the drafts.
        let deadline = Instant::now() + Duration::from_secs(10);
        while !app.shell.layout.restored {
            for task in app.hub.pump().1 {
                task(&mut app);
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
        crate::views::docs::on_event(&mut app, HostKey::Local, crate::client::EVENT_CONN_READY, &Value::Null);
        let (draft_read, _) = host.next(&mut app, "kv.get");
        host.reply(draft_read, ResBody::Ok(Value::Null));

        // Hold an earlier draft write open while the document changes and quit is requested.
        let deadline = Instant::now() + Duration::from_secs(10);
        let tasks = loop {
            let tasks = app.hub.pump().1;
            if !tasks.is_empty() {
                break tasks;
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        };
        for task in tasks {
            task(&mut app);
        }
        assert!(!crate::views::docs::drafts_ready_for_shutdown(&mut app).unwrap());
        let (old_write, request) = host.next(&mut app, "kv.put");
        assert_eq!(request["value"][0]["text"], "first");

        app.feat.docs.entries.get_mut(&key).unwrap().doc.text = "second".into();
        let result = Arc::new(Mutex::new(None));
        let callback = result.clone();
        save_before_shutdown(&mut app, move |_, res| *callback.lock().unwrap() = Some(res));
        assert!(result.lock().unwrap().is_none());
        host.reply(old_write, ResBody::Ok(Value::Null));

        let (new_write, request) = host.next(&mut app, "kv.put");
        assert_eq!(request["key"], "docs.drafts");
        assert_eq!(request["value"][0]["text"], "second");
        assert!(result.lock().unwrap().is_none());
        host.reply(new_write, ResBody::Ok(Value::Null));

        let (layout_write, request) = host.next(&mut app, "kv.put");
        assert_eq!(request["key"], KEY);
        assert_eq!(request["value"]["sidebar_width"], 276.0);
        assert!(result.lock().unwrap().is_none());
        app.ui.sidebar_width = 288.0;
        host.reply(layout_write, ResBody::Ok(Value::Null));

        let (latest_write, request) = host.next(&mut app, "kv.put");
        assert_eq!(request["value"]["sidebar_width"], 288.0);
        assert!(result.lock().unwrap().is_none());
        if fail_layout {
            host.reply(latest_write, ResBody::Err(RpcError::internal("test failure")));
        } else {
            host.reply(latest_write, ResBody::Ok(Value::Null));
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        while result.lock().unwrap().is_none() {
            for task in app.hub.pump().1 {
                task(&mut app);
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(result.lock().unwrap().as_ref().unwrap().is_err(), fail_layout);
        app.hub.disconnect(HostKey::Local);
    }
}
