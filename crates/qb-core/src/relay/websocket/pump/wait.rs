//! Codex 0.179.0은 Ping/Pong을 내부에서 처리해 응답 대기 시간을 갱신하지 않는다.
//! 실제 응답이 시작된 뒤에만 로컬 대기 사실을 알린다. 응답이나 사용량을 만들지 않는다.
use super::{Duration, Instant, Observability};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

pub(super) const NOTICE: &str = r#"{"type":"quota_baton.waiting"}"#;
pub(super) const INTERVAL: Duration = Duration::from_secs(240);

// 서버의 WebSocket 수명 안에서만 알린다. Ping이 600초 읽기 기한을
// 갱신해도 실제 응답 이벤트가 없으면 CLI의 300초 기한은 그대로다.
pub(super) const HORIZON: Duration = Duration::from_secs(60 * 60);

pub(super) fn supported(ua: Option<&str>) -> bool {
    matches!(
        ua,
        Some("codex_exec/0.179.0" | "codex-tui/0.179.0" | "codex_cli_rs/0.179.0")
    )
}

pub(super) struct Wait {
    obs: Arc<Observability>,
    first: Instant,
    last: Instant,
    next: Option<Instant>,
    received: u64,
    flushed: u64,
    output_first: Option<Duration>,
    output_last: Option<Duration>,
    max_gap: Duration,
    max_flush: Duration,
    notices: u64,
}

impl Wait {
    pub(super) fn new(obs: &Arc<Observability>, now: Instant) -> Self {
        Self {
            obs: obs.clone(),
            first: now,
            last: now,
            next: None,
            received: 0,
            flushed: 0,
            output_first: None,
            output_last: None,
            max_gap: Duration::ZERO,
            max_flush: Duration::ZERO,
            notices: 0,
        }
    }

    pub(super) fn read(&mut self, now: Instant, kind: &str) {
        self.max_gap = self.max_gap.max(now - self.last);
        self.last = now;
        self.received += 1;
        self.next = None;
        if kind.ends_with(".delta")
            || matches!(
                kind,
                "response.output_item.added" | "response.output_item.done"
            )
        {
            self.output_first.get_or_insert(now - self.first);
            self.output_last = Some(now - self.first);
        }
    }

    pub(super) fn written(&mut self, now: Instant, interval: Duration) {
        if self.flushed < self.received {
            self.flushed += 1;
            self.max_flush = self.max_flush.max(now - self.last);
            self.schedule(now, interval);
        }
    }

    pub(super) fn deadline(&self) -> Option<Instant> {
        self.next.filter(|_| self.first.elapsed() < HORIZON)
    }

    pub(super) fn notified(&mut self, now: Instant, interval: Duration) {
        self.notices += 1;
        self.schedule(now, interval);
    }

    fn schedule(&mut self, now: Instant, interval: Duration) {
        let next = now + interval;
        self.next = (next < self.first + HORIZON).then_some(next);
    }
}

impl Drop for Wait {
    fn drop(&mut self) {
        static EXTENDED: AtomicBool = AtomicBool::new(false);
        static LONG: AtomicBool = AtomicBool::new(false);
        static SAMPLE: AtomicBool = AtomicBool::new(false);
        let elapsed = self.first.elapsed();
        let gap = self.max_gap.max(self.last.elapsed());
        let slot = if self.notices >= 3 {
            &EXTENDED
        } else if self.notices > 0 || gap >= INTERVAL {
            &LONG
        } else if elapsed >= Duration::from_secs(30) {
            &SAMPLE
        } else {
            return;
        };
        if !slot.swap(true, Ordering::Relaxed) {
            self.obs.record_ws_timing(
                [self.received, self.flushed, self.notices],
                [elapsed, gap, self.max_flush],
                [self.output_first, self.output_last],
            );
        }
    }
}
