use serde::Serialize;
use serde_json::{Value, json};
use std::{
    io::{self, Write},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering::Relaxed},
    },
    time::{Duration, Instant},
};
use tokio::sync::{mpsc, oneshot};

enum Event {
    Outcome(Record),
    Shutdown(usize, oneshot::Sender<()>),
}

#[derive(Serialize)]
struct Record {
    microseconds: u128,
    outcome: &'static str,
    received: u64,
    revision: String,
    route: Option<Arc<str>>,
    sent: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    upgrade_sent: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    connection: Option<&'static str>,
    status: u16,
}

#[derive(Default)]
struct LogStats {
    peak: AtomicU64,
    written: AtomicU64,
    dropped: AtomicU64,
    errors: AtomicU64,
}

fn write_logs(mut events: mpsc::Receiver<Event>, stats: Arc<LogStats>) {
    // Drain ready records without delaying a lone event to fill a batch.
    const BATCH: usize = 32;
    let mut batch = Vec::with_capacity(BATCH);
    let mut lines = Vec::new();
    let mut retry_at = Instant::now();
    while events.blocking_recv_many(&mut batch, BATCH) != 0 {
        lines.clear();
        let mut shutdown = None;
        let mut records = 0;
        let writable = Instant::now() >= retry_at;
        for event in batch.drain(..) {
            match event {
                Event::Outcome(record) => {
                    records += 1;
                    if writable {
                        serde_json::to_writer(&mut lines, &record).expect("scalar log fields");
                        lines.push(b'\n');
                    }
                }
                Event::Shutdown(forced, ack) => {
                    let summary = json!({"event":"shutdown","forced_tasks":forced});
                    writeln!(lines, "{summary}").expect("writing to a vector");
                    shutdown = Some(ack);
                }
            }
        }
        if writable {
            match io::stderr().write_all(&lines) {
                Ok(()) => {
                    stats.written.fetch_add(records, Relaxed);
                }
                Err(_) => {
                    // Count this failed batch as well as records skipped during backoff.
                    stats.errors.fetch_add(1, Relaxed);
                    stats.dropped.fetch_add(records, Relaxed);
                    retry_at = Instant::now() + Duration::from_secs(1);
                }
            }
        } else {
            stats.dropped.fetch_add(records, Relaxed);
        }
        if let Some(ack) = shutdown {
            let _ = ack.send(());
            break;
        }
    }
}

pub struct Metrics {
    sink: mpsc::Sender<Event>,
    active: AtomicU64,
    completed: AtomicU64,
    aborted: AtomicU64,
    truncated: AtomicU64,
    logs: Arc<LogStats>,
    pub saturated: AtomicU64,
    pub attempts: AtomicU64,
    pub dials: AtomicU64,
}

impl Metrics {
    pub fn start() -> Arc<Self> {
        let (sink, events) = mpsc::channel(2048);
        let logs = Arc::<LogStats>::default();
        let writer = logs.clone();
        std::thread::spawn(move || write_logs(events, writer));
        Arc::new(Self {
            sink,
            active: 0.into(),
            completed: 0.into(),
            aborted: 0.into(),
            truncated: 0.into(),
            logs,
            saturated: 0.into(),
            attempts: 0.into(),
            dials: 0.into(),
        })
    }
    pub async fn flush(&self, forced: usize) {
        // A blocked stderr must not keep the service alive.
        let _ = tokio::time::timeout(Duration::from_millis(150), async {
            let (tx, rx) = oneshot::channel();
            if self.sink.send(Event::Shutdown(forced, tx)).await.is_ok() {
                let _ = rx.await;
            }
        })
        .await;
    }
    pub fn status(&self) -> Value {
        json!({
            "active":self.active.load(Relaxed),
            "log_queue":self.sink.max_capacity() - self.sink.capacity(),
            "log_capacity":self.sink.max_capacity(),
            "log_peak":self.logs.peak.load(Relaxed),
            "completed":self.completed.load(Relaxed),
            "aborted":self.aborted.load(Relaxed),
            "truncated":self.truncated.load(Relaxed),
            "log_drops":self.logs.dropped.load(Relaxed),
            "log_written":self.logs.written.load(Relaxed),
            "log_write_errors":self.logs.errors.load(Relaxed),
            "saturated":self.saturated.load(Relaxed),
            "attempts":self.attempts.load(Relaxed),
            "dials":self.dials.load(Relaxed)
        })
    }
    pub fn begin(self: &Arc<Self>, revision: String) -> Outcome {
        self.active.fetch_add(1, Relaxed);
        Outcome {
            metrics: self.clone(),
            revision,
            start: Instant::now(),
            route: None,
            bytes: 0,
            uploaded: Arc::default(),
            upgrade_sent: None,
            status: 0,
            reason: "cancelled",
            client_stop: None,
        }
    }
}

pub struct Outcome {
    metrics: Arc<Metrics>,
    start: Instant,
    revision: String,
    pub route: Option<Arc<str>>,
    pub uploaded: Arc<AtomicU64>,
    pub upgrade_sent: Option<Arc<AtomicU64>>,
    pub bytes: u64,
    pub status: u16,
    pub reason: &'static str,
    pub client_stop: Option<tokio_util::sync::CancellationToken>,
}
impl Drop for Outcome {
    fn drop(&mut self) {
        self.metrics.active.fetch_sub(1, Relaxed);
        self.metrics.completed.fetch_add(1, Relaxed);
        if self.reason != "complete" {
            self.metrics.aborted.fetch_add(1, Relaxed);
        }
        if self.reason == "truncated" {
            self.metrics.truncated.fetch_add(1, Relaxed);
        }
        if self.status == 0
            && self
                .client_stop
                .as_ref()
                .is_some_and(|stop| stop.is_cancelled())
        {
            self.status = 499;
        }
        let event = Record {
            revision: std::mem::take(&mut self.revision),
            route: self.route.take(),
            status: self.status,
            microseconds: self.start.elapsed().as_micros(),
            received: self.uploaded.load(Relaxed),
            sent: self.bytes,
            upgrade_sent: self.upgrade_sent.as_ref().map(|total| total.load(Relaxed)),
            connection: self.upgrade_sent.as_ref().map(|_| "upgrade"),
            outcome: self.reason,
        };
        let sink = &self.metrics.sink;
        if sink.try_send(Event::Outcome(event)).is_err() {
            self.metrics.logs.dropped.fetch_add(1, Relaxed);
        }
        let depth = (sink.max_capacity() - sink.capacity()) as u64;
        let peak = &self.metrics.logs.peak;
        if depth > peak.load(Relaxed) {
            peak.fetch_max(depth, Relaxed);
        }
    }
}
