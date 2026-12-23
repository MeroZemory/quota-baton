//! Consumption sums for `GET /admin/v1/consumption` (C11). The ledger files are
//! the only source: one thread reads what is retained once, then only what was
//! appended since. A byte offset per file keeps a row from being counted twice,
//! whether it was written before, during or after that first reading. Requests
//! take a copy of the sums and never read a file or wait for the reading.
use super::{CacheUsage, LEDGER_DAYS, LEDGER_MAX_BYTES};
use chrono::{
    DateTime, Duration, FixedOffset, Local, NaiveDate, NaiveTime, TimeZone, Timelike, Utc,
};
use qb_proto::consumption::{
    ConsumptionMetric, ConsumptionResponse, ConsumptionRow, ConsumptionStep, ConsumptionUnrecorded,
};
use serde::{Deserialize, de::IgnoredAny};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, AtomicI64, Ordering},
        mpsc,
    },
    thread,
    time::Duration as StdDuration,
};

const HOURS: i64 = 24;
const DAYS: i64 = 30;
/// Accounts times models in one slot. Beyond it the model is given up, so that
/// client-chosen model names cannot grow the memory.
const SLOT_KEYS: usize = 512;
const MODEL_BYTES: usize = 256;
const LINE_BYTES: u64 = 1024 * 1024;
/// Own rows announce themselves. This finds rows a predecessor core still wrote
/// during a takeover, and lets old slots expire while idle.
const POLL: StdDuration = StdDuration::from_secs(60);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Range {
    Day,
    Week,
    Month,
}
impl Range {
    pub(crate) fn parse(value: Option<&str>) -> Option<Self> {
        match value? {
            "24h" => Some(Self::Day),
            "7d" => Some(Self::Week),
            "30d" => Some(Self::Month),
            _ => None,
        }
    }
}

/// The ledger fields the sums need. Rows of older versions lack the last two.
#[derive(Deserialize)]
struct Row {
    event: Option<IgnoredAny>,
    ts: String,
    family: String,
    route: String,
    transport: String,
    account: Option<String>,
    model: Option<String>,
    status: u16,
    outcome: String,
    cache_usage: Option<CacheUsage>,
    tool_calls: Option<u32>,
}
/// Event rows share the file and may give the same names another type.
#[derive(Deserialize)]
struct Kind {
    event: Option<IgnoredAny>,
    req: Option<IgnoredAny>,
}

impl Row {
    /// The dashboard's rule: one completion is one request, however many
    /// retries or accounts it took and however it ended. Catalog reads, WebSocket
    /// handshakes, connection diagnostics and requests that never reached an
    /// account are not requests here.
    fn counted(&self) -> bool {
        self.event.is_none()
            && self.account.is_some()
            && self.route != "GET /v1/models"
            && !(self.transport == "ws" && self.handshake())
    }
    /// A turn starts at 101 and keeps it unless the provider's error names a
    /// status. A handshake that timed out carries the refusal's status instead.
    fn handshake(&self) -> bool {
        match self.outcome.as_str() {
            "ws_upgrade" | "ws_upgrade_error" | "ws_connection_error" => true,
            "request_timeout" | "rate_wait_timeout" => self.status != 101,
            _ => self.status == 0,
        }
    }
}

#[derive(Clone, Default)]
struct Totals {
    requests: u64,
    measured: u64,
    cached: u64,
    fresh: u64,
    written: u64,
    output: u64,
    output_known: u64,
    tools: u64,
    tools_known: u64,
}
impl Totals {
    fn add(&mut self, row: &Row) {
        let sum = |total: &mut u64, value: u64| *total = total.saturating_add(value);
        self.requests += 1;
        if let Some(count) = row.tool_calls {
            sum(&mut self.tools, count.into());
            self.tools_known += 1;
        }
        let Some(usage) = row.cache_usage else {
            return;
        };
        let Some(input) = usage.input_tokens else {
            return;
        };
        self.measured += 1;
        let cached = usage.cached_tokens.unwrap_or(0);
        sum(&mut self.cached, cached);
        // Codex input includes what was read from cache; Claude's does not.
        sum(
            &mut self.fresh,
            if row.family == "claude" {
                input
            } else {
                input.saturating_sub(cached)
            },
        );
        sum(
            &mut self.written,
            usage.cache_creation_input_tokens.unwrap_or(0),
        );
        if let Some(output) = usage.output_tokens {
            sum(&mut self.output, output);
            self.output_known += 1;
        }
    }
    fn row(
        &self,
        at: DateTime<FixedOffset>,
        account: &str,
        model: Option<&String>,
    ) -> ConsumptionRow {
        let unrecorded = ConsumptionUnrecorded {
            output: self.measured - self.output_known,
            tools: self.requests - self.tools_known,
        };
        let partial = (self.output_known > 0 && unrecorded.output > 0)
            || (self.tools_known > 0 && unrecorded.tools > 0);
        ConsumptionRow {
            at,
            account: account.to_owned(),
            model: model.cloned(),
            requests: self.requests,
            cached: self.cached,
            fresh: self.fresh,
            written: self.written,
            output: (self.output_known > 0).then_some(self.output),
            tools: (self.tools_known > 0).then_some(self.tools),
            unmeasured: self.requests - self.measured,
            unrecorded: partial.then_some(unrecorded),
        }
    }
}

type Slot = BTreeMap<(String, Option<String>), Totals>;

/// What is kept at one moment. Taken once per reading, not per row: asking the
/// system for the local zone is slow on Windows.
#[derive(Clone, Copy)]
struct Kept {
    first_hour: i64,
    first_day: NaiveDate,
    latest: DateTime<Utc>,
}

/// Hours by the Unix second they start at, days by local date.
struct Sums<Z: TimeZone> {
    zone: Z,
    hours: BTreeMap<i64, Slot>,
    days: BTreeMap<NaiveDate, Slot>,
}
impl<Z: TimeZone> Sums<Z> {
    fn new(zone: Z) -> Self {
        Self {
            zone,
            hours: BTreeMap::new(),
            days: BTreeMap::new(),
        }
    }
    fn hour_start(&self, at: DateTime<Utc>) -> DateTime<Z> {
        let local = at.with_timezone(&self.zone);
        let into = Duration::seconds(i64::from(local.minute() * 60 + local.second()));
        // The offset at that instant, so a repeated hour keeps two slots.
        (at - into - Duration::nanoseconds(i64::from(at.timestamp_subsec_nanos())))
            .with_timezone(&self.zone)
    }
    fn day_start(&self, date: NaiveDate) -> DateTime<Z> {
        let midnight = date.and_time(NaiveTime::MIN);
        // A clock change can repeat local midnight or remove it.
        (0..=100)
            .find_map(|quarter| {
                self.zone
                    .from_local_datetime(&(midnight + Duration::minutes(15 * quarter)))
                    .earliest()
            })
            .unwrap_or_else(|| self.zone.from_utc_datetime(&midnight))
    }
    fn first_hour(&self, now: DateTime<Utc>) -> DateTime<Z> {
        self.hour_start(now - Duration::hours(HOURS - 1))
    }
    fn first_day(&self, now: DateTime<Utc>, days: i64) -> NaiveDate {
        now.with_timezone(&self.zone).date_naive() - Duration::days(days - 1)
    }
    fn kept(&self, now: DateTime<Utc>) -> Kept {
        Kept {
            first_hour: self.first_hour(now).timestamp(),
            first_day: self.first_day(now, DAYS),
            latest: now + Duration::days(1),
        }
    }
    fn add(&mut self, row: &Row, at: DateTime<Utc>, kept: Kept) {
        if at > kept.latest {
            return;
        }
        let day = at.with_timezone(&self.zone).date_naive();
        if day >= kept.first_day {
            put(self.days.entry(day).or_default(), row);
        }
        if at.timestamp() >= kept.first_hour {
            let hour = self.hour_start(at).timestamp();
            put(self.hours.entry(hour).or_default(), row);
        }
    }
    fn expire(&mut self, now: DateTime<Utc>) {
        let kept = self.kept(now);
        self.hours.retain(|start, _| *start >= kept.first_hour);
        self.days.retain(|date, _| *date >= kept.first_day);
    }
    fn response(&self, range: Range, now: DateTime<Utc>) -> ConsumptionResponse {
        let fixed = |at: DateTime<Z>| at.fixed_offset();
        let mut rows = Vec::new();
        let mut push = |at: DateTime<FixedOffset>, slot: &Slot| {
            rows.extend(
                slot.iter()
                    .map(|((account, model), totals)| totals.row(at, account, model.as_ref())),
            );
        };
        let (from, to, step) = match range {
            Range::Day => {
                let from = self.first_hour(now);
                let to = self.hour_start(now) + Duration::hours(1);
                for (start, slot) in self.hours.range(from.timestamp()..to.timestamp()) {
                    if let Some(at) = self.zone.timestamp_opt(*start, 0).single() {
                        push(fixed(at), slot);
                    }
                }
                (from, to, ConsumptionStep::Hour)
            }
            Range::Week | Range::Month => {
                let first = self.first_day(now, if range == Range::Week { 7 } else { DAYS });
                let end = self.first_day(now, 1) + Duration::days(1);
                for (date, slot) in self.days.range(first..end) {
                    push(fixed(self.day_start(*date)), slot);
                }
                (
                    self.day_start(first),
                    self.day_start(end),
                    ConsumptionStep::Day,
                )
            }
        };
        ConsumptionResponse {
            from: fixed(from),
            to: fixed(to),
            step,
            metrics: vec![
                ConsumptionMetric::Tokens,
                ConsumptionMetric::Requests,
                ConsumptionMetric::Tools,
            ],
            rows,
            incomplete: false,
        }
    }
}
fn put(slot: &mut Slot, row: &Row) {
    let account = row.account.clone().unwrap_or_default();
    let model = row.model.clone().filter(|model| model.len() <= MODEL_BYTES);
    let mut key = (account, model);
    if slot.len() >= SLOT_KEYS && !slot.contains_key(&key) {
        key.1 = None;
    }
    slot.entry(key).or_default().add(row);
}

struct Shared {
    sums: Mutex<Sums<Local>>,
    /// The retained ledger was read once.
    ready: AtomicBool,
    /// Rows before this Unix millisecond may be missing.
    gap: AtomicI64,
    stop: AtomicBool,
}
impl Shared {
    fn new() -> Self {
        Self {
            sums: Mutex::new(Sums::new(Local)),
            ready: AtomicBool::new(false),
            gap: AtomicI64::new(i64::MIN),
            stop: AtomicBool::new(false),
        }
    }
    fn sums(&self) -> MutexGuard<'_, Sums<Local>> {
        self.sums.lock().unwrap_or_else(|e| e.into_inner())
    }
    fn missing_before(&self, at: DateTime<Utc>) {
        self.gap.fetch_max(at.timestamp_millis(), Ordering::AcqRel);
    }
}

/// The writer's end: tells the reader that the ledger grew.
pub(super) struct Feed {
    tx: mpsc::SyncSender<()>,
    shared: Arc<Shared>,
}
impl Feed {
    pub(super) fn appended(&self) {
        // A full queue already promises a reading that starts after this row.
        let _ = self.tx.try_send(());
    }
    pub(super) fn lost(&self) {
        self.shared.missing_before(Utc::now());
    }
}

pub(super) struct Consumption {
    shared: Arc<Shared>,
    thread: Option<thread::JoinHandle<()>>,
}
impl Consumption {
    pub(super) fn start(home: &Path) -> (Self, Feed) {
        let shared = Arc::new(Shared::new());
        let (tx, rx) = mpsc::sync_channel(1);
        let mut reader = Reader::new(home.join("ledger"), shared.clone());
        let thread = thread::Builder::new()
            .name("qb-consumption".into())
            .spawn(move || {
                reader.rebuild(Utc::now());
                while !matches!(
                    rx.recv_timeout(POLL),
                    Err(mpsc::RecvTimeoutError::Disconnected)
                ) {
                    reader.advance(Utc::now());
                }
            })
            .inspect_err(|_| tracing::warn!("Consumption sums unavailable; thread did not start"))
            .ok();
        let feed = Feed {
            tx,
            shared: shared.clone(),
        };
        (Self { shared, thread }, feed)
    }
    /// No reader; every answer says it is incomplete.
    #[cfg(test)]
    pub(super) fn idle() -> Self {
        Self {
            shared: Arc::new(Shared::new()),
            thread: None,
        }
    }
    /// A request row never reached the ledger.
    pub(super) fn lost(&self) {
        self.shared.missing_before(Utc::now());
    }
    /// Ends a reading in progress. The thread itself ends with the writer.
    pub(super) fn stop(&mut self) -> Option<thread::JoinHandle<()>> {
        self.shared.stop.store(true, Ordering::Release);
        self.thread.take()
    }
    pub(super) fn response(&self, range: Range, now: DateTime<Utc>) -> ConsumptionResponse {
        let live = self.shared.ready.load(Ordering::Acquire)
            && self
                .thread
                .as_ref()
                .is_some_and(|thread| !thread.is_finished());
        let mut response = self.shared.sums().response(range, now);
        response.incomplete =
            !live || self.shared.gap.load(Ordering::Acquire) > response.from.timestamp_millis();
        response
    }
}

struct Reader {
    dir: PathBuf,
    shared: Arc<Shared>,
    /// Bytes of each file already in the sums.
    offsets: BTreeMap<NaiveDate, u64>,
    last: NaiveDate,
}
impl Reader {
    fn new(dir: PathBuf, shared: Arc<Shared>) -> Self {
        Self {
            dir,
            shared,
            offsets: BTreeMap::new(),
            last: NaiveDate::MIN,
        }
    }
    /// Reads the retained ledger once, newest day first.
    fn rebuild(&mut self, now: DateTime<Utc>) {
        self.last = now.date_naive();
        match self.files() {
            Ok(files) => {
                if let Some(at) = retention_edge(&files, now.date_naive()) {
                    self.shared.missing_before(at);
                }
                for date in files.keys().rev() {
                    self.read(*date, now, true);
                }
            }
            Err(_) => self.shared.missing_before(now),
        }
        if !self.shared.stop.load(Ordering::Acquire) {
            self.shared.sums().expire(now);
            self.shared.ready.store(true, Ordering::Release);
        }
    }
    /// Reads what was appended. The day before is included: a row can still be
    /// written there while the date changes.
    fn advance(&mut self, now: DateTime<Utc>) {
        let today = now.date_naive();
        let first = self.last.min(today) - Duration::days(1);
        for date in first.iter_days().take_while(|date| *date <= today) {
            self.read(date, now, false);
        }
        self.last = today;
        // Kept past the ledger's own retention, so no file is ever read again.
        self.offsets
            .retain(|date, _| *date >= today - Duration::days(DAYS + 2));
        self.shared.sums().expire(now);
    }
    fn files(&self) -> io::Result<BTreeMap<NaiveDate, u64>> {
        let mut files = BTreeMap::new();
        for entry in fs::read_dir(&self.dir)? {
            let entry = entry?;
            if let Some(date) = entry
                .file_name()
                .to_str()
                .and_then(|name| name.strip_suffix(".jsonl"))
                .and_then(|name| NaiveDate::parse_from_str(name, "%Y-%m-%d").ok())
            {
                files.insert(date, entry.metadata()?.len());
            }
        }
        Ok(files)
    }
    fn read(&mut self, date: NaiveDate, now: DateTime<Utc>, listed: bool) {
        let start = self.offsets.get(&date).copied().unwrap_or(0);
        let mut offset = start;
        let result = self.read_from(date, now, &mut offset);
        if offset != start {
            self.offsets.insert(date, offset);
        }
        let whole = match result {
            Ok(whole) => whole,
            // No request that day, or an old file that retention removed.
            Err(error) => error.kind() == io::ErrorKind::NotFound && !listed,
        };
        if !whole {
            // A row starts before it is written, so none is later than its file.
            self.shared
                .missing_before(now.min(utc_midnight(date + Duration::days(1))));
        }
    }
    /// Adds complete lines from `offset` on and moves it past each of them.
    /// `false` means that something in the file could not be used.
    fn read_from(&self, date: NaiveDate, now: DateTime<Utc>, offset: &mut u64) -> io::Result<bool> {
        let mut file = File::open(self.dir.join(format!("{}.jsonl", date.format("%Y-%m-%d"))))?;
        let length = file.metadata()?.len();
        if length < *offset {
            // Cut or replaced: what is left may already be in the sums.
            *offset = length;
            return Ok(false);
        }
        if length == *offset {
            return Ok(true);
        }
        let kept = self.shared.sums().kept(now);
        file.seek(SeekFrom::Start(*offset))?;
        let mut reader = BufReader::with_capacity(256 * 1024, file);
        let mut line = Vec::new();
        let mut whole = true;
        while !self.shared.stop.load(Ordering::Acquire) {
            line.clear();
            let read = (&mut reader)
                .take(LINE_BYTES)
                .read_until(b'\n', &mut line)? as u64;
            if read == 0 {
                break;
            }
            if line.last() == Some(&b'\n') {
                whole &= self.line(&line, kept);
                *offset += read;
            } else if read < LINE_BYTES {
                // Still being written, unless the day is over.
                whole &= date >= now.date_naive();
                break;
            } else {
                whole = false;
                *offset += read + skip_line(&mut reader)?;
            }
        }
        Ok(whole)
    }
    fn line(&self, line: &[u8], kept: Kept) -> bool {
        let Ok(row) = serde_json::from_slice::<Row>(line) else {
            return line.trim_ascii().is_empty()
                || serde_json::from_slice::<Kind>(line)
                    .is_ok_and(|row| row.event.is_some() || row.req.is_none());
        };
        if !row.counted() {
            return true;
        }
        let Ok(at) = DateTime::parse_from_rfc3339(&row.ts) else {
            return false;
        };
        self.shared.sums().add(&row, at.to_utc(), kept);
        true
    }
}

/// Nothing says what retention removed, so a ledger that reaches its limit in
/// days or bytes is taken to have lost what came before its oldest file.
fn retention_edge(files: &BTreeMap<NaiveDate, u64>, today: NaiveDate) -> Option<DateTime<Utc>> {
    let oldest = *files.keys().next()?;
    let total: u64 = files.values().sum();
    let largest = files.values().max().copied().unwrap_or(0);
    (oldest <= today - Duration::days(LEDGER_DAYS - 1) || total + largest > LEDGER_MAX_BYTES)
        .then(|| utc_midnight(oldest))
}
fn utc_midnight(date: NaiveDate) -> DateTime<Utc> {
    date.and_time(NaiveTime::MIN).and_utc()
}
/// Passes the rest of an oversized line without keeping it.
fn skip_line(reader: &mut impl BufRead) -> io::Result<u64> {
    let mut skipped = 0;
    loop {
        let buffer = reader.fill_buf()?;
        let end = buffer.iter().position(|byte| *byte == b'\n');
        let used = end.map_or(buffer.len(), |at| at + 1);
        reader.consume(used);
        skipped += used as u64;
        if end.is_some() || used == 0 {
            return Ok(skipped);
        }
    }
}

#[cfg(test)]
#[path = "consumption_tests.rs"]
mod tests;
