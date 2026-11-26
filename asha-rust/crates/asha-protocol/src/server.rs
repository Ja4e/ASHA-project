// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The control-socket server.
//!
//! A port of `ControlServer.cxx` under a tokio ownership model. The C++
//! server serializes all protocol state on the glib main loop; here a
//! single core task owns every connection's [`ConnectionProto`] and
//! processes, in order: accepted connections, request lines from clients,
//! and stream-view publications from the sink. Per-connection I/O tasks are
//! pure transports (async read/write halves) with no protocol knowledge, so
//! the "atomic subscribe-and-snapshot" and "no lost wakeup" guarantees of
//! the single-threaded design carry over unchanged.
//!
//! Differences from the C++ original, all transport-level:
//! * `accept4(SOCK_NONBLOCK)` + `G_IO_OUT` re-arming becomes async socket
//!   I/O with bounded per-write queues.
//! * `MSG_NOSIGNAL` is not needed: Rust ignores SIGPIPE process-wide for
//!   sockets (writes surface as `EPIPE` errors).
//! * The destructor spin-wait handoff is unnecessary: the core task owns
//!   everything and `shutdown()` simply stops accepting, sends best-effort
//!   `SHUTDOWN` events, and lets the connection tasks drain.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{mpsc, oneshot};

use crate::gate::{Gate, StreamControl};
use crate::request::{ConnectionProto, OutputLine, MAX_LINE};
use crate::types::StreamView;

/// Handle the sink uses to notify the server of stream-view changes.
///
/// The sink calls [`publish`](Self::publish) wherever a transition actually
/// happens; the view is snapshotted at notify time (before queueing), like
/// the C++ `PendingPublish` job. Cloning is cheap; the sender never blocks
/// the audio path (an unbounded channel is deliberate: publications are
/// small, rare, and must never be dropped — the C++ design has the same
/// property via an ever-growing job queue drained by idle sources).
#[derive(Clone)]
pub struct ControlPublisher {
    tx: mpsc::UnboundedSender<StreamView>,
}

impl ControlPublisher {
    /// Snapshot `view` and schedule its publication to every subscriber.
    pub fn publish(&self, view: StreamView) {
        let _ = self.tx.send(view);
    }
}

/// Running control server. Dropping it stops accepting; call
/// [`shutdown`](Self::shutdown) for the graceful path (best-effort
/// `SHUTDOWN` events, then close).
pub struct ControlServer {
    path: PathBuf,
    /// `false` if a live socket owned by another sink forced this instance
    /// to disable its control interface (the sink keeps running).
    bound: bool,
    core: Option<CoreHandle>,
    pub_tx: Option<mpsc::UnboundedSender<StreamView>>,
}

struct CoreHandle {
    cmd_tx: mpsc::UnboundedSender<CoreCmd>,
    done_rx: oneshot::Receiver<()>,
}

enum CoreCmd {
    Shutdown,
}

enum ClientMsg {
    Line { id: u64, line: String },
    Closed { id: u64 },
}

impl ControlServer {
    /// Bind `path` and start serving. A stale socket file (no listener) is
    /// unlinked and rebound; a LIVE socket owned by another sink disables
    /// this instance's control interface with a warning (the caller checks
    /// [`bound`](Self::bound)). `""` and `"none"` disable the interface
    /// outright, matching `Config::ControlSocket()`.
    pub fn start(
        path: &str,
        gate: Arc<dyn Gate>,
        streams: Option<Arc<dyn StreamControl>>,
    ) -> std::io::Result<Self> {
        if path.is_empty() || path == "none" {
            return Ok(Self {
                path: PathBuf::new(),
                bound: false,
                core: None,
                pub_tx: None,
            });
        }
        let path = PathBuf::from(path);
        Self::prepare_directories(&path)?;

        if path.exists() && socket_is_live(&path) {
            tracing::warn!(
                "Control socket {} is already served by another instance; \
                 control interface disabled",
                path.display()
            );
            return Ok(Self {
                path,
                bound: false,
                core: None,
                pub_tx: None,
            });
        }

        // Stale socket file: unlink and rebind.
        if path.exists() {
            let _ = std::fs::remove_file(&path);
        }
        let listener = UnixListener::bind(&path)?;
        // Socket 0600 (parent directories were created 0700 above).
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
        }

        let (pub_tx, pub_rx) = mpsc::unbounded_channel();
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (done_tx, done_rx) = oneshot::channel();

        tokio::spawn(core_task(CoreDeps {
            listener,
            gate,
            streams,
            publish_rx: pub_rx,
            cmd_rx,
            done_tx,
            socket_path: path.clone(),
        }));

        Ok(Self {
            path,
            bound: true,
            core: Some(CoreHandle { cmd_tx, done_rx }),
            pub_tx: Some(pub_tx),
        })
    }

    /// Whether this instance actually owns the control socket.
    pub fn bound(&self) -> bool {
        self.bound
    }

    pub fn socket_path(&self) -> &Path {
        &self.path
    }

    /// Handle the sink uses to publish stream-view changes. Publications
    /// are no-ops when the interface is disabled.
    pub fn publisher(&self) -> ControlPublisher {
        match &self.pub_tx {
            Some(tx) => ControlPublisher { tx: tx.clone() },
            None => ControlPublisher {
                tx: new_never_channel(),
            },
        }
    }

    /// Graceful shutdown: stop accepting, deliver best-effort `SHUTDOWN`
    /// events to subscribers, close every connection, unlink the socket
    /// (only if this instance bound it). Idempotent.
    pub async fn shutdown(mut self) {
        if let Some(core) = self.core.take() {
            let _ = core.cmd_tx.send(CoreCmd::Shutdown);
            let _ = core.done_rx.await;
        }
        if self.bound {
            let _ = std::fs::remove_file(&self.path);
        }
    }

    fn prepare_directories(path: &Path) -> std::io::Result<()> {
        let Some(parent) = path.parent() else {
            return Ok(());
        };
        if parent.as_os_str().is_empty() {
            return Ok(());
        }
        std::fs::create_dir_all(parent)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
        }
        Ok(())
    }
}

fn new_never_channel() -> mpsc::UnboundedSender<StreamView> {
    let (tx, _rx) = mpsc::unbounded_channel();
    tx
}

fn socket_is_live(path: &Path) -> bool {
    std::os::unix::net::UnixStream::connect(path).is_ok()
}

struct CoreDeps {
    listener: UnixListener,
    gate: Arc<dyn Gate>,
    streams: Option<Arc<dyn StreamControl>>,
    publish_rx: mpsc::UnboundedReceiver<StreamView>,
    cmd_rx: mpsc::UnboundedReceiver<CoreCmd>,
    done_tx: oneshot::Sender<()>,
    socket_path: PathBuf,
}

async fn core_task(deps: CoreDeps) {
    let CoreDeps {
        listener,
        gate,
        streams,
        mut publish_rx,
        mut cmd_rx,
        done_tx,
        socket_path,
    } = deps;

    let mut next_id: u64 = 0;
    let mut protos: HashMap<u64, ConnectionProto> = HashMap::new();
    let mut out_txs: HashMap<u64, mpsc::UnboundedSender<Vec<OutputLine>>> = HashMap::new();
    let (client_tx, mut client_rx) = mpsc::unbounded_channel::<ClientMsg>();

    loop {
        tokio::select! {
            cmd = cmd_rx.recv() => {
                match cmd {
                    Some(CoreCmd::Shutdown) | None => break,
                }
            }
            accepted = listener.accept() => {
                match accepted {
                    Ok((stream, _)) => {
                        let id = next_id;
                        next_id += 1;
                        let (out_tx, out_rx) = mpsc::unbounded_channel::<Vec<OutputLine>>();
                        protos.insert(id, ConnectionProto::default());
                        out_txs.insert(id, out_tx);
                        tokio::spawn(connection_task(
                            id, stream, client_tx.clone(), out_rx,
                        ));
                    }
                    Err(e) => {
                        tracing::warn!("Control socket accept failed: {e}");
                    }
                }
            }
            msg = client_rx.recv() => {
                match msg {
                    Some(ClientMsg::Line { id, line }) => {
                        let Some(proto) = protos.get_mut(&id) else { continue };
                        let outputs = proto.handle_line(&line, gate.as_ref(), streams.as_deref());
                        if let Some(out_tx) = out_txs.get(&id) {
                            let _ = out_tx.send(outputs);
                        }
                    }
                    Some(ClientMsg::Closed { id }) => {
                        protos.remove(&id);
                        out_txs.remove(&id);
                    }
                    None => {}
                }
            }
            view = publish_rx.recv() => {
                if let Some(view) = view {
                    let mut closed = Vec::new();
                    for (id, proto) in protos.iter_mut() {
                        let outputs = proto.publish(&view);
                        let is_close = outputs.iter().any(|o| o.close);
                        if let Some(out_tx) = out_txs.get(id) {
                            let _ = out_tx.send(outputs);
                        }
                        if is_close {
                            closed.push(*id);
                        }
                    }
                    for id in closed {
                        protos.remove(&id);
                        out_txs.remove(&id);
                    }
                }
            }
        }
    }

    // Best-effort SHUTDOWN events (proper per-subscription sequence), then
    // close. The connection tasks end when their output senders drop.
    for (id, proto) in protos.iter_mut() {
        if let Some(output) = proto.queue_shutdown() {
            if let Some(out_tx) = out_txs.get(id) {
                let _ = out_tx.send(vec![output]);
            }
        }
    }
    drop(out_txs);
    drop(listener);
    let _ = socket_path; // unlinking is the shutdown() caller's job (bound check)
    let _ = done_tx.send(());
}

async fn connection_task(
    id: u64,
    stream: UnixStream,
    client_tx: mpsc::UnboundedSender<ClientMsg>,
    mut out_rx: mpsc::UnboundedReceiver<Vec<OutputLine>>,
) {
    let (read_half, mut write_half) = stream.into_split();
    let mut reader = BufReader::new(read_half);
    let mut inbuf = String::new();

    loop {
        tokio::select! {
            line = reader.read_line(&mut inbuf) => {
                match line {
                    Ok(0) => {
                        // EOF: process any final unterminated line, then close.
                        if !inbuf.trim().is_empty() {
                            let _ = client_tx.send(ClientMsg::Line { id, line: std::mem::take(&mut inbuf) });
                        }
                        break;
                    }
                    Ok(_) => {
                        if inbuf.len() > MAX_LINE * 2 {
                            let _ = write_half.write_all(b"ERR LINE_TOO_LONG\n").await;
                            break;
                        }
                        let line = std::mem::take(&mut inbuf);
                        if client_tx.send(ClientMsg::Line { id, line }).is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
            outputs = out_rx.recv() => {
                let Some(outputs) = outputs else { break };
                let mut close = false;
                for output in outputs {
                    if write_half
                        .write_all(format!("{}\n", output.line).as_bytes())
                        .await
                        .is_err()
                    {
                        close = true;
                        break;
                    }
                    if output.close {
                        close = true;
                        break;
                    }
                }
                if close {
                    break;
                }
            }
        }
    }
    let _ = write_half.shutdown().await;
    let _ = client_tx.send(ClientMsg::Closed { id });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{GateState, RestartResult, StreamViewState};
    use std::sync::atomic::{AtomicU8, Ordering};
    use std::sync::Mutex;

    #[derive(Default)]
    struct MockGate {
        held: AtomicU8,
        generation: std::sync::atomic::AtomicU64,
    }

    impl Gate for MockGate {
        fn view(&self) -> GateState {
            GateState {
                held: self.held.load(Ordering::SeqCst) != 0,
                generation: self.generation.load(Ordering::SeqCst),
            }
        }
        fn hold(&self) -> u64 {
            if self.held.swap(1, Ordering::SeqCst) == 0 {
                self.generation.fetch_add(3, Ordering::SeqCst);
            }
            self.generation.load(Ordering::SeqCst)
        }
        fn release(&self) -> u64 {
            if self.held.swap(0, Ordering::SeqCst) != 0 {
                self.generation.fetch_add(1, Ordering::SeqCst);
            }
            self.generation.load(Ordering::SeqCst)
        }
    }

    #[derive(Default)]
    struct MockStreams {
        view: Mutex<StreamView>,
        publisher: Mutex<Option<ControlPublisher>>,
    }

    impl MockStreams {
        fn set_and_publish(&self, view: StreamView) {
            *self.view.lock().unwrap() = view;
            if let Some(publisher) = self.publisher.lock().unwrap().as_ref() {
                publisher.publish(view);
            }
        }
    }

    impl StreamControl for MockStreams {
        fn view_stream(&self) -> StreamView {
            *self.view.lock().unwrap()
        }
        fn restart_stream(&self) -> RestartResult {
            let mut v = self.view.lock().unwrap();
            v.generation += 1;
            v.state = StreamViewState::Streaming;
            RestartResult::Accepted
        }
        fn set_volume(&self, _volume: i8) {}
        fn set_microphone(&self, _volume: u8) {}
    }

    async fn spawn_server(
        dir: &tempfile::TempDir,
        streams: Option<Arc<MockStreams>>,
    ) -> (ControlServer, String) {
        let path = dir.path().join("control.sock");
        let gate = Arc::new(MockGate::default());
        let streams_dyn: Option<Arc<dyn StreamControl>> =
            streams.map(|s| s as Arc<dyn StreamControl>);
        let server = ControlServer::start(path.to_str().unwrap(), gate, streams_dyn).unwrap();
        assert!(server.bound());
        (server, path.to_str().unwrap().to_string())
    }

    #[tokio::test]
    async fn request_response_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let (server, path) = spawn_server(&dir, None).await;
        let controller = crate::client::AshaForwardingController::new(&path);
        controller.ping().await.unwrap();
        let gate = controller.hold_forwarding(true).await.unwrap();
        assert!(gate.held);
        let state = controller.query_state().await.unwrap();
        assert!(state.held);
        assert_eq!(state.generation, 3);
        let gate = controller.hold_forwarding(false).await.unwrap();
        assert!(!gate.held);
        assert_eq!(gate.generation, 4);
        server.shutdown().await;
    }

    #[tokio::test]
    async fn stream_queries_without_stream_control() {
        let dir = tempfile::tempdir().unwrap();
        let (server, path) = spawn_server(&dir, None).await;
        let controller = crate::client::AshaForwardingController::new(&path);
        let err = controller.query_stream().await.unwrap_err();
        assert!(matches!(err, crate::types::ControlError::Unsupported(_)));
        server.shutdown().await;
    }

    #[tokio::test]
    async fn stream_and_restart_with_stream_control() {
        let dir = tempfile::tempdir().unwrap();
        let streams = Arc::new(MockStreams::default());
        let (server, path) = spawn_server(&dir, Some(streams.clone())).await;
        // Wire publications: the server's publisher feeds the mock's notify.
        let publisher = server.publisher();
        *streams.publisher.lock().unwrap() = Some(publisher);

        let controller = crate::client::AshaForwardingController::new(&path);
        let view = controller.query_stream().await.unwrap();
        assert_eq!(view.state, StreamViewState::None);
        let outcome = controller.restart_stream().await.unwrap();
        assert!(outcome.accepted());
        let view = controller.query_stream().await.unwrap();
        assert!(view.ready());
        server.shutdown().await;
    }

    #[tokio::test]
    async fn subscription_receives_snapshot_and_events() {
        let dir = tempfile::tempdir().unwrap();
        let streams = Arc::new(MockStreams::default());
        let (server, path) = spawn_server(&dir, Some(streams.clone())).await;
        let publisher = server.publisher();
        *streams.publisher.lock().unwrap() = Some(publisher);

        let subscriber = crate::client::StreamEventSubscriber::new(&path);
        let snapshot = subscriber.subscribe().await.unwrap();
        assert_eq!(snapshot.seq, 1);
        assert_eq!(snapshot.state, Some(StreamViewState::None));

        streams.set_and_publish(StreamView {
            state: StreamViewState::Starting,
            generation: 1,
            devices: 1,
        });
        let event = subscriber.next_event().await.unwrap();
        assert_eq!(event.seq, 2);
        assert_eq!(event.state, Some(StreamViewState::Starting));

        // Identical view: never re-emitted (next_event would block forever,
        // so publish a CHANGED view afterwards to prove ordering).
        streams.set_and_publish(StreamView {
            state: StreamViewState::Starting,
            generation: 1,
            devices: 1,
        });
        streams.set_and_publish(StreamView {
            state: StreamViewState::Streaming,
            generation: 2,
            devices: 1,
        });
        let event = subscriber.next_event().await.unwrap();
        assert_eq!(event.seq, 3);
        assert!(event.ready());

        subscriber.unsubscribe().await.unwrap();
        subscriber.close().await;
        server.shutdown().await;
    }

    #[tokio::test]
    async fn shutdown_delivers_terminal_event() {
        let dir = tempfile::tempdir().unwrap();
        let streams = Arc::new(MockStreams::default());
        let (server, path) = spawn_server(&dir, Some(streams.clone())).await;
        let subscriber = crate::client::StreamEventSubscriber::new(&path);
        let snapshot = subscriber.subscribe().await.unwrap();
        assert_eq!(snapshot.seq, 1);

        server.shutdown().await;
        let event = subscriber
            .next_event()
            .await
            .expect("terminal SHUTDOWN event before close");
        assert!(event.shutdown());
        // After SHUTDOWN the connection closes: the next read is EOF.
        let err = subscriber.next_event().await.unwrap_err();
        assert!(matches!(err, crate::types::ControlError::Failed(_)));
    }

    #[tokio::test]
    async fn overlong_line_is_rejected_and_closed() {
        let dir = tempfile::tempdir().unwrap();
        let (server, path) = spawn_server(&dir, None).await;
        // A controller writes one line; use a raw stream to send an
        // overlong one (input cap is 2 * MAX_LINE bytes).
        let mut stream = tokio::net::UnixStream::connect(&path).await.unwrap();
        use tokio::io::AsyncWriteExt;
        let long = format!("{}\n", "X".repeat(300));
        stream.write_all(long.as_bytes()).await.unwrap();
        let mut buf = String::new();
        use tokio::io::AsyncBufReadExt;
        let mut reader = BufReader::new(stream);
        reader.read_line(&mut buf).await.unwrap();
        assert_eq!(buf.trim(), "ERR LINE_TOO_LONG");
        server.shutdown().await;
    }

    #[tokio::test]
    async fn stale_and_disabled_paths() {
        // "none" disables the interface without touching the filesystem.
        let gate = Arc::new(MockGate::default());
        let server = ControlServer::start("none", gate, None).unwrap();
        assert!(!server.bound());
        server.shutdown().await;

        // A live socket owned by someone else disables this instance.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("control.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let gate = Arc::new(MockGate::default());
        let server = ControlServer::start(path.to_str().unwrap(), gate, None).unwrap();
        assert!(!server.bound());
        drop(listener);
        drop(server);

        // The dropped listener left a stale socket file: it is unlinked and
        // rebound.
        let gate = Arc::new(MockGate::default());
        let server = ControlServer::start(path.to_str().unwrap(), gate, None).unwrap();
        assert!(server.bound());
        server.shutdown().await;
        assert!(!path.exists(), "bound socket is unlinked on shutdown");
    }

    #[tokio::test]
    async fn multiple_concurrent_clients() {
        let dir = tempfile::tempdir().unwrap();
        let (server, path) = spawn_server(&dir, None).await;
        let mut handles = Vec::new();
        for i in 0..8 {
            let path = path.clone();
            handles.push(tokio::spawn(async move {
                let controller = crate::client::AshaForwardingController::new(&path);
                for _ in 0..20 {
                    let held = i % 2 == 0;
                    let g = controller.hold_forwarding(held).await.unwrap();
                    assert_eq!(g.held, held);
                }
                controller.ping().await.unwrap();
            }));
        }
        for h in handles {
            h.await.unwrap();
        }
        server.shutdown().await;
    }
}
