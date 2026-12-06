// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Shared test doubles: the port of the C++ `MockSide` (a handle the
//! test drives while the device owns the boxed transport) and a
//! socket-backed counting side (`CountingSide`).

#![allow(dead_code)]

use std::sync::{Arc, Mutex};

use asha_sink::audio::{AudioPacket, WriteStatus};
use asha_sink::side::{AshaProps, CocFacts, SideState, SideTransport};

/// Which transport call (`MockSide::Call`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Call {
    Start,
    Stop,
    Other,
    Param,
}

impl Call {
    fn idx(self) -> usize {
        match self {
            Self::Start => 0,
            Self::Stop => 1,
            Self::Other => 2,
            Self::Param => 3,
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct CallInfo {
    pub called: bool,
    pub arg: u8,
}

pub struct MockSideInner {
    pub state: SideState,
    /// What `stop()` returns (a failed ACP Stop write).
    pub stop_result: bool,
    pub calls: [CallInfo; 4],
    pub volume_calls: Vec<i8>,
    /// Every Start volume received, in order (the source of the ACP
    /// Start volume byte; a regression evidence).
    pub start_volumes: Vec<i8>,
    pub writable: bool,
    pub write_status: WriteStatus,
    pub frames: usize,
    pub last_seq: u8,
    pub last_payload: [u8; 160],
    /// Every payload written, in order (end-to-end G.722 verification).
    pub payloads: Vec<[u8; 160]>,
    pub seqs: Vec<u8>,
    /// R12 simulation: the mock's CoC-socket generation counter, in
    /// the GLOBAL-domain the real `BluezSide`'s lives in (starts at
    /// 1, not 0 — so the regression that compared it against the
    /// device's per-stream session counter is reproducible here).
    pub coc_generation: u64,
    /// When true, the mock reports CoC facts (connected, MTU 512) at
    /// `coc_generation`; false keeps the trait default (no facts —
    /// the pre-R12 behavior most of the suite relies on).
    pub report_coc_facts: bool,
    /// When Some, `coc_facts` reports THIS generation instead of the
    /// live `coc_generation` — the genuinely-stale-facts case (facts
    /// cached from a superseded socket).
    pub stale_fact_generation: Option<u64>,
}

/// The mock side: clone the handle for the test, box a clone for the
/// device. State transitions mirror the C++ `MockSide` lambdas.
#[derive(Clone)]
pub struct MockSideHandle {
    pub props: AshaProps,
    inner: Arc<Mutex<MockSideInner>>,
}

impl MockSideHandle {
    /// `SetProps(left, hisync)`: capabilities 2 (left, binaural) or 3
    /// (right, binaural), render delay 160, codecs G.722.
    pub fn new(left: bool, hisync: u64) -> Self {
        Self {
            props: AshaProps {
                version: 1,
                capabilities: if left { 2 } else { 3 },
                hi_sync_id: hisync,
                feature_map: 1,
                render_delay: 160,
                reserved: 0,
                codecs: 2,
            },
            inner: Arc::new(Mutex::new(MockSideInner {
                state: SideState::Stopped,
                stop_result: true,
                calls: [CallInfo::default(); 4],
                volume_calls: Vec::new(),
                start_volumes: Vec::new(),
                writable: true,
                write_status: WriteStatus::WriteOk,
                frames: 0,
                last_seq: 0,
                last_payload: [0; 160],
                payloads: Vec::new(),
                seqs: Vec::new(),
                coc_generation: 1,
                report_coc_facts: false,
                stale_fact_generation: None,
            })),
        }
    }

    pub fn boxed(self) -> Box<dyn SideTransport> {
        Box::new(self)
    }

    /// R12 simulation: start reporting CoC facts at the CURRENT
    /// generation (the way a real BluezSide does once its socket is
    /// established).
    pub fn enable_coc_facts(&self) {
        let mut inner = self.inner.lock().unwrap();
        inner.report_coc_facts = true;
    }

    /// R12 simulation: simulate a CoC reconnect — the socket is
    /// rebuilt, so the generation moves on (the old facts are
    /// superseded from now on).
    pub fn simulate_coc_reconnect(&self) {
        let mut inner = self.inner.lock().unwrap();
        inner.coc_generation += 1;
        inner.report_coc_facts = true;
    }

    /// R12 simulation: make the transport report the facts of a
    /// PREVIOUS socket (`stale_generation`) instead of its current
    /// one — the genuinely-stale case (the facts were cached from
    /// the dead socket while the transport moved on). The device's
    /// gate must refuse until facts naming the live socket return.
    pub fn simulate_stale_coc_facts(&self, stale_generation: u64) {
        let mut inner = self.inner.lock().unwrap();
        inner.stale_fact_generation = Some(stale_generation);
        inner.report_coc_facts = true;
    }

    /// R12 simulation: stop overriding the facts' generation (back to
    /// reporting the live socket's own).
    pub fn clear_stale_coc_facts(&self) {
        self.inner.lock().unwrap().stale_fact_generation = None;
    }

    /// The mock's current CoC-socket generation (the test's domain
    /// arithmetic oracle).
    pub fn coc_generation_domain(&self) -> u64 {
        self.inner.lock().unwrap().coc_generation
    }

    /// How many audio frames the side received.
    pub fn frames_written(&self) -> usize {
        self.inner.lock().unwrap().frames
    }

    pub fn called(&self, c: Call) -> bool {
        self.inner.lock().unwrap().calls[c.idx()].called
    }

    pub fn arg(&self, c: Call) -> u8 {
        self.inner.lock().unwrap().calls[c.idx()].arg
    }

    pub fn clear_calls(&self) {
        let mut inner = self.inner.lock().unwrap();
        for ci in &mut inner.calls {
            ci.called = false;
        }
    }

    /// `MockSide::Reset` (a side is only handed to the device once it
    /// reached STOPPED).
    pub fn reset(&self) {
        let mut inner = self.inner.lock().unwrap();
        for ci in &mut inner.calls {
            *ci = CallInfo::default();
        }
        inner.state = SideState::Stopped;
    }

    pub fn state(&self) -> SideState {
        self.inner.lock().unwrap().state
    }

    pub fn frames(&self) -> usize {
        self.inner.lock().unwrap().frames
    }

    pub fn last_seq(&self) -> u8 {
        self.inner.lock().unwrap().last_seq
    }

    pub fn last_payload(&self) -> [u8; 160] {
        self.inner.lock().unwrap().last_payload
    }

    pub fn payloads(&self) -> Vec<[u8; 160]> {
        self.inner.lock().unwrap().payloads.clone()
    }

    pub fn seqs(&self) -> Vec<u8> {
        self.inner.lock().unwrap().seqs.clone()
    }

    pub fn volume_calls(&self) -> Vec<i8> {
        self.inner.lock().unwrap().volume_calls.clone()
    }

    pub fn start_volumes(&self) -> Vec<i8> {
        self.inner.lock().unwrap().start_volumes.clone()
    }

    pub fn set_writable(&self, w: bool) {
        self.inner.lock().unwrap().writable = w;
    }

    /// Make the transport's `stop()` return this from now on (simulates
    /// a failed ACP Stop write; `true` by default).
    pub fn set_transport_stop_result(&self, ok: bool) {
        self.inner.lock().unwrap().stop_result = ok;
    }

    pub fn set_write_status(&self, s: WriteStatus) {
        self.inner.lock().unwrap().write_status = s;
    }
}

impl SideTransport for MockSideHandle {
    fn start(&mut self, other_connected: bool, volume: i8) -> bool {
        let mut inner = self.inner.lock().unwrap();
        inner.start_volumes.push(volume);
        inner.calls[Call::Start.idx()] = CallInfo {
            called: true,
            arg: u8::from(other_connected),
        };
        inner.state = SideState::WaitingForStream;
        true
    }

    fn stop(&mut self) -> bool {
        let mut inner = self.inner.lock().unwrap();
        inner.calls[Call::Stop.idx()].called = true;
        inner.state = SideState::WaitingForStop;
        inner.stop_result
    }

    fn update_other_connected(&mut self, connected: bool) -> bool {
        let mut inner = self.inner.lock().unwrap();
        inner.calls[Call::Other.idx()] = CallInfo {
            called: true,
            arg: u8::from(connected),
        };
        true
    }

    fn update_connection_parameters(&mut self, interval: u8) -> bool {
        let mut inner = self.inner.lock().unwrap();
        inner.calls[Call::Param.idx()] = CallInfo {
            called: true,
            arg: interval,
        };
        true
    }

    fn set_stream_volume(&mut self, volume: i8) {
        self.inner.lock().unwrap().volume_calls.push(volume);
    }

    fn write_audio_frame(&mut self, packet: &AudioPacket) -> WriteStatus {
        let mut inner = self.inner.lock().unwrap();
        inner.frames += 1;
        inner.last_seq = packet.seq;
        inner.last_payload = packet.data;
        inner.payloads.push(packet.data);
        inner.seqs.push(packet.seq);
        inner.write_status
    }

    fn poll_writable(&self) -> bool {
        self.inner.lock().unwrap().writable
    }

    fn state(&self) -> SideState {
        self.inner.lock().unwrap().state
    }

    fn set_state(&mut self, s: SideState) {
        self.inner.lock().unwrap().state = s;
    }

    fn props(&self) -> &AshaProps {
        &self.props
    }

    fn coc_facts(&self, frame_bytes: usize) -> Option<CocFacts> {
        let inner = self.inner.lock().unwrap();
        inner.report_coc_facts.then(|| CocFacts {
            connected: true,
            snd_mtu: Some(512),
            frame_bytes,
            // The stale-facts override models a cached snapshot from
            // a superseded socket; otherwise the live socket's own
            // generation travels with the facts (the atomic snapshot
            // contract).
            generation: inner.stale_fact_generation.unwrap_or(inner.coc_generation),
        })
    }

    /// R12 simulation: the real `reconnect_coc` path — the socket is
    /// REPLACED through the device's `stream_reconnect_coc()` (the
    /// same entry point the zombie recovery drives), so the
    /// generation bump and the device-side record re-stamp happen
    /// under the same device lock exactly like production. The stale
    /// override survives the rebuild (a cached snapshot of the dead
    // socket keeps being reported) until `clear_stale_coc_facts`.
    fn reconnect_coc(&mut self) -> bool {
        let mut inner = self.inner.lock().unwrap();
        inner.coc_generation += 1;
        inner.report_coc_facts = true;
        true
    }
}

/// A side backed by a real socketpair fd, so the write-readiness
/// (`poll(POLLOUT)`) path runs the real syscall (`CountingSide`).
pub struct SocketSide {
    handle: MockSideHandle,
    fd: i32,
}

impl SocketSide {
    pub fn new(left: bool, hisync: u64) -> Self {
        let mut fds = [0i32; 2];
        // SAFETY: valid out-array of two ints.
        assert_eq!(
            unsafe {
                libc::socketpair(
                    libc::AF_UNIX,
                    libc::SOCK_STREAM | libc::SOCK_NONBLOCK,
                    0,
                    fds.as_mut_ptr(),
                )
            },
            0
        );
        // Keep the write end (fds[1]); the peer (fds[0]) stays open so
        // writes remain possible until it fills.
        Self {
            handle: MockSideHandle::new(left, hisync),
            fd: fds[1],
        }
    }

    pub fn handle(&self) -> &MockSideHandle {
        &self.handle
    }

    /// Fill the socket buffer until `poll(POLLOUT)` says not-writable.
    pub fn fill_until_not_writable(&self) {
        let bytes = [0u8; 4096];
        loop {
            // SAFETY: bytes is a valid buffer.
            let n = unsafe {
                libc::send(
                    self.fd,
                    bytes.as_ptr() as *const libc::c_void,
                    bytes.len(),
                    libc::MSG_NOSIGNAL,
                )
            };
            if n < 0 {
                break; // EAGAIN: the buffer is full.
            }
        }
    }
}

impl SideTransport for SocketSide {
    fn start(&mut self, other_connected: bool, volume: i8) -> bool {
        self.handle.start(other_connected, volume)
    }
    fn stop(&mut self) -> bool {
        self.handle.stop()
    }
    fn update_other_connected(&mut self, connected: bool) -> bool {
        self.handle.update_other_connected(connected)
    }
    fn update_connection_parameters(&mut self, interval: u8) -> bool {
        self.handle.update_connection_parameters(interval)
    }
    fn set_stream_volume(&mut self, volume: i8) {
        self.handle.set_stream_volume(volume)
    }
    fn write_audio_frame(&mut self, packet: &AudioPacket) -> WriteStatus {
        self.handle.write_audio_frame(packet)
    }
    fn poll_writable(&self) -> bool {
        let mut pfd = libc::pollfd {
            fd: self.fd,
            events: libc::POLLOUT,
            revents: 0,
        };
        // SAFETY: single valid pollfd.
        unsafe { libc::poll(&mut pfd, 1, 0) == 1 && pfd.revents & libc::POLLOUT != 0 }
    }
    fn state(&self) -> SideState {
        self.handle.state()
    }
    fn set_state(&mut self, s: SideState) {
        self.handle.set_state(s)
    }
    fn props(&self) -> &AshaProps {
        self.handle.props()
    }
}

impl Drop for SocketSide {
    fn drop(&mut self) {
        // SAFETY: we own the fd and close it once.
        unsafe { libc::close(self.fd) };
    }
}
