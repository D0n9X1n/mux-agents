//! The keeper's link to its core (R11 keeper): the core side of the driver's host, over the raw client only. One
//! connection carries the subscription (`events.subscribe`, then notifications); every call (`hello`,
//! `terminal.list`, `terminal.send`) uses its own short connection with its own deadline, so a slow call never
//! stalls the event stream. A lost subscription is reconnected on the next look, and its snapshot replaces the
//! keeper's facts.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::goals::rpc::{self, Conn, Failed, Note};

/// How long one call may take.
pub const CALL: Duration = Duration::from_secs(5);

/// The longest a send may wait for hc: hc holds a send for a person's draft for up to 60 s after their last key.
pub const SEND: Duration = Duration::from_secs(75);

/// The core's events and calls, at one endpoint.
pub struct Link {
    endpoint: PathBuf,
    events: Option<Conn>,
    next_id: u64,
    /// A snapshot taken by the last (re)subscribe, not yet handed out.
    snapshot: Option<Vec<Value>>,
    /// The subscription's last sequence: after a `missed`, events at or below a fresh snapshot's are ignored.
    seq: u64,
}

impl Link {
    pub fn new(endpoint: PathBuf) -> Link {
        Link {
            endpoint,
            events: None,
            next_id: 0,
            snapshot: None,
            seq: 0,
        }
    }

    fn id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    /// One call on its own connection.
    pub fn call(&mut self, method: &str, params: Value, within: Duration) -> Result<Value, Failed> {
        let deadline = Instant::now() + within;
        let id = self.id();
        rpc::connect(&self.endpoint, deadline)?.call(id, method, params, deadline)
    }

    /// The core id a `hello` returns, or None when the core does not answer.
    pub fn hello(&mut self) -> Option<String> {
        self.call("hello", json!({}), CALL)
            .ok()?
            .get("core")?
            .get("id")?
            .as_str()
            .filter(|id| !id.is_empty())
            .map(String::from)
    }

    /// Every live terminal (`terminal.list`), or None when the core does not answer.
    pub fn terminals(&mut self) -> Option<Vec<Value>> {
        if let Some(s) = self.snapshot.take() {
            return Some(s);
        }
        let r = self.call("terminal.list", json!({}), CALL).ok()?;
        // terminal.list answers {terminals: [...]} (ListResult), or a bare list.
        match r.get("terminals") {
            Some(Value::Array(a)) => Some(a.clone()),
            _ => r.as_array().cloned(),
        }
    }

    /// A send request as built by the rules (`keeper_spec::send_request`): its whole response line, as the rules
    /// read it (`keeper_spec::sent`). None when the core did not answer.
    pub fn send(&mut self, request: &Value) -> Option<Value> {
        let deadline = Instant::now() + SEND;
        let mut conn = rpc::connect(&self.endpoint, deadline).ok()?;
        conn.send(request, deadline).ok()?;
        let line = conn.next_line(deadline).ok()?;
        serde_json::from_slice(&line).ok()
    }

    /// The events that arrived within `wait`: each `event` notification's params, in order. A lost subscription
    /// is opened again (its snapshot is kept for `terminals`, and the keeper rebuilds its facts from it). None when
    /// the core does not answer.
    pub fn events(&mut self, wait: Duration) -> Option<Vec<Value>> {
        if self.events.is_none() {
            self.subscribe()?;
        }
        let deadline = Instant::now() + wait;
        let mut out = Vec::new();
        loop {
            let conn = self.events.as_mut()?;
            // Already late: read only what is buffered, with a short floor so a quiet stream returns at once.
            let until = deadline.max(Instant::now() + Duration::from_millis(1));
            match conn.next_line(until) {
                Ok(line) => match rpc::note(&line) {
                    Some(Note::Event(params)) => {
                        let seq = params["seq"].as_u64().unwrap_or(0);
                        if seq > self.seq {
                            self.seq = seq;
                            out.push(params);
                        }
                    }
                    Some(Note::Heartbeat(seq)) => self.seq = self.seq.max(seq),
                    Some(Note::Missed) => {
                        // The subscriber fell behind: subscribe again for a fresh snapshot.
                        self.events = None;
                        self.subscribe()?;
                        out.clear();
                    }
                    None => {}
                },
                Err(Failed::TimedOut) => return Some(out),
                Err(_) => {
                    self.events = None;
                    return None;
                }
            }
            if Instant::now() >= deadline {
                return Some(out);
            }
        }
    }

    fn subscribe(&mut self) -> Option<()> {
        let deadline = Instant::now() + CALL;
        let id = self.id();
        let mut conn = rpc::connect(&self.endpoint, deadline).ok()?;
        let r = conn
            .call(
                id,
                "events.subscribe",
                json!({"labels": {"mux.managed": "1"}}),
                deadline,
            )
            .ok()?;
        self.seq = r["seq"].as_u64().unwrap_or(0);
        self.snapshot = r["terminals"].as_array().cloned();
        self.events = Some(conn);
        Some(())
    }

    /// Whether the last look lost the subscription (the keeper then drops its facts for a fresh snapshot).
    pub fn resubscribed(&self) -> bool {
        self.snapshot.is_some()
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::io::{BufRead, Write};

    // A fake core on a private socket: it answers each request by method, and on subscribe sends a snapshot then
    // the given notification lines and keeps that connection open, as a real core does. Each accepted connection is
    // served on its own thread, so a held subscription never delays another call. The handle answers the methods
    // seen, once the client sends `done` or at the 60 s bound.
    fn fake(
        notes: Vec<Value>,
    ) -> (
        crate::testing::TempDir,
        PathBuf,
        std::thread::JoinHandle<Vec<String>>,
    ) {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::{Arc, mpsc};
        // The folder is the caller's to hold: removed when the test ends, a failed assert's included.
        let tmp = crate::testing::TempDir::new();
        let path = tmp.path().join("c.sock");
        let l = std::os::unix::net::UnixListener::bind(&path).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel::<String>();
        let acceptor = {
            let stop = stop.clone();
            std::thread::spawn(move || {
                for s in l.incoming() {
                    if stop.load(Ordering::SeqCst) {
                        return;
                    }
                    let Ok(s) = s else { continue };
                    let (tx, stop, notes) = (tx.clone(), stop.clone(), notes.clone());
                    std::thread::spawn(move || serve(s, &tx, &stop, &notes));
                }
            })
        };
        let wake = path.clone();
        let t = std::thread::spawn(move || {
            let mut methods = Vec::new();
            // A generous bound that only ends a test that never says `done`: a loaded runner never reaches it first.
            let end = Instant::now() + Duration::from_secs(60);
            while let Some(left) = end.checked_duration_since(Instant::now()) {
                match rx.recv_timeout(left) {
                    Ok(m) => {
                        let done = m == "done";
                        methods.push(m);
                        if done {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
            stop.store(true, Ordering::SeqCst);
            // One connect wakes the acceptor so it sees `stop`.
            let _ = std::os::unix::net::UnixStream::connect(&wake);
            let _ = acceptor.join();
            methods
        });
        (tmp, path, t)
    }

    // One connection of the fake core: its request answered; a subscription then held open until the fake stops (at
    // most 60 s).
    fn serve(
        s: std::os::unix::net::UnixStream,
        tx: &std::sync::mpsc::Sender<String>,
        stop: &std::sync::atomic::AtomicBool,
        notes: &[Value],
    ) {
        let _ = s.set_read_timeout(Some(Duration::from_secs(60)));
        let mut r = std::io::BufReader::new(s.try_clone().unwrap());
        let mut line = String::new();
        if r.read_line(&mut line).unwrap_or(0) == 0 {
            return;
        }
        let Ok(v) = serde_json::from_str::<Value>(&line) else {
            return;
        };
        let method = v["method"].as_str().unwrap_or_default().to_string();
        let reply = match method.as_str() {
            "hello" => json!({"core": {"id": "core-a"}}),
            "terminal.list" => json!({"terminals": [{"address": "t1"}]}),
            "terminal.send" => json!({"turn": 4}),
            "events.subscribe" => json!({"seq": 1, "terminals": [{"address": "t9"}]}),
            _ => json!({}),
        };
        let mut s = s;
        let _ = writeln!(
            s,
            "{}",
            json!({"jsonrpc": "2.0", "id": v["id"], "result": reply})
        );
        if method == "events.subscribe" {
            for n in notes {
                let _ = writeln!(s, "{n}");
            }
        }
        let held = method == "events.subscribe";
        let _ = tx.send(method);
        let end = Instant::now() + Duration::from_secs(60);
        while held && !stop.load(std::sync::atomic::Ordering::SeqCst) && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn event(seq: u64, kind: &str) -> Value {
        json!({"jsonrpc": "2.0", "method": "event", "params": {"seq": seq, "terminal": "t9", "type": kind, "data": {}}})
    }

    #[test]
    fn calls_and_events_reach_the_core_and_come_back() {
        let (_tmp, path, t) = fake(vec![
            event(1, "status"),
            event(2, "status"),
            json!({"jsonrpc": "2.0", "method": "heartbeat", "params": {"seq": 2}}),
            event(3, "turn"),
        ]);
        let mut link = Link::new(path);
        assert_eq!(link.hello().as_deref(), Some("core-a"));
        let events = link.events(Duration::from_millis(200)).unwrap();
        // seq 1 is the snapshot's own: only what follows it comes back.
        assert_eq!(
            events
                .iter()
                .map(|e| e["seq"].as_u64().unwrap())
                .collect::<Vec<_>>(),
            [2, 3]
        );
        assert!(link.resubscribed());
        assert_eq!(
            link.terminals().unwrap()[0]["address"],
            "t9",
            "the snapshot first"
        );
        assert!(!link.resubscribed());
        assert_eq!(
            link.terminals().unwrap()[0]["address"],
            "t1",
            "then terminal.list"
        );
        let reply = link
            .send(&json!({"jsonrpc": "2.0", "id": 77, "method": "terminal.send", "params": {"terminal": "t1", "text": "x"}}))
            .unwrap();
        assert_eq!(reply["result"]["turn"], 4);
        let _ = link.call("done", json!({}), Duration::from_millis(500));
        let methods = t.join().unwrap();
        assert!(methods.contains(&"events.subscribe".to_string()));
        assert!(
            !methods.iter().any(|m| m.starts_with("server.")),
            "nothing that may start a core: {methods:?}"
        );
    }

    #[test]
    fn a_core_that_is_not_there_answers_nothing_and_starts_nothing() {
        let tmp = crate::testing::TempDir::new();
        let dir = tmp.path().join("none");
        let mut link = Link::new(dir.join("none.sock"));
        assert_eq!(link.hello(), None);
        assert_eq!(link.terminals(), None);
        assert_eq!(link.events(Duration::from_millis(50)), None);
        assert!(!dir.exists());
    }
}
