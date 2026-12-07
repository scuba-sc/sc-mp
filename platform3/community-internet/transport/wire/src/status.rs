// SPDX-License-Identifier: GPL-3.0-only

use super::{CounterScope, Counters};
use serde::Serialize;
use serde_json::Value;
use std::io::{self, Cursor, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const LIFECYCLE_CAPACITY: usize = 128;
const COUNTER_CAPACITY: usize = 64; // Each queued snapshot contains two stage records.
const LINE_LIMIT: usize = 4096 + 1; // JSON plus newline.
const AUDIT_UNHEALTHY: &[u8] = b"{\"event\":\"state\",\"state\":\"audit_unhealthy\",\"v\":1}\n";

struct Line {
    bytes: [u8; LINE_LIMIT],
    len: usize,
}

impl Line {
    fn encode(event: &impl Serialize) -> Option<Self> {
        let mut bytes = [0; LINE_LIMIT];
        let mut out = Cursor::new(&mut bytes[..]);
        serde_json::to_writer(&mut out, event).ok()?;
        out.write_all(b"\n").ok()?;
        let len = out.position() as usize;
        Some(Self { bytes, len })
    }

    fn write(&self, out: &mut impl Write) -> io::Result<()> {
        out.write_all(&self.bytes[..self.len])
    }
}

fn write_record(out: &mut impl Write, record: &impl Serialize) -> bool {
    Line::encode(record).is_some_and(|line| line.write(out).is_ok())
}

#[derive(Serialize)]
struct Snapshot {
    v: u8,
    event: &'static str,
    peer: u64,
    generation: u64,
    terminal: bool,
    stage: &'static str,
    direction: &'static str,
    #[serde(flatten)]
    counters: Counters,
}

struct CounterPair {
    peer: u64,
    generation: u64,
    terminal: bool,
    stages: [Counters; 2],
}

#[derive(Default)]
struct Shared {
    audit_unhealthy: AtomicBool,
    dropped_lifecycle: AtomicU64,
    dropped_counters: AtomicU64,
    requested: AtomicU64,
    completed: Mutex<u64>,
    drained: Condvar,
}

#[derive(Serialize)]
struct Loss {
    v: u8,
    event: &'static str,
    dropped_lifecycle: u64,
    dropped_counters: u64,
}

struct Status {
    lifecycle: SyncSender<Line>,
    counters: SyncSender<CounterPair>,
    wake: SyncSender<()>,
    shared: Arc<Shared>,
}

impl Status {
    fn start<W: Write>(output: impl FnOnce() -> W + Send + 'static) -> io::Result<(Self, JoinHandle<()>)> {
        let (lifecycle, lifecycle_rx) = sync_channel(LIFECYCLE_CAPACITY);
        let (counters, counters_rx) = sync_channel(COUNTER_CAPACITY);
        // Wakeups coalesce independently of the contents of either queue.
        let (wake, wake_rx) = sync_channel(1);
        let shared = Arc::new(Shared::default());
        let worker_shared = Arc::clone(&shared);
        let worker = thread::Builder::new().name("route-b-status".into()).spawn(move || {
            run(output(), lifecycle_rx, counters_rx, wake_rx, &worker_shared);
        })?;
        Ok((Self { lifecycle, counters, wake, shared }, worker))
    }

    fn emit(&self, mut event: Value) {
        let Some(fields) = event.as_object_mut() else { return };
        fields.insert("v".into(), 1.into());
        if !Line::encode(&event).is_some_and(|line| self.lifecycle.try_send(line).is_ok()) {
            self.shared.dropped_lifecycle.fetch_add(1, Ordering::Relaxed);
        }
        let _ = self.wake.try_send(());
    }

    fn emit_audit_unhealthy(&self) {
        self.shared.audit_unhealthy.store(true, Ordering::Release);
        let _ = self.wake.try_send(());
    }

    fn counters(&self, scope: &CounterScope<'_>, terminal: bool) {
        let sent = {
            // Snapshot and enqueue under the same lock so concurrent reports stay ordered.
            // Nothing holding this lock writes or waits for the status writer.
            let stages = scope.metrics.stages.lock().unwrap();
            self.counters.try_send(CounterPair {
                peer: scope.peer, generation: scope.generation, terminal, stages: *stages,
            }).is_ok()
        };
        if !sent {
            self.shared.dropped_counters.fetch_add(2, Ordering::Relaxed);
        }
        let _ = self.wake.try_send(());
    }

    fn flush(&self, timeout: Duration) -> bool {
        let start = Instant::now();
        let ticket = self.shared.requested.fetch_add(1, Ordering::Release) + 1;
        let _ = self.wake.try_send(());
        let completed = self.shared.completed.lock().unwrap();
        let (completed, _) = self.shared.drained.wait_timeout_while(
            completed, timeout.saturating_sub(start.elapsed()), |completed| *completed < ticket,
        ).unwrap();
        *completed >= ticket
    }
}

fn write_audit_unhealthy(out: &mut impl Write, shared: &Shared, written: &mut bool) {
    if !*written && shared.audit_unhealthy.load(Ordering::Acquire) {
        // Keep the signal pending after a failed write, without spinning on it.
        *written = out.write_all(AUDIT_UNHEALTHY).is_ok();
    }
}

fn run(
    mut out: impl Write,
    lifecycle: Receiver<Line>,
    counters: Receiver<CounterPair>,
    wake: Receiver<()>,
    shared: &Shared,
) {
    let mut completed = 0;
    let mut audit_unhealthy_written = false;
    let mut loss = Loss { v: 1, event: "status_loss", dropped_lifecycle: 0, dropped_counters: 0 };
    while wake.recv().is_ok() {
        loop {
            // Take the flush request before checking pending reports. A drain acknowledged
            // below has already considered every report submitted before that request.
            let requested = shared.requested.load(Ordering::Acquire);
            write_audit_unhealthy(&mut out, shared, &mut audit_unhealthy_written);
            let mut wrote = false;
            if let Ok(line) = lifecycle.try_recv() {
                wrote = true;
                if line.write(&mut out).is_err() {
                    loss.dropped_lifecycle = loss.dropped_lifecycle.saturating_add(1);
                }
            }
            if let Ok(CounterPair { peer, generation, terminal, stages }) = counters.try_recv() {
                wrote = true;
                for (stage, counters) in ["udp_to_quic", "quic_to_udp"].into_iter().zip(stages) {
                    write_audit_unhealthy(&mut out, shared, &mut audit_unhealthy_written);
                    if !write_record(&mut out, &Snapshot {
                        v: 1, event: "counters", peer, generation, terminal, stage, direction: stage, counters,
                    }) {
                        loss.dropped_counters = loss.dropped_counters.saturating_add(1);
                    }
                }
            }
            loss.dropped_lifecycle = loss.dropped_lifecycle.saturating_add(
                shared.dropped_lifecycle.swap(0, Ordering::Relaxed),
            );
            loss.dropped_counters = loss.dropped_counters.saturating_add(
                shared.dropped_counters.swap(0, Ordering::Relaxed),
            );
            if loss.dropped_lifecycle != 0 || loss.dropped_counters != 0 {
                write_audit_unhealthy(&mut out, shared, &mut audit_unhealthy_written);
                if write_record(&mut out, &loss) {
                    loss.dropped_lifecycle = 0;
                    loss.dropped_counters = 0;
                }
            }
            if !wrote {
                if requested > completed {
                    write_audit_unhealthy(&mut out, shared, &mut audit_unhealthy_written);
                    let _ = out.flush();
                    completed = requested;
                    *shared.completed.lock().unwrap() = completed;
                    shared.drained.notify_all();
                }
                break;
            }
        }
    }
}

static STATUS: OnceLock<Option<Status>> = OnceLock::new();

fn global() -> Option<&'static Status> {
    STATUS.get_or_init(|| Status::start(io::stderr).ok().map(|(status, _)| status)).as_ref()
}

/// Queue a small caller-authored lifecycle record, never an upstream payload or error.
pub fn emit(event: Value) {
    if let Some(status) = global() {
        status.emit(event);
    }
}

/// Mark the process's audit unhealthy once, off the ordinary status queues.
/// The writer gives the marker priority as soon as its in-flight write returns.
pub fn emit_audit_unhealthy() {
    if let Some(status) = global() {
        status.emit_audit_unhealthy();
    }
}

pub(super) fn emit_counters(scope: &CounterScope<'_>, terminal: bool) {
    if let Some(status) = global() {
        status.counters(scope, terminal);
    }
}

/// Best-effort drain of the audit marker, queued status and loss records. Call
/// after producers stop. A stalled stderr never extends the wait past `timeout`.
pub fn flush_status(timeout: Duration) {
    if let Some(Some(status)) = STATUS.get() {
        status.flush(timeout);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Metrics;
    use serde_json::json;

    const TEST_TIMEOUT: Duration = Duration::from_secs(3);

    struct GatedOutput {
        entered: SyncSender<()>,
        release: Receiver<()>,
        lines: Arc<Mutex<Vec<Value>>>,
    }

    impl Write for GatedOutput {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            let record: Value = serde_json::from_slice(bytes).unwrap();
            if record["event"] == "gate" {
                self.entered.send(()).unwrap();
                self.release.recv_timeout(TEST_TIMEOUT).map_err(io::Error::other)?;
            }
            self.lines.lock().unwrap().push(record);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn blocked_writer_keeps_lifecycle_capacity_and_reports_repeated_losses() {
        let (entered, writing) = sync_channel(1);
        let (release, permit) = sync_channel(1);
        let lines = Arc::new(Mutex::new(Vec::new()));
        let output = GatedOutput { entered, release: permit, lines: Arc::clone(&lines) };
        let (status, worker) = Status::start(move || output).unwrap();
        let metrics = Metrics::default();
        let scope = CounterScope { metrics: &metrics, peer: 8, generation: 1 };
        let mut seen = 0;

        for round in 0..2 {
            status.emit(json!({"event": "gate"}));
            writing.recv_timeout(TEST_TIMEOUT).unwrap();
            for _ in 0..COUNTER_CAPACITY + 7 {
                status.counters(&scope, false);
            }
            for seq in 0..LIFECYCLE_CAPACITY + 5 {
                status.emit(json!({"event": "ready", "round": round, "seq": seq, "v": 999}));
            }
            assert!(!status.flush(Duration::from_millis(1)));
            assert_eq!(lines.lock().unwrap().len(), seen);
            release.send(()).unwrap();
            assert!(status.flush(TEST_TIMEOUT));

            let all = lines.lock().unwrap();
            let batch = &all[seen..];
            let mut lifecycle = batch.iter().filter(|line| line["event"] == "ready");
            for seq in 0..LIFECYCLE_CAPACITY {
                assert_eq!(lifecycle.next(), Some(&json!({"event": "ready", "round": round, "seq": seq, "v": 1})));
            }
            assert!(lifecycle.next().is_none());
            let mut counters = batch.iter().filter(|line| line["event"] == "counters");
            for _ in 0..COUNTER_CAPACITY {
                assert_eq!(counters.next().unwrap()["stage"], "udp_to_quic");
                assert_eq!(counters.next().unwrap()["stage"], "quic_to_udp");
            }
            assert!(counters.next().is_none());
            let mut ledger = batch.iter().filter(|line| line["event"] == "status_loss");
            assert_eq!(ledger.next(), Some(&json!({
                "v": 1, "event": "status_loss", "dropped_lifecycle": 5, "dropped_counters": 14,
            })));
            assert!(ledger.next().is_none());
            seen = all.len();
        }
        drop(status);
        worker.join().unwrap();
    }

    #[test]
    fn audit_marker_preempts_saturated_status_after_blocked_write() {
        let (entered, writing) = sync_channel(1);
        let (release, permit) = sync_channel(1);
        let lines = Arc::new(Mutex::new(Vec::new()));
        let output = GatedOutput { entered, release: permit, lines: Arc::clone(&lines) };
        let (status, worker) = Status::start(move || output).unwrap();

        status.emit(json!({"event": "gate"}));
        writing.recv_timeout(TEST_TIMEOUT).unwrap();
        for seq in 0..LIFECYCLE_CAPACITY {
            status.emit(json!({"event": "ready", "seq": seq}));
        }
        status.counters(&CounterScope { metrics: &Metrics::default(), peer: 8, generation: 1 }, true);
        status.emit_audit_unhealthy();
        status.emit_audit_unhealthy();
        assert!(!status.flush(Duration::from_millis(10)));
        assert!(lines.lock().unwrap().is_empty(), "writer advanced without a permit");

        release.send(()).unwrap();
        assert!(status.flush(TEST_TIMEOUT));
        status.emit_audit_unhealthy();
        assert!(status.flush(TEST_TIMEOUT));
        drop(status);
        worker.join().unwrap();

        let lines = lines.lock().unwrap();
        assert_eq!(lines[0], json!({"event": "gate", "v": 1}));
        assert_eq!(lines[1], json!({"event": "state", "state": "audit_unhealthy", "v": 1}));
        let mut ready = lines.iter().filter(|line| line["event"] == "ready");
        for seq in 0..LIFECYCLE_CAPACITY {
            assert_eq!(ready.next(), Some(&json!({"event": "ready", "seq": seq, "v": 1})));
        }
        assert!(ready.next().is_none());
        assert_eq!(lines.len(), LIFECYCLE_CAPACITY + 4); // Gate, marker, and the two counters.
    }
}
