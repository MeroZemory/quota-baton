use super::*;
use chrono::{LocalResult, NaiveDateTime, Offset};
use serde_json::{Value, json};

/// One clock change at a fixed instant; `Local` cannot be set in a test.
#[derive(Clone, Copy, Debug)]
struct Zone {
    before: FixedOffset,
    after: FixedOffset,
    change: DateTime<Utc>,
}
/// The zone's offset on one side of the change.
#[derive(Clone, Copy, Debug)]
struct Side(Zone, FixedOffset);
impl Offset for Side {
    fn fix(&self) -> FixedOffset {
        self.1
    }
}
impl TimeZone for Zone {
    type Offset = Side;
    fn from_offset(offset: &Side) -> Self {
        offset.0
    }
    fn offset_from_local_date(&self, _: &NaiveDate) -> LocalResult<Side> {
        unreachable!()
    }
    fn offset_from_local_datetime(&self, local: &NaiveDateTime) -> LocalResult<Side> {
        let at = |offset: FixedOffset| {
            (*local - Duration::seconds(offset.local_minus_utc().into())).and_utc()
        };
        let before = (at(self.before) < self.change).then_some(Side(*self, self.before));
        let after = (at(self.after) >= self.change).then_some(Side(*self, self.after));
        match (before, after) {
            (Some(first), Some(second)) => LocalResult::Ambiguous(first, second),
            (Some(one), None) | (None, Some(one)) => LocalResult::Single(one),
            (None, None) => LocalResult::None,
        }
    }
    fn offset_from_utc_date(&self, _: &NaiveDate) -> Side {
        unreachable!()
    }
    fn offset_from_utc_datetime(&self, utc: &NaiveDateTime) -> Side {
        Side(
            *self,
            if utc.and_utc() < self.change {
                self.before
            } else {
                self.after
            },
        )
    }
}
fn hours(count: i32) -> FixedOffset {
    FixedOffset::east_opt(count * 3600).unwrap()
}
fn utc(value: &str) -> DateTime<Utc> {
    value.parse().unwrap()
}

/// What the relay writes today for one completed request.
fn request(at: DateTime<Utc>, account: &str, usage: Value, tools: Option<u32>) -> Value {
    let claude = account.starts_with("cl-");
    let mut row = json!({
        "ts": at.to_rfc3339(), "req": "synthetic", "family": if claude { "claude" } else { "codex" },
        "route": if claude { "POST /v1/messages" } else { "POST /v1/responses" },
        "transport": "http", "account": account, "session": null, "model": "model-a",
        "status": 200, "outcome": "ok", "attempts": 1, "attempt_details": [],
    });
    if !usage.is_null() {
        row["cache_usage"] = usage;
    }
    if let Some(tools) = tools {
        row["tool_calls"] = tools.into();
    }
    row
}
fn plain(at: DateTime<Utc>) -> Value {
    request(at, "cx-one", Value::Null, None)
}
fn row(value: &Value) -> Row {
    serde_json::from_value(value.clone()).unwrap()
}
fn sums<Z: TimeZone>(zone: Z, now: DateTime<Utc>, rows: &[Value]) -> Sums<Z> {
    let mut sums = Sums::new(zone);
    for value in rows {
        let row = row(value);
        assert!(row.counted(), "{value}");
        let kept = sums.kept(now);
        sums.add(&row, utc(&row.ts), kept);
    }
    sums
}
fn total(response: &ConsumptionResponse) -> u64 {
    response.rows.iter().map(|row| row.requests).sum()
}

#[test]
fn both_providers_split_input_without_overlap() {
    let now = utc("2026-12-23T03:30:00Z");
    let sums = sums(
        hours(9),
        now,
        &[
            request(
                now,
                "cx-one",
                json!({"input_tokens":100,"cached_tokens":80,"cache_creation_input_tokens":null,"output_tokens":7}),
                Some(3),
            ),
            request(
                now,
                "cl-one",
                json!({"input_tokens":5,"cached_tokens":80,"cache_creation_input_tokens":11,"output_tokens":9}),
                Some(0),
            ),
        ],
    );
    for range in [Range::Day, Range::Week, Range::Month] {
        let value = serde_json::to_value(sums.response(range, now)).unwrap();
        let at = if range == Range::Day {
            "2026-12-23T12:00:00+09:00"
        } else {
            "2026-12-23T00:00:00+09:00"
        };
        assert_eq!(
            value["rows"],
            json!([
                {"at":at,"account":"cl-one","model":"model-a","requests":1,"cached":80,"fresh":5,
                 "written":11,"output":9,"tools":0,"unmeasured":0},
                {"at":at,"account":"cx-one","model":"model-a","requests":1,"cached":80,"fresh":20,
                 "written":0,"output":7,"tools":3,"unmeasured":0},
            ])
        );
        assert_eq!(value["metrics"], json!(["tokens", "requests", "tools"]));
        assert_eq!(
            value["step"],
            if range == Range::Day { "hour" } else { "day" }
        );
    }
}

#[test]
fn counts_that_were_not_recorded_stay_null_or_are_marked() {
    let now = utc("2026-12-23T03:30:00Z");
    // Rows written before the two counts existed, and one without any usage.
    let old = json!({"input_tokens":10,"cached_tokens":4,"cache_creation_input_tokens":null});
    let mut rows = vec![
        request(now, "cx-one", old.clone(), None),
        request(now, "cx-one", old, None),
        plain(now),
    ];
    let before = sums(Utc, now, &rows).response(Range::Day, now);
    let row = &before.rows[0];
    assert_eq!((row.requests, row.unmeasured, row.fresh), (3, 1, 12));
    assert_eq!((row.output, row.tools, row.unrecorded), (None, None, None));
    let wire = serde_json::to_value(row).unwrap();
    assert!(wire["output"].is_null() && wire["tools"].is_null());
    assert!(wire.get("unrecorded").is_none());

    rows.push(request(
        now,
        "cx-one",
        json!({"input_tokens":1,"cached_tokens":null,"cache_creation_input_tokens":null,"output_tokens":6}),
        Some(2),
    ));
    let mixed = sums(Utc, now, &rows).response(Range::Day, now);
    let row = &mixed.rows[0];
    assert_eq!((row.output, row.tools), (Some(6), Some(2)));
    assert_eq!(
        serde_json::to_value(row).unwrap()["unrecorded"],
        json!({"output":2,"tools":3})
    );
}

#[test]
fn only_what_the_dashboard_counts_is_a_request() {
    let now = Utc::now();
    let with = |changes: Value| {
        let mut value = plain(now);
        for (key, change) in changes.as_object().unwrap() {
            value[key] = change.clone();
        }
        row(&value).counted()
    };
    assert!(with(json!({})));
    // Failures and turns count once, whatever happened inside.
    assert!(with(json!({"status":429,"outcome":"upstream_error"})));
    assert!(with(
        json!({"status":0,"outcome":"client_drop","attempts":3})
    ));
    assert!(with(
        json!({"transport":"ws","status":101,"outcome":"client_drop"})
    ));
    assert!(with(
        json!({"transport":"ws","status":101,"outcome":"request_timeout"})
    ));
    assert!(with(
        json!({"transport":"ws","status":400,"outcome":"upstream_error"})
    ));
    assert!(!with(json!({"account":null})));
    assert!(!with(json!({"route":"GET /v1/models"})));
    assert!(!with(json!({"event":"takeover"})));
    for outcome in ["ws_upgrade", "ws_upgrade_error", "ws_connection_error"] {
        assert!(!with(
            json!({"transport":"ws","status":101,"outcome":outcome})
        ));
    }
    assert!(!with(
        json!({"transport":"ws","status":504,"outcome":"request_timeout"})
    ));
    assert!(!with(
        json!({"transport":"ws","status":0,"outcome":"client_drop"})
    ));
}

#[test]
fn hours_break_at_their_edges_and_leave_after_a_day() {
    let now = utc("2026-12-23T03:30:00Z");
    let rows: Vec<_> = [
        "2026-12-22T03:59:59.999Z",
        "2026-12-22T04:00:00Z",
        "2026-12-23T02:59:59.999Z",
        "2026-12-23T03:00:00Z",
    ]
    .map(|at| plain(utc(at)))
    .into();
    let mut sums = sums(hours(9), now, &rows);
    let response = sums.response(Range::Day, now);
    assert_eq!(response.from.to_rfc3339(), "2026-12-22T13:00:00+09:00");
    assert_eq!(response.to.to_rfc3339(), "2026-12-23T13:00:00+09:00");
    let slots: Vec<_> = response
        .rows
        .iter()
        .map(|row| row.at.to_rfc3339())
        .collect();
    assert_eq!(
        slots,
        [
            "2026-12-22T13:00:00+09:00",
            "2026-12-23T11:00:00+09:00",
            "2026-12-23T12:00:00+09:00"
        ]
    );
    // An idle hour later the oldest slot is out of the answer and of memory.
    let later = now + Duration::minutes(30);
    assert_eq!(total(&sums.response(Range::Day, later)), 2);
    sums.expire(later);
    assert_eq!(sums.hours.len(), 2);
}

#[test]
fn half_hour_zones_use_their_own_hours() {
    let now = utc("2026-12-23T03:40:00Z");
    let zone = FixedOffset::east_opt(5 * 3600 + 1800).unwrap();
    let response = sums(zone, now, &[plain(now)]).response(Range::Day, now);
    assert_eq!(
        response.rows[0].at.to_rfc3339(),
        "2026-12-23T09:00:00+05:30"
    );
    assert_eq!(response.to - response.from, Duration::hours(24));
}

#[test]
fn days_break_at_local_midnight_and_expire_after_thirty() {
    let now = utc("2026-12-23T03:30:00Z");
    let rows: Vec<_> = [
        "2026-11-23T14:59:59Z",
        "2026-11-23T15:00:00Z",
        "2026-12-16T14:59:59Z",
        "2026-12-16T15:00:00Z",
        "2026-12-22T14:59:59Z",
        "2026-12-22T15:00:00Z",
    ]
    .map(|at| plain(utc(at)))
    .into();
    let mut sums = sums(hours(9), now, &rows);
    let week = sums.response(Range::Week, now);
    assert_eq!(week.from.to_rfc3339(), "2026-12-17T00:00:00+09:00");
    assert_eq!(week.to.to_rfc3339(), "2026-12-24T00:00:00+09:00");
    let slots: Vec<_> = week.rows.iter().map(|row| row.at.to_rfc3339()).collect();
    assert_eq!(
        slots,
        [
            "2026-12-17T00:00:00+09:00",
            "2026-12-22T00:00:00+09:00",
            "2026-12-23T00:00:00+09:00"
        ]
    );
    let month = sums.response(Range::Month, now);
    assert_eq!(month.from.to_rfc3339(), "2026-11-24T00:00:00+09:00");
    assert_eq!(total(&month), 5);
    let next = now + Duration::days(1);
    assert_eq!(total(&sums.response(Range::Month, next)), 4);
    sums.expire(next);
    assert_eq!(sums.days.len(), 4);
}

#[test]
fn clock_changes_keep_every_slot_apart() {
    // Forward at 02:00 local, back at 02:00 local, forward at midnight.
    let forward = Zone {
        before: hours(1),
        after: hours(2),
        change: utc("2026-03-29T01:00:00Z"),
    };
    let now = utc("2026-03-29T10:15:00Z");
    let around = [
        plain(utc("2026-03-29T00:30:00Z")),
        plain(utc("2026-03-29T01:30:00Z")),
    ];
    let day = sums(forward, now, &around).response(Range::Day, now);
    let slots: Vec<_> = day.rows.iter().map(|row| row.at.to_rfc3339()).collect();
    assert_eq!(
        slots,
        ["2026-03-29T01:00:00+01:00", "2026-03-29T03:00:00+02:00"]
    );
    let week = sums(forward, now, &around).response(Range::Week, now);
    assert_eq!(week.from.to_rfc3339(), "2026-03-23T00:00:00+01:00");
    assert_eq!(week.to.to_rfc3339(), "2026-03-30T00:00:00+02:00");
    assert_eq!((week.rows.len(), week.rows[0].requests), (1, 2));

    let back = Zone {
        before: hours(2),
        after: hours(1),
        change: utc("2026-10-25T01:00:00Z"),
    };
    let now = utc("2026-10-25T10:15:00Z");
    let around = [
        plain(utc("2026-10-25T00:30:00Z")),
        plain(utc("2026-10-25T01:30:00Z")),
    ];
    let day = sums(back, now, &around).response(Range::Day, now);
    let slots: Vec<_> = day.rows.iter().map(|row| row.at.to_rfc3339()).collect();
    assert_eq!(
        slots,
        ["2026-10-25T02:00:00+02:00", "2026-10-25T02:00:00+01:00"]
    );
    assert_eq!(day.to - day.from, Duration::hours(24));

    let midnight = Zone {
        before: hours(-4),
        after: hours(-3),
        change: utc("2026-09-06T04:00:00Z"),
    };
    let now = utc("2026-09-06T15:00:00Z");
    let week = sums(midnight, now, &[plain(now)]).response(Range::Week, now);
    assert_eq!(week.rows[0].at.to_rfc3339(), "2026-09-06T01:00:00-03:00");
}

#[test]
fn model_names_cannot_grow_a_slot_without_end() {
    let now = utc("2026-12-23T03:30:00Z");
    let mut rows: Vec<_> = (0..2 * SLOT_KEYS)
        .map(|index| {
            let mut value = plain(now);
            value["model"] = format!("model-{index}").into();
            value
        })
        .collect();
    rows[0]["model"] = "m".repeat(MODEL_BYTES + 1).into();
    let response = sums(Utc, now, &rows).response(Range::Day, now);
    assert_eq!(response.rows.len(), SLOT_KEYS);
    assert_eq!(total(&response), 2 * SLOT_KEYS as u64);
    assert_eq!(response.rows[0].model, None);
}

struct Ledger {
    home: tempfile::TempDir,
    shared: Arc<Shared>,
    reader: Reader,
}
impl Ledger {
    fn new() -> Self {
        let home = tempfile::tempdir().unwrap();
        fs::create_dir(home.path().join("ledger")).unwrap();
        let shared = Arc::new(Shared::new());
        let reader = Reader::new(home.path().join("ledger"), shared.clone());
        Self {
            home,
            shared,
            reader,
        }
    }
    fn path(&self, at: DateTime<Utc>) -> PathBuf {
        self.home
            .path()
            .join(format!("ledger/{}.jsonl", at.format("%Y-%m-%d")))
    }
    fn write(&self, at: DateTime<Utc>, bytes: &[u8]) {
        use io::Write;
        fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.path(at))
            .unwrap()
            .write_all(bytes)
            .unwrap();
    }
    fn append(&self, at: DateTime<Utc>, value: &Value) {
        self.write(at, format!("{value}\n").as_bytes());
    }
    fn requests(&self, range: Range, now: DateTime<Utc>) -> u64 {
        total(&self.shared.sums().response(range, now))
    }
    /// What an answer would say of missing rows once the thread is running.
    fn damaged(&self, range: Range, now: DateTime<Utc>) -> bool {
        let from = self.shared.sums().response(range, now).from;
        self.shared.gap.load(Ordering::Acquire) > from.timestamp_millis()
    }
}

#[test]
fn rebuild_and_live_rows_are_each_counted_once() {
    let mut ledger = Ledger::new();
    let now = Utc::now();
    let yesterday = now - Duration::days(1);
    ledger.append(yesterday, &plain(yesterday));
    ledger.append(now, &plain(now));
    // Event rows share the file, also with fields of another type.
    ledger.append(now, &json!({"ts":now,"event":"takeover","phase":"start"}));
    ledger.append(now, &json!({"ts":now,"event":"x","status":"text"}));
    let torn = format!("{}\n", plain(now));
    ledger.write(now, &torn.as_bytes()[..20]);
    assert!(!ledger.shared.ready.load(Ordering::Acquire));
    ledger.reader.rebuild(now);
    assert!(ledger.shared.ready.load(Ordering::Acquire));
    assert_eq!(ledger.requests(Range::Week, now), 2);
    // The row in the middle of being written is taken once it is complete.
    ledger.write(now, &torn.as_bytes()[20..]);
    for _ in 0..3 {
        ledger.reader.advance(now);
        assert_eq!(ledger.requests(Range::Week, now), 3);
    }
    // A late row in yesterday's file, then the first one of a new day.
    ledger.append(yesterday, &plain(yesterday));
    ledger.reader.advance(now);
    let tomorrow = now + Duration::days(1);
    ledger.append(tomorrow, &plain(tomorrow));
    ledger.reader.advance(tomorrow);
    ledger.reader.advance(tomorrow);
    assert_eq!(ledger.requests(Range::Week, tomorrow), 5);
    assert!(!ledger.damaged(Range::Month, tomorrow));
}

#[test]
fn an_older_core_format_is_summed() {
    let mut ledger = Ledger::new();
    let now = Utc::now();
    ledger.append(
        now,
        &json!({"ts":now.to_rfc3339(),"req":"r","family":"claude","route":"POST /v1/messages",
            "transport":"http","account":"cl-one","session":null,"model":null,"originator":null,
            "ua":null,"status":200,"upstream_status":200,"ttfb_ms":1,"dur_ms":1,"bytes_in":1,
            "bytes_out":1,"attempts":1,"outcome":"ok"}),
    );
    ledger.reader.rebuild(now);
    let response = ledger.shared.sums().response(Range::Day, now);
    assert_eq!(
        (response.rows[0].requests, response.rows[0].unmeasured),
        (1, 1)
    );
    assert!(!ledger.damaged(Range::Month, now));
}

#[test]
fn unreadable_ledger_parts_only_mark_ranges_that_reach_them() {
    let now = Utc::now();
    let old = now - Duration::days(10);
    // A file that cannot be read at all, a torn end, a foreign line, an
    // oversized line.
    let damages: [&dyn Fn(&Ledger); 4] = [
        &|ledger| fs::create_dir(ledger.path(old)).unwrap(),
        &|ledger| ledger.write(old, b"{\"ts\":"),
        &|ledger| ledger.write(old, b"not json\n"),
        &|ledger| {
            ledger.write(old, &vec![b'x'; LINE_BYTES as usize + 9]);
            ledger.write(old, b"\n");
            ledger.append(old, &plain(old));
        },
    ];
    for (index, damage) in damages.iter().enumerate() {
        let mut ledger = Ledger::new();
        damage(&ledger);
        ledger.append(now, &plain(now));
        ledger.reader.rebuild(now);
        assert!(ledger.damaged(Range::Month, now), "{index}");
        assert!(!ledger.damaged(Range::Week, now), "{index}");
        assert!(!ledger.damaged(Range::Day, now), "{index}");
        // The rest of the ledger is still there.
        let expected = if index == 3 { 2 } else { 1 };
        assert_eq!(ledger.requests(Range::Month, now), expected, "{index}");
    }
}

#[test]
fn a_cut_file_is_marked_and_never_read_twice() {
    let mut ledger = Ledger::new();
    let now = Utc::now();
    ledger.append(now, &plain(now));
    ledger.append(now, &plain(now));
    ledger.reader.rebuild(now);
    let kept = format!("{}\n", plain(now));
    fs::write(ledger.path(now), &kept).unwrap();
    ledger.reader.advance(now);
    ledger.append(now, &plain(now));
    ledger.reader.advance(now);
    assert_eq!(ledger.requests(Range::Day, now), 3);
    assert!(ledger.damaged(Range::Day, now));
}

#[test]
fn retention_marks_only_ranges_older_than_what_is_left() {
    let today = Utc::now().date_naive();
    let files = |days: &[i64], size: u64| -> BTreeMap<_, _> {
        days.iter()
            .map(|age| (today - Duration::days(*age), size))
            .collect()
    };
    assert_eq!(retention_edge(&files(&[], 0), today), None);
    // A new installation lost nothing.
    assert_eq!(retention_edge(&files(&[0, 5, 29], 10), today), None);
    assert_eq!(
        retention_edge(&files(&[0, 30], 10), today),
        Some(utc_midnight(today - Duration::days(30)))
    );
    assert_eq!(
        retention_edge(&files(&[0, 1, 2], LEDGER_MAX_BYTES / 4 + 1), today),
        Some(utc_midnight(today - Duration::days(2)))
    );
    assert_eq!(
        retention_edge(&files(&[0, 1], LEDGER_MAX_BYTES / 4), today),
        None
    );
}

/// The files are UTC days and the slots local days.
#[test]
fn retention_keeps_the_oldest_local_day_whole_in_every_zone() {
    let midnight = utc("2026-12-23T00:00:00Z");
    for zone in [-11, 0, 9, 14] {
        for hour in 0..24 {
            let now = midnight + Duration::hours(hour);
            let dir = tempfile::tempdir().unwrap();
            for age in 0..40 {
                let name = (now - Duration::days(age)).format("%Y-%m-%d.jsonl");
                fs::write(dir.path().join(name.to_string()), "row\n").unwrap();
            }
            super::super::retain(dir.path(), now.date_naive(), LEDGER_MAX_BYTES).unwrap();
            let left: BTreeMap<_, _> = fs::read_dir(dir.path())
                .unwrap()
                .map(|entry| {
                    let path = entry.unwrap().path();
                    let day = path.file_stem().unwrap().to_str().unwrap();
                    (day.parse::<NaiveDate>().unwrap(), 4)
                })
                .collect();
            let from = Sums::new(hours(zone)).response(Range::Month, now).from;
            assert!(left.contains_key(&from.date_naive()), "{zone} {now}");
            assert!(
                retention_edge(&left, now.date_naive()).unwrap() <= from,
                "{zone} {now}: the range would be called incomplete"
            );
        }
    }
}

fn wait(consumption: &Consumption, range: Range, requests: u64) -> ConsumptionResponse {
    let deadline = std::time::Instant::now() + StdDuration::from_secs(20);
    loop {
        let response = consumption.response(range, Utc::now());
        if !response.incomplete && total(&response) == requests {
            return response;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "{requests} requests expected: {response:?}"
        );
        thread::sleep(StdDuration::from_millis(5));
    }
}

/// Through the real writer: rows arrive while the retained ledger is still being
/// read, and a restart gives the same sums.
#[test]
fn rows_written_during_the_first_reading_are_counted_once() {
    let home = super::super::tests::directory();
    let home = home.path().join("home");
    crate::platform::ensure_private_dir_all(&home.join("ledger")).unwrap();
    let at = Utc::now() - Duration::hours(30);
    let line = format!("{}\n", plain(at));
    fs::write(
        home.join(format!("ledger/{}.jsonl", at.format("%Y-%m-%d"))),
        line.repeat(20_000),
    )
    .unwrap();
    let observability = super::super::Observability::new(&home, None).unwrap();
    for _ in 0..200 {
        let mut record = super::super::tests::record();
        record.ts = Utc::now().to_rfc3339();
        record.account = Some("cx-one".into());
        record.route = "POST /v1/responses".into();
        observability.record_request(record);
        thread::sleep(StdDuration::from_micros(200));
    }
    wait(&observability.consumption, Range::Week, 20_200);
    drop(observability);
    let observability = super::super::Observability::new(&home, None).unwrap();
    wait(&observability.consumption, Range::Week, 20_200);
}

#[test]
fn a_request_that_never_reached_the_ledger_is_reported() {
    let home = tempfile::tempdir().unwrap();
    fs::create_dir(home.path().join("ledger")).unwrap();
    let (mut consumption, feed) = Consumption::start(home.path());
    wait(&consumption, Range::Day, 0);
    feed.lost();
    for range in [Range::Day, Range::Week, Range::Month] {
        assert!(consumption.response(range, Utc::now()).incomplete);
    }
    // A day later only the longer ranges still reach that moment.
    let tomorrow = Utc::now() + Duration::hours(25);
    assert!(!consumption.response(Range::Day, tomorrow).incomplete);
    assert!(consumption.response(Range::Week, tomorrow).incomplete);
    drop(feed);
    consumption.stop().unwrap().join().unwrap();
}

#[test]
fn answers_are_incomplete_without_a_finished_first_reading() {
    let consumption = Consumption::idle();
    assert!(consumption.response(Range::Day, Utc::now()).incomplete);
    consumption.shared.ready.store(true, Ordering::Release);
    assert!(consumption.response(Range::Day, Utc::now()).incomplete);
}

#[test]
fn only_the_three_ranges_exist() {
    assert_eq!(Range::parse(Some("24h")), Some(Range::Day));
    assert_eq!(Range::parse(Some("7d")), Some(Range::Week));
    assert_eq!(Range::parse(Some("30d")), Some(Range::Month));
    for value in [None, Some(""), Some("48h"), Some("24H"), Some("30d ")] {
        assert_eq!(Range::parse(value), None);
    }
}

/// Run by hand, optimized: `cargo --config profile.dev.opt-level=3 test -p qb-core
/// --lib large_ledger -- --ignored --nocapture`.
#[test]
#[ignore = "measures a synthetic ledger near the retention cap"]
fn large_ledger_reading_and_answer_times() {
    use io::Write;
    let mut ledger = Ledger::new();
    let now = Utc::now();
    let (mut rows, mut bytes) = (0_u64, 0_u64);
    for day in 0..29 {
        let at = now - Duration::days(day);
        let mut file = io::BufWriter::new(File::create(ledger.path(at)).unwrap());
        for index in 0..22_000_u64 {
            let mut value = request(
                at,
                &format!(
                    "c{}-{:06}",
                    if index % 2 == 0 { "l" } else { "x" },
                    index % 20
                ),
                json!({"input_tokens":123456,"cached_tokens":120000,
                    "cache_creation_input_tokens":2345,"output_tokens":1234}),
                Some(3),
            );
            value["model"] = format!("model-{}", index % 8).into();
            value["session"] = "0123456789ab".into();
            value["ua"] = "synthetic/1.0".into();
            value["req"] = "0".repeat(32).into();
            value["attempt_details"] = json!([{"account":"cx-000001","status":200,
                "outcome":"ok","detail":"d".repeat(300)}]);
            let line = format!("{value}\n");
            file.write_all(line.as_bytes()).unwrap();
            rows += 1;
            bytes += line.len() as u64;
        }
        file.flush().unwrap();
    }
    let start = std::time::Instant::now();
    ledger.reader.rebuild(now);
    let rebuild = start.elapsed();
    let start = std::time::Instant::now();
    let response = ledger.shared.sums().response(Range::Month, now);
    let answer = start.elapsed();
    let start = std::time::Instant::now();
    ledger.append(now, &plain(now));
    ledger.reader.advance(now);
    let live = start.elapsed();
    assert_eq!(total(&response), rows);
    eprintln!(
        "{rows} rows, {} MB: first reading {rebuild:?}, 30d answer {answer:?} ({} rows, {} bytes), one live row {live:?}",
        bytes / 1_000_000,
        response.rows.len(),
        serde_json::to_vec(&response).unwrap().len(),
    );
}
