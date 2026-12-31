use std::{
    io::{self, Write},
    pin::Pin,
    task::{Context, Poll},
};

use axum::{
    body::Body,
    http::{HeaderMap, StatusCode},
};
use bytes::Bytes;
use futures_util::{FutureExt, Stream, StreamExt};
use tokio::sync::mpsc;

use crate::relay::{
    hold::{HOLD_LIMIT, HeldResponse},
    ledger::Completion,
    reply_tools::ReplyTools,
    sse_shape,
};

// 전송 실패, 본문 중단, 관측 한도 초과에도 미확인으로 딱 한 번 마친다.
pub(super) struct PaceFeedback(Option<Box<dyn FnOnce(&'static str) + Send + Sync>>);

impl PaceFeedback {
    pub(super) fn new(publish: impl FnOnce(&'static str) + Send + Sync + 'static) -> Self {
        Self(Some(Box::new(publish)))
    }

    pub(super) fn report(&mut self, tier: &'static str) {
        if let Some(publish) = self.0.take() {
            publish(tier);
        }
    }
}

impl Drop for PaceFeedback {
    fn drop(&mut self) {
        self.report("unknown");
    }
}

pub(super) fn completed_tier(response: &serde_json::Value, completed_event: bool) -> &'static str {
    if !response["error"].is_null()
        || !(response["status"] == "completed"
            || (completed_event && response.get("status").is_none()))
    {
        return "unknown";
    }
    match response["service_tier"].as_str() {
        Some("priority") => "priority",
        Some("default") => "default",
        Some("auto") => "auto",
        Some(_) => "other",
        None => "unknown",
    }
}

struct Chunk {
    bytes: Result<Bytes, io::Error>,
    terminal: Option<(Completion, String)>,
}

struct Receiver(mpsc::Receiver<Chunk>);

impl Stream for Receiver {
    type Item = Result<Bytes, io::Error>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.0.poll_recv(cx).map(|chunk| {
            chunk.map(|chunk| {
                // 소비자에게 종료 바이트를 반환할 때만 원장을 확정한다.
                if let Some((completion, outcome)) = chunk.terminal {
                    completion.finish(&outcome);
                }
                chunk.bytes
            })
        })
    }
}

pub(in crate::relay) fn body(
    mut completion: Completion,
    held: HeldResponse,
    status: StatusCode,
    response_headers: &HeaderMap,
    success_outcome: &str,
) -> Body {
    completion.record.status = status.as_u16();
    let success_outcome = success_outcome.to_owned();
    if let Some(decoded) = crate::relay::hold::decoded_side(response_headers, &held.prefix)
        && let Ok(value) = serde_json::from_slice::<serde_json::Value>(&decoded)
    {
        observe_json(&mut completion, &value);
    }
    let mut observer = Observer::new(response_headers);
    observer.error_body = (!status.is_success()).then(Vec::new);
    observer.note(Some(&mut completion));
    // 한 조각만 대기시키고 종료 청크가 소비될 때까지 completion을 함께 보관한다.
    let (tx, rx) = mpsc::channel(1);
    let response_headers = response_headers.clone();
    crate::boxes::spawn(async move {
        let mut json_body = response_headers
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .filter(|v| v.to_ascii_lowercase().contains("json"))
            .map(|_| Vec::new());
        let runtime = completion.runtime.clone();
        let account = completion.record.account.clone();
        let provider = if completion.record.family == "claude" {
            crate::accounts::Provider::Claude
        } else {
            crate::accounts::Provider::Codex
        };
        let model = completion.record.model.clone();
        let failed_access = completion.failed_access.clone();
        let notice_session = completion.record.session.clone();
        let mut observed_error = 0;
        let mut completion = Some(completion);
        let HeldResponse {
            prefix,
            remainder,
            mut stream,
            terminal,
            ..
        } = held;
        let initial = (!prefix.is_empty())
            .then_some(prefix)
            .into_iter()
            .chain(remainder);
        let mut pending = initial.map(Ok).collect::<std::collections::VecDeque<_>>();
        let mut terminal = terminal;
        loop {
            let next = if let Some(chunk) = pending.pop_front() {
                Some(chunk)
            } else if let Some(error) = terminal.take() {
                Some(Err(error))
            } else {
                tokio::select! {
                    biased;
                    _ = tx.closed() => {
                        // 비 SSE 응답은 즉시 준비된 EOF까지 확인한다.
                        if matches!(stream.next().now_or_never(), Some(None))
                            && let Some(mut completion) = completion.take()
                        {
                            completion.accounting_cancel();
                            json_cache_usage(&mut completion, &response_headers, json_body.as_deref());
                            completion.finish(&success_outcome);
                        }
                        return;
                    }
                    next = stream.next() => next.map(|item| item.map_err(|_| stream_error())),
                }
            };
            let Some(chunk) = next else {
                if let Some(mut completion) = completion.take() {
                    // SSE requires a successful terminal chunk delivered through Receiver.
                    // A clean transport EOF is not proof that a provider turn completed.
                    if observer.sse {
                        completion.accounting_cancel();
                    }
                    json_cache_usage(&mut completion, &response_headers, json_body.as_deref());
                    completion.finish(&success_outcome);
                }
                return;
            };
            let chunk = match chunk {
                Ok(chunk) => chunk,
                Err(_) => {
                    if let Some(completion) = completion.take() {
                        completion.finish("upstream_stream_error");
                    }
                    let _ = tx
                        .send(Chunk {
                            bytes: Err(stream_error()),
                            terminal: None,
                        })
                        .await;
                    return;
                }
            };
            observer.feed(&chunk);
            // A dropped client or dropped terminal chunk records this state.
            observer.note(completion.as_mut());
            if let Some(body) = &mut json_body {
                if chunk.len() <= HOLD_LIMIT.saturating_sub(body.len()) {
                    body.extend_from_slice(&chunk);
                } else {
                    json_body = None;
                }
            }
            if let Some(record) = completion.as_mut()
                && let Some(usage) = observer
                    .decoder
                    .as_ref()
                    .and_then(|decoder| decoder.sink().cache_usage)
            {
                record.record.cache_usage = Some(usage);
            }
            if let Some(record) = completion.as_mut()
                && observer.category() == stream_observer::COMPLETED
            {
                record.observed_reply(observer.tool_calls());
            }
            if let Some(sink) = observer.decoder.as_ref().map(Decoder::sink)
                && sink.error_sequence != observed_error
            {
                observed_error = sink.error_sequence;
                if let (Some(runtime), Some(account), Some(event)) =
                    (&runtime, &account, &sink.error_event)
                {
                    let decision = crate::relay::outcome::classify(
                        provider,
                        StatusCode::OK,
                        &HeaderMap::new(),
                        event,
                        model.as_deref(),
                    );
                    if decision.kind == crate::relay::outcome::Kind::Quota {
                        runtime.invalidate_quota_rejection(account).await;
                    }
                    if decision.kind == crate::relay::outcome::Kind::Revoked
                        && let Some(failed) = &failed_access
                    {
                        let store = runtime.store.clone();
                        let account = account.clone();
                        let failed = failed.clone();
                        let written = crate::boxes::spawn_blocking(move || {
                            store.update_metadata_for_token(&account, &failed, |account| {
                                account.apply_health_signal(
                                    crate::accounts::HealthSignal::Revoked {
                                        reason: "token_revoked".into(),
                                    },
                                    chrono::Utc::now(),
                                );
                            })
                        })
                        .await;
                        if !matches!(written, Ok(Ok(_))) {
                            tracing::error!("Could not persist upstream health signal");
                        }
                    } else if let Some(signal) = decision.signal
                        && runtime.transition(account, signal).await.is_err()
                    {
                        tracing::error!("Could not persist upstream health signal");
                    }
                    if decision.kind == crate::relay::outcome::Kind::Quota {
                        runtime.observe_quota_reset(account, decision.quota_reset);
                        let _ = runtime
                            .pending_quota(account, notice_session.clone(), model.as_deref())
                            .await;
                    }
                }
            }
            let len = chunk.len() as u64;
            if let Some(record) = completion.as_mut()
                && let Some(code) = observer
                    .error_body
                    .as_ref()
                    .and_then(|body| crate::relay::hold::error_code(&response_headers, body))
                    .or_else(|| {
                        observer
                            .decoder
                            .as_ref()
                            .and_then(|d| d.sink().error_code.clone())
                    })
            {
                record.record.upstream_error_code = Some(code);
            }
            let terminal = if observer.terminal() {
                completion.take().map(|mut completion| {
                    if let Some(mut feedback) = completion.http_pace.take()
                        && let Some(tier) =
                            observer.decoder.as_ref().and_then(|d| d.sink().pace_tier)
                    {
                        feedback.report(tier);
                    }
                    if !observer.accounting_success() {
                        completion.accounting_cancel();
                    }
                    completion.record.bytes_out += len;
                    let outcome = if observer.failed() {
                        "upstream_error".to_owned()
                    } else {
                        success_outcome.clone()
                    };
                    (completion, outcome)
                })
            } else {
                None
            };
            if tx
                .send(Chunk {
                    bytes: Ok(chunk),
                    terminal,
                })
                .await
                .is_err()
            {
                // 실패한 send나 소비되지 않은 종료 청크는 Drop에서 client_drop으로 기록한다.
                return;
            }
            if let Some(completion) = completion.as_mut() {
                completion.record.bytes_out += len;
            }
        }
    });
    Body::from_stream(Receiver(rx))
}

fn json_cache_usage(completion: &mut Completion, headers: &HeaderMap, body: Option<&[u8]>) {
    if let Some(raw) = body
        && let Some(decoded) = crate::relay::hold::decoded_side(headers, raw)
        && let Ok(value) = serde_json::from_slice::<serde_json::Value>(&decoded)
    {
        observe_json(completion, &value);
        // JSON은 원래 관측하는 전체 본문이 끝났을 때만 확인한다. 접두부만으로는 부족하다.
        if let Some(mut feedback) = completion.http_pace.take() {
            feedback.report(completed_tier(&value, false));
        }
    }
}

/// A body that parsed as one JSON value was observed as a whole.
fn observe_json(completion: &mut Completion, value: &serde_json::Value) {
    if let Some(usage) = crate::observability::cache_usage(value) {
        completion.record.cache_usage = Some(usage);
    }
    completion.observed_reply(ReplyTools::of_body(value));
}

fn stream_error() -> io::Error {
    io::Error::other("Upstream response stream interrupted")
}

/// Ledger `stream_observer` categories (C12). Each names where observation of
/// an HTTP response stopped or succeeded. Never bytes or content.
pub(in crate::relay) mod stream_observer {
    /// A terminal event was parsed.
    pub const COMPLETED: &str = "completed";
    /// Decoding works but no terminal event was seen (yet).
    pub const NO_TERMINAL: &str = "no_terminal";
    /// The content type is neither SSE nor untyped, or the first body line of
    /// an untyped identity body is not an SSE field.
    pub const NOT_SSE: &str = "not_sse";
    /// Untyped identity body whose first line has not arrived yet.
    pub const SNIFF_PENDING: &str = "sniff_pending";
    /// Content type missing or `application/octet-stream` with a non-identity
    /// encoding. The first line cannot be checked without decoding.
    pub const UNTYPED_ENCODED: &str = "untyped_encoded";
    /// SSE with an unsupported or multi-step content encoding.
    pub const ENCODING_UNSUPPORTED: &str = "encoding_unsupported";
    /// The side decoder failed and was dropped.
    pub const DECODE_ERROR: &str = "decode_error";
    /// A zstd frame window exceeded the observer's 8 MiB limit.
    pub const ZSTD_WINDOW: &str = "zstd_window";
    /// An event exceeded the 64 KiB observation limit and no smaller terminal
    /// event was parsed.
    pub const EVENT_OVERSIZED: &str = "event_oversized";
}

struct Observer {
    sse: bool,
    decoder: Option<Decoder>,
    error_body: Option<Vec<u8>>,
    /// Untyped identity body bytes held until the first line decides SSE.
    sniff: Option<Vec<u8>>,
    /// First reason observation stopped, if it did.
    stopped: Option<&'static str>,
}

impl Observer {
    fn new(headers: &HeaderMap) -> Self {
        let media = sse_shape::media(headers);
        let sse = media == sse_shape::Media::Sse;
        let untyped = media == sse_shape::Media::Untyped;
        let encoding = sse_shape::effective_encoding(headers);
        let (decoder, sniff, stopped) = match (sse, untyped, encoding.as_deref()) {
            (true, _, Some(encoding)) => match Decoder::new(encoding) {
                Ok(decoder) => (Some(decoder), None, None),
                Err(_) => (None, None, Some(stream_observer::ENCODING_UNSUPPORTED)),
            },
            (true, _, None) => (None, None, Some(stream_observer::ENCODING_UNSUPPORTED)),
            (false, true, Some("identity")) => (None, Some(Vec::new()), None),
            (false, true, _) => (None, None, Some(stream_observer::UNTYPED_ENCODED)),
            (false, false, _) => (None, None, Some(stream_observer::NOT_SSE)),
        };
        Self {
            sse,
            decoder,
            error_body: None,
            sniff,
            stopped,
        }
    }

    fn feed(&mut self, bytes: &[u8]) {
        if let Some(body) = &mut self.error_body {
            if bytes.len() <= HOLD_LIMIT.saturating_sub(body.len()) {
                body.extend_from_slice(bytes);
            } else {
                self.error_body = None;
            }
        }
        if let Some(held) = &mut self.sniff {
            held.extend_from_slice(bytes);
            let verdict = sse_shape::sniff(held);
            if verdict == sse_shape::Sniff::Pending {
                return;
            }
            let held = self.sniff.take().unwrap_or_default();
            if verdict == sse_shape::Sniff::Sse {
                self.sse = true;
                let mut decoder = Decoder::Identity(EventSink::default());
                // Identity feeding cannot fail.
                let _ = decoder.feed(&held);
                self.decoder = Some(decoder);
            } else {
                self.stopped = Some(stream_observer::NOT_SSE);
            }
            return;
        }
        if let Some(decoder) = &mut self.decoder
            && let Err(error) = decoder.feed(bytes)
        {
            // libzstd reports ZSTD_error_frameParameter_windowTooLarge this way.
            let window = matches!(decoder, Decoder::Zstd(_))
                && error.to_string().contains("Frame requires too much memory");
            self.stopped.get_or_insert(if window {
                stream_observer::ZSTD_WINDOW
            } else {
                stream_observer::DECODE_ERROR
            });
            self.decoder = None;
        }
    }

    fn category(&self) -> &'static str {
        if let Some(stopped) = self.stopped {
            return stopped;
        }
        if self.sniff.is_some() {
            return stream_observer::SNIFF_PENDING;
        }
        let Some(sink) = self.decoder.as_ref().map(Decoder::sink) else {
            return stream_observer::NO_TERMINAL;
        };
        if sink.terminal && !sink.oversized_terminal {
            stream_observer::COMPLETED
        } else if sink.oversized_seen {
            stream_observer::EVENT_OVERSIZED
        } else {
            stream_observer::NO_TERMINAL
        }
    }

    /// Record the current category on a not-yet-finished ledger row.
    fn note(&self, completion: Option<&mut Completion>) {
        if let Some(completion) = completion {
            let category = self.category();
            if completion.record.stream_observer.as_deref() != Some(category) {
                completion.record.stream_observer = Some(category.into());
            }
        }
    }

    fn failed(&self) -> bool {
        self.decoder
            .as_ref()
            .is_some_and(|decoder| decoder.sink().failed)
    }

    fn terminal(&self) -> bool {
        self.decoder
            .as_ref()
            .is_some_and(|decoder| decoder.sink().terminal)
    }

    fn accounting_success(&self) -> bool {
        self.decoder.as_ref().is_some_and(|decoder| {
            let sink = decoder.sink();
            sink.terminal && !sink.failed && !sink.accounting_failed
        })
    }

    /// Known only for a reply that succeeded with every event parsed.
    fn tool_calls(&self) -> Option<u32> {
        let sink = self.decoder.as_ref()?.sink();
        self.accounting_success()
            .then(|| sink.tools.count())
            .flatten()
    }
}

#[derive(Default)]
struct EventSink {
    /// Leading UTF-8 BOM bytes matched so far; `None` once the stream start passed.
    bom: Option<usize>,
    started: bool,
    event: Vec<u8>,
    line_len: usize,
    after_cr: bool,
    oversized: bool,
    /// Sticky: some event exceeded HOLD_LIMIT.
    oversized_seen: bool,
    /// The terminal flag was first set by an oversized event.
    oversized_terminal: bool,
    terminal: bool,
    failed: bool,
    accounting_failed: bool,
    error_code: Option<String>,
    error_event: Option<Vec<u8>>,
    error_sequence: u64,
    cache_usage: Option<crate::observability::CacheUsage>,
    pace_tier: Option<&'static str>,
    tools: ReplyTools,
}

impl EventSink {
    fn classify(&mut self) {
        let terminal_before = self.terminal;
        // 큰 완료 이벤트도 접두부의 event 이름은 확인한다. JSON은 완전한 이벤트만 파싱한다.
        for line in self.event.split(|b| matches!(b, b'\r' | b'\n')) {
            if let Some(value) = line.strip_prefix(b"event:") {
                self.terminal |= terminal_kind(value.trim_ascii());
                self.failed |= value.trim_ascii() == b"response.failed";
                self.accounting_failed |= matches!(
                    value.trim_ascii(),
                    b"error"
                        | b"response.error"
                        | b"response.incomplete"
                        | b"response.cancelled"
                        | b"response.canceled"
                );
            }
        }
        // An unclassified event cannot prove accounting success at a later stop.
        self.accounting_failed |= self.oversized;
        if !self.oversized {
            let mut data = Vec::new();
            for line in self.event.split(|b| matches!(b, b'\r' | b'\n')) {
                if let Some(value) = line.strip_prefix(b"data:") {
                    if !data.is_empty() {
                        data.push(b'\n');
                    }
                    data.extend_from_slice(value.strip_prefix(b" ").unwrap_or(value));
                }
            }
            if let Ok(event) = serde_json::from_slice::<serde_json::Value>(&data) {
                self.accounting_failed |= !event.is_object()
                    || event.get("type").is_some_and(|kind| !kind.is_string())
                    || !event["error"].is_null()
                    || !event["response"]["error"].is_null()
                    || matches!(
                        event["type"].as_str(),
                        Some(
                            "error"
                                | "response.error"
                                | "response.failed"
                                | "response.incomplete"
                                | "response.cancelled"
                                | "response.canceled"
                        )
                    )
                    || matches!(
                        event["response"]["status"].as_str(),
                        Some("failed" | "incomplete" | "cancelled" | "canceled")
                    );
                if matches!(
                    event.get("type").and_then(serde_json::Value::as_str),
                    Some("message_start" | "response.created")
                ) {
                    self.cache_usage = None;
                }
                if let Some(usage) = crate::observability::cache_usage(&event) {
                    crate::observability::merge_cache_usage(&mut self.cache_usage, usage);
                }
                self.tools.event(&event);
                if let Some(kind) = event.get("type").and_then(serde_json::Value::as_str) {
                    // 같은 청크에 [DONE]까지 와도 첫 완료 이벤트의 판정은 바뀌지 않는다.
                    if !terminal_before
                        && !self.failed
                        && !self.accounting_failed
                        && matches!(kind, "response.completed" | "response.done")
                    {
                        self.pace_tier = Some(completed_tier(
                            &event["response"],
                            kind == "response.completed",
                        ));
                    }
                    self.terminal |= terminal_kind(kind.as_bytes());
                    self.failed |= kind == "response.failed";
                }
                if (self.failed
                    || event.get("error").is_some()
                    || event.get("type").and_then(serde_json::Value::as_str) == Some("error"))
                    && let Some(code) = crate::observability::safe_error_code(&event)
                {
                    self.error_code = Some(code);
                }
                if event.get("error").is_some() || event["type"] == "response.failed" {
                    self.error_event = Some(data);
                    self.error_sequence = self.error_sequence.saturating_add(1);
                }
            } else if self
                .event
                .split(|b| matches!(b, b'\r' | b'\n'))
                .any(|line| line == b"data" || line.starts_with(b"data:"))
            {
                self.accounting_failed = true;
            }
        }
        if self.oversized {
            self.oversized_seen = true;
            self.oversized_terminal |= self.terminal && !terminal_before;
        }
        self.event.clear();
        self.oversized = false;
    }
}

fn terminal_kind(kind: &[u8]) -> bool {
    matches!(
        kind,
        b"response.completed" | b"response.done" | b"response.failed" | b"message_stop"
    )
}

impl EventSink {
    /// WHATWG SSE: one UTF-8 BOM at the very start of the stream is ignored.
    /// A partial match that turns out not to be a BOM is replayed as data.
    fn write_byte(&mut self, byte: u8) {
        if !self.started {
            let matched = self.bom.unwrap_or(0);
            if sse_shape::BOM[matched] == byte {
                if matched + 1 == sse_shape::BOM.len() {
                    self.started = true;
                    self.bom = None;
                } else {
                    self.bom = Some(matched + 1);
                }
                return;
            }
            self.started = true;
            self.bom = None;
            for &replay in &sse_shape::BOM[..matched] {
                self.scan_byte(replay);
            }
        }
        self.scan_byte(byte);
    }

    fn scan_byte(&mut self, byte: u8) {
        if self.after_cr && byte == b'\n' {
            self.after_cr = false;
            return;
        }
        self.after_cr = byte == b'\r';
        if self.event.len() < HOLD_LIMIT {
            self.event.push(byte);
        } else {
            self.oversized = true;
        }
        if matches!(byte, b'\r' | b'\n') {
            if self.line_len == 0 {
                self.classify();
            }
            self.line_len = 0;
        } else {
            self.line_len = self.line_len.saturating_add(1);
        }
    }
}

impl Write for EventSink {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        for &byte in bytes {
            self.write_byte(byte);
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

// 압축 출력은 이벤트 scanner로 바로 보내며 전체 스트림을 누적하지 않는다.
enum Decoder {
    Identity(EventSink),
    Gzip(flate2::write::MultiGzDecoder<EventSink>),
    DeflateHeader(Vec<u8>),
    Zlib(flate2::write::ZlibDecoder<EventSink>),
    RawDeflate(flate2::write::DeflateDecoder<EventSink>),
    Brotli {
        decoder: Box<brotli::DecompressorWriter<EventSink>>,
        checked: bool,
    },
    Zstd(zstd::stream::write::Decoder<'static, EventSink>),
}

impl Decoder {
    fn new(encoding: &str) -> io::Result<Self> {
        let sink = EventSink::default();
        Ok(match encoding.to_ascii_lowercase().as_str() {
            "identity" => Self::Identity(sink),
            "gzip" => Self::Gzip(flate2::write::MultiGzDecoder::new(sink)),
            "deflate" => Self::DeflateHeader(Vec::with_capacity(2)),
            "br" => Self::Brotli {
                decoder: Box::new(brotli::DecompressorWriter::new(sink, 4096)),
                checked: false,
            },
            "zstd" => {
                let mut decoder = zstd::stream::write::Decoder::new(sink)?;
                decoder.window_log_max(23)?;
                Self::Zstd(decoder)
            }
            _ => return Err(io::Error::other("Unsupported side encoding")),
        })
    }

    fn feed(&mut self, mut bytes: &[u8]) -> io::Result<()> {
        if let Self::Brotli { checked, .. } = self
            && !*checked
            && let Some(first) = bytes.first()
        {
            // large-window 확장은 할당 전에 거부한다.
            if first & 0x7f == 0x11 {
                return Err(io::Error::other("Unsupported Brotli window"));
            }
            *checked = true;
        }
        if let Self::DeflateHeader(header) = self {
            let take = bytes.len().min(2 - header.len());
            header.extend_from_slice(&bytes[..take]);
            bytes = &bytes[take..];
            if header.len() < 2 {
                return Ok(());
            }
            let initial = [header[0], header[1]];
            let zlib = initial[0] & 15 == 8
                && initial[0] >> 4 <= 7
                && u16::from_be_bytes(initial) % 31 == 0;
            *self = if zlib {
                Self::Zlib(flate2::write::ZlibDecoder::new(EventSink::default()))
            } else {
                Self::RawDeflate(flate2::write::DeflateDecoder::new(EventSink::default()))
            };
            self.feed(&initial)?;
        }
        let writer: &mut dyn Write = match self {
            Self::Identity(sink) => sink,
            Self::Gzip(decoder) => decoder,
            Self::Zlib(decoder) => decoder,
            Self::RawDeflate(decoder) => decoder,
            Self::Brotli { decoder, .. } => decoder.as_mut(),
            Self::Zstd(decoder) => decoder,
            Self::DeflateHeader(_) => unreachable!(),
        };
        writer.write_all(bytes)?;
        writer.flush()
    }

    fn sink(&self) -> &EventSink {
        match self {
            Self::Identity(sink) => sink,
            Self::Gzip(decoder) => decoder.get_ref(),
            Self::Zlib(decoder) => decoder.get_ref(),
            Self::RawDeflate(decoder) => decoder.get_ref(),
            Self::Brotli { decoder, .. } => decoder.get_ref(),
            Self::Zstd(decoder) => decoder.get_ref(),
            Self::DeflateHeader(_) => {
                static EMPTY: EventSink = EventSink {
                    bom: None,
                    started: false,
                    event: Vec::new(),
                    line_len: 0,
                    after_cr: false,
                    oversized: false,
                    oversized_seen: false,
                    oversized_terminal: false,
                    terminal: false,
                    failed: false,
                    accounting_failed: false,
                    error_code: None,
                    error_event: None,
                    error_sequence: 0,
                    cache_usage: None,
                    pace_tier: None,
                    tools: ReplyTools::new(),
                };
                &EMPTY
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn accounting_requires_successful_terminal_without_prior_stream_error() {
        let mut headers = HeaderMap::new();
        headers.insert("content-type", "text/event-stream".parse().unwrap());
        for (stream, success) in [
            ("data: {\"type\":\"message_start\"}\n\n", false),
            ("data: {\"type\":\"message_stop\"}\n\n", true),
            (
                "data: {\"type\":\"response.completed\",\"error\":null,\"response\":{\"status\":\"completed\",\"error\":null}}\n\n",
                true,
            ),
            (
                "data: {\"type\":\"response.completed\",\"response\":{\"error\":{\"code\":\"server_error\"}}}\n\n",
                false,
            ),
            (
                "event: error\ndata: {\"type\":\"error\"}\n\ndata: {\"type\":\"message_stop\"}\n\n",
                false,
            ),
            (
                "data: {\"type\":\"response.completed\",\"response\":{\"status\":\"incomplete\"}}\n\n",
                false,
            ),
        ] {
            let mut observer = Observer::new(&headers);
            observer.feed(stream.as_bytes());
            assert_eq!(observer.accounting_success(), success, "{stream}");
        }
    }

    #[test]
    fn accounting_event_limit_is_conservative_across_chunks() {
        let mut headers = HeaderMap::new();
        headers.insert("content-type", "text/event-stream".parse().unwrap());
        for len in [HOLD_LIMIT - 1, HOLD_LIMIT, HOLD_LIMIT + 1] {
            let mut event = b"data: {\"type\":\"message_delta\",\"padding\":\"".to_vec();
            let suffix = b"\"}\n\n";
            event.resize(len - suffix.len(), b'x');
            event.extend_from_slice(suffix);
            assert_eq!(event.len(), len);
            for chunk_size in [1, 257, HOLD_LIMIT + 1] {
                let mut observer = Observer::new(&headers);
                observer.feed(b"data: {\"type\":\"message_start\"}\n\n");
                for chunk in event.chunks(chunk_size) {
                    observer.feed(chunk);
                }
                observer.feed(b"data: {\"type\":\"message_stop\"}\n\n");
                assert!(observer.terminal());
                assert!(!observer.failed());
                assert_eq!(
                    observer.accounting_success(),
                    len <= HOLD_LIMIT,
                    "event length {len}, chunk size {chunk_size}"
                );
            }
        }
    }

    #[test]
    fn accounting_malformed_data_stays_unknown_after_new_start_and_stop() {
        let mut headers = HeaderMap::new();
        headers.insert("content-type", "text/event-stream".parse().unwrap());
        for malformed in [
            b"data: {\"type\":\"error\"\n\n".as_slice(),
            b"data: not-json\n\n",
            b"data:\n\n",
            b"data\n\n",
            b"data: null\n\n",
            b"data: []\n\n",
            b"data: {\"type\":0}\n\n",
        ] {
            let mut observer = Observer::new(&headers);
            observer.feed(b"data: {\"type\":\"message_start\"}\n\n");
            observer.feed(malformed);
            observer.feed(
                b"data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":10,\"cache_creation_input_tokens\":0}}}\n\n",
            );
            observer.feed(b"data: {\"type\":\"message_stop\"}\n\n");
            assert!(observer.terminal());
            assert!(!observer.failed());
            assert!(!observer.accounting_success(), "{malformed:?}");
        }
    }

    #[test]
    fn accounting_comment_and_empty_frames_do_not_taint_success() {
        let mut headers = HeaderMap::new();
        headers.insert("content-type", "text/event-stream".parse().unwrap());
        let mut observer = Observer::new(&headers);
        observer.feed(b": keepalive\n\n\nevent: ping\n\n");
        observer.feed(b"data: {\"type\":\"message_stop\"}\n\n");
        assert!(observer.terminal());
        assert!(!observer.failed());
        assert!(observer.accounting_success());
    }

    #[test]
    fn untyped_first_line_sniff_edge_cases() {
        let completed = b"data: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":7,\"input_tokens_details\":{\"cached_tokens\":3}}}}\n\n";
        let mut long_first = b"data: {\"type\":\"response.created\",\"pad\":\"".to_vec();
        long_first.resize(sse_shape::SNIFF_LIMIT + 200, b'x');
        long_first.extend_from_slice(b"\"}\n\n");
        long_first.extend_from_slice(completed);
        let crlf = String::from_utf8_lossy(completed).replace('\n', "\r\n");
        let cases: [(&str, Vec<u8>, usize, &str); 8] = [
            (
                "byte-by-byte",
                completed.to_vec(),
                1,
                stream_observer::COMPLETED,
            ),
            ("crlf", crlf.into_bytes(), 3, stream_observer::COMPLETED),
            (
                "leading-blank-lines",
                [b"\n\n".as_slice(), completed].concat(),
                1,
                stream_observer::COMPLETED,
            ),
            (
                "comment-first",
                [b": keepalive\n\n".as_slice(), completed].concat(),
                2,
                stream_observer::COMPLETED,
            ),
            (
                "first-line-over-limit",
                long_first,
                97,
                stream_observer::COMPLETED,
            ),
            (
                "json-object",
                b"{\"error\":{}}".to_vec(),
                1,
                stream_observer::NOT_SSE,
            ),
            // A BOM at the very start of the stream is ignored (WHATWG SSE).
            (
                "bom",
                [sse_shape::BOM, completed].concat(),
                1,
                stream_observer::COMPLETED,
            ),
            (
                "bom-split",
                [sse_shape::BOM, completed].concat(),
                2,
                stream_observer::COMPLETED,
            ),
        ];
        for (label, body, chunk, expected) in cases {
            let mut observer = Observer::new(&HeaderMap::new());
            for (index, piece) in body.chunks(chunk).enumerate() {
                observer.feed(piece);
                if label == "json-object" && index == 0 {
                    // `{` cannot start an SSE field: decided on the first byte.
                    assert_eq!(observer.category(), stream_observer::NOT_SSE);
                }
            }
            assert_eq!(observer.category(), expected, "{label}");
            if expected == stream_observer::COMPLETED {
                let usage = observer.decoder.as_ref().unwrap().sink().cache_usage;
                assert_eq!(usage.and_then(|u| u.cached_tokens), Some(3), "{label}");
            }
        }
        // A typed SSE stream also ignores one leading BOM.
        let mut headers = HeaderMap::new();
        headers.insert("content-type", "text/event-stream".parse().unwrap());
        let mut observer = Observer::new(&headers);
        observer.feed(&[sse_shape::BOM, completed].concat());
        assert_eq!(observer.category(), stream_observer::COMPLETED);
    }

    #[test]
    fn claude_split_sse_usage_merges_and_new_message_resets() {
        let mut sink = EventSink::default();
        sink.write_all(b"data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":10,\"cache_read_input_tokens\":100,\"cache_creation_input_tokens\":20}}}\n\n").unwrap();
        sink.write_all(b"data: {\"type\":\"message_delta\",\"usage\":{\"input_tokens\":12,\"output_tokens\":1}}\n\n").unwrap();
        sink.write_all(b"data: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":2}}\n\n")
            .unwrap();
        let usage = sink.cache_usage.unwrap();
        assert_eq!(
            (
                usage.input_tokens,
                usage.cached_tokens,
                usage.cache_creation_input_tokens
            ),
            (Some(12), Some(100), Some(20))
        );
        assert_eq!(
            crate::observability::reread_accounting::uncached(
                crate::accounts::Provider::Claude,
                usage
            ),
            Some(32)
        );
        sink.write_all(
            b"data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":30}}}\n\n",
        )
        .unwrap();
        let next = sink.cache_usage.unwrap();
        assert_eq!(next.input_tokens, Some(30));
        assert_eq!(next.cached_tokens, None);
        assert_eq!(next.cache_creation_input_tokens, None);
    }

    #[test]
    fn sse_input_only_usage_is_preserved_as_unknown_uncached() {
        let mut sink = EventSink::default();
        sink.write_all(b"data: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":123}}}\n\n").unwrap();
        let usage = sink.cache_usage.unwrap();
        assert_eq!(usage.input_tokens, Some(123));
        assert_eq!(
            crate::observability::reread_accounting::uncached(
                crate::accounts::Provider::Codex,
                usage
            ),
            None
        );
    }
    use crate::{
        accounts::Provider,
        observability::Observability,
        relay::hold::{CommitDecision, RawStream},
    };
    use axum::http::Method;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    use std::time::Duration;

    struct Fixture {
        dir: tempfile::TempDir,
        obs: Arc<Observability>,
    }

    impl Fixture {
        fn new() -> Self {
            let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .parent()
                .unwrap()
                .parent()
                .unwrap()
                .join(".sandbox/a1");
            std::fs::create_dir_all(&root).unwrap();
            let dir = qb_testkit::fixture::tempdir_in(root).unwrap();
            let obs = Arc::new(Observability::new(dir.path(), None).unwrap());
            Self { dir, obs }
        }

        fn body(&self, stream: RawStream, headers: &HeaderMap, outcome: &str) -> Body {
            self.body_with_status(stream, headers, outcome, StatusCode::OK)
        }

        fn body_with_status(
            &self,
            stream: RawStream,
            headers: &HeaderMap,
            outcome: &str,
            status: StatusCode,
        ) -> Body {
            body(
                Completion::new(
                    self.obs.clone(),
                    &Method::POST,
                    "/v1/responses",
                    Provider::Codex,
                    &HeaderMap::new(),
                ),
                HeldResponse {
                    prefix: Bytes::new(),
                    remainder: None,
                    stream,
                    terminal: None,
                    decision: CommitDecision::NormalData,
                    complete: false,
                },
                status,
                headers,
                outcome,
            )
        }

        fn row(&self) -> Option<serde_json::Value> {
            self.obs.flush().unwrap();
            std::fs::read_dir(self.dir.path().join("ledger"))
                .unwrap()
                .filter_map(Result::ok)
                .find_map(|entry| {
                    let text = std::fs::read_to_string(entry.path()).unwrap();
                    text.lines()
                        .next()
                        .map(|line| serde_json::from_str(line).unwrap())
                })
        }

        async fn outcome(&self) -> String {
            tokio::time::timeout(Duration::from_secs(2), async {
                loop {
                    if let Some(row) = self.row() {
                        return row["outcome"].as_str().unwrap().to_owned();
                    }
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
            })
            .await
            .unwrap()
        }
    }

    fn sse(encoding: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(
            "content-type",
            "text/event-stream; charset=utf-8".parse().unwrap(),
        );
        headers.insert("content-encoding", encoding.parse().unwrap());
        headers
    }

    fn compress(bytes: &[u8], encoding: &str) -> Vec<u8> {
        match encoding {
            "identity" => bytes.to_vec(),
            "gzip" => {
                let mut writer =
                    flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
                writer.write_all(bytes).unwrap();
                writer.finish().unwrap()
            }
            "deflate" => {
                let mut writer =
                    flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
                writer.write_all(bytes).unwrap();
                writer.finish().unwrap()
            }
            "raw-deflate" => {
                let mut writer =
                    flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::fast());
                writer.write_all(bytes).unwrap();
                writer.finish().unwrap()
            }
            "zstd" => zstd::stream::encode_all(bytes, 1).unwrap(),
            "br" => {
                let mut output = Vec::new();
                {
                    let mut writer = brotli::CompressorWriter::new(&mut output, 4096, 3, 22);
                    writer.write_all(bytes).unwrap();
                }
                output
            }
            _ => unreachable!(),
        }
    }

    #[tokio::test]
    async fn pace_http_feedback_uses_only_the_completed_response_and_preserves_wire() {
        let base = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.work/pace-tests");
        std::fs::create_dir_all(&base).unwrap();
        let dir = qb_testkit::fixture::tempdir_in(base).unwrap();
        let obs = Arc::new(Observability::new(dir.path(), None).unwrap());
        for (media, encoding, text, expected) in [
            (
                "text/event-stream",
                "identity",
                concat!(
                    "data: {\"type\":\"response.created\",\"response\":{\"service_tier\":\"priority\"}}\n\n",
                    "data: {\"type\":\"response.completed\",\"response\":{\"service_tier\":\"default\"}}\n\n",
                    "data: [DONE]\n\n"
                ),
                "default",
            ),
            (
                "text/event-stream",
                "zstd",
                "data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\",\"service_tier\":\"priority\"}}\n\n",
                "priority",
            ),
            (
                "text/event-stream",
                "identity",
                "data: {\"type\":\"response.completed\",\"response\":{\"status\":\"incomplete\",\"service_tier\":\"priority\"}}\n\n",
                "unknown",
            ),
            (
                "text/event-stream",
                "identity",
                "data: {\"type\":\"response.created\",\"response\":{\"service_tier\":\"priority\"}}\n\n",
                "unknown",
            ),
            (
                "application/json",
                "identity",
                r#"{"status":"completed","service_tier":"priority"}"#,
                "priority",
            ),
            (
                "application/json",
                "gzip",
                r#"{"status":"completed","service_tier":"default"}"#,
                "default",
            ),
            (
                "application/json",
                "identity",
                r#"{"status":"completed"}"#,
                "unknown",
            ),
            (
                "application/json",
                "identity",
                r#"{"status":"completed","service_tier":"priority"}!"#,
                "unknown",
            ),
        ] {
            let mut headers = HeaderMap::new();
            headers.insert("content-type", media.parse().unwrap());
            headers.insert("content-encoding", encoding.parse().unwrap());
            let wire = Bytes::from(compress(text.as_bytes(), encoding));
            let cut = wire.len() - 1;
            let held = HeldResponse {
                prefix: wire.slice(..cut),
                remainder: None,
                stream: Box::pin(futures_util::stream::iter([Ok(wire.slice(cut..))])),
                terminal: None,
                decision: CommitDecision::NormalData,
                complete: false,
            };
            let (send, receive) = tokio::sync::oneshot::channel();
            let mut completion = Completion::new(
                obs.clone(),
                &Method::POST,
                "/v1/responses",
                Provider::Codex,
                &HeaderMap::new(),
            );
            completion.http_pace = Some(PaceFeedback::new(move |tier| send.send(tier).unwrap()));
            let output = body(completion, held, StatusCode::OK, &headers, "ok");
            assert_eq!(
                axum::body::to_bytes(output, HOLD_LIMIT).await.unwrap(),
                wire
            );
            assert_eq!(
                receive.await.unwrap(),
                expected,
                "{media} {encoding} {text}"
            );
        }
    }

    #[test]
    fn failed_event_observes_only_bounded_safe_error_identifier() {
        for (error, expected) in [
            (
                serde_json::json!({"code":"usage_limit_reached","message":"never-record"}),
                Some("usage_limit_reached"),
            ),
            (
                serde_json::json!({"type":"server_error"}),
                Some("server_error"),
            ),
            (serde_json::json!({"code":"private message"}), None),
            (serde_json::json!({"code":"sk-synthetic-token"}), None),
            (serde_json::json!({"code":"x".repeat(101)}), None),
        ] {
            let mut observer = Observer::new(&sse("identity"));
            observer.feed(
                format!(
                    "data: {}\n\n",
                    serde_json::json!({"type":"response.failed","response":{"error":error}})
                )
                .as_bytes(),
            );
            assert!(observer.terminal() && observer.failed());
            assert_eq!(
                observer
                    .decoder
                    .as_ref()
                    .unwrap()
                    .sink()
                    .error_code
                    .as_deref(),
                expected
            );
        }
    }

    #[tokio::test]
    async fn failed_terminal_records_safe_error_code_before_client_close() {
        let fixture = Fixture::new();
        let chunk = Bytes::from_static(b"data: {\"type\":\"response.failed\",\"response\":{\"error\":{\"code\":\"server_error\",\"message\":\"never-record\"}}}\n\n");
        let upstream =
            futures_util::stream::iter([Ok(chunk.clone())]).chain(futures_util::stream::pending());
        let mut stream = fixture
            .body(Box::pin(upstream), &sse("identity"), "ok")
            .into_data_stream();
        assert_eq!(stream.next().await.unwrap().unwrap(), chunk);
        drop(stream);
        assert_eq!(fixture.outcome().await, "upstream_error");
        assert_eq!(
            fixture.row().unwrap()["upstream_error_code"],
            "server_error"
        );
    }

    #[tokio::test]
    async fn split_non_success_json_records_error_code_and_preserves_wire_bytes() {
        let fixture = Fixture::new();
        let raw = br#"{"error":{"type":"invalid_request_error","message":"never-record"}}"#;
        let chunks = raw
            .chunks(3)
            .map(|chunk| Ok(Bytes::copy_from_slice(chunk)))
            .collect::<Vec<_>>();
        let mut stream = fixture
            .body_with_status(
                Box::pin(futures_util::stream::iter(chunks)),
                &HeaderMap::new(),
                "upstream_status_error",
                StatusCode::BAD_REQUEST,
            )
            .into_data_stream();
        let mut received = Vec::new();
        while let Some(chunk) = stream.next().await {
            received.extend_from_slice(&chunk.unwrap());
        }
        assert_eq!(received, raw);
        assert_eq!(
            fixture.row().unwrap()["upstream_error_code"],
            "invalid_request_error"
        );
    }

    #[tokio::test]
    async fn terminal_not_sent_to_closed_client_remains_client_drop() {
        let fixture = Fixture::new();
        let upstream = futures_util::stream::iter([Ok(Bytes::from_static(
            b"event: response.done\ndata: {}\n\n",
        ))]);
        drop(fixture.body(Box::pin(upstream), &sse("identity"), "ok"));
        assert_eq!(fixture.outcome().await, "client_drop");
    }

    #[tokio::test]
    async fn queued_terminal_in_unpolled_body_drop_records_client_drop() {
        for kind in [
            "response.completed",
            "response.done",
            "response.failed",
            "message_stop",
        ] {
            let fixture = Fixture::new();
            let (queued, ready) = tokio::sync::oneshot::channel();
            let upstream = async_stream::stream! {
                yield Ok(Bytes::from(format!("data: {{\"type\":\"{kind}\"}}\n\n")));
                // 다음 upstream poll은 종료 청크가 채널에 들어간 뒤에만 실행된다.
                queued.send(()).unwrap();
                std::future::pending::<()>().await;
            };
            let body = fixture.body(Box::pin(upstream), &sse("identity"), "ok");
            tokio::time::timeout(Duration::from_secs(2), ready)
                .await
                .unwrap()
                .unwrap();
            assert!(fixture.row().is_none(), "{kind}");
            drop(body);
            assert_eq!(fixture.outcome().await, "client_drop", "{kind}");
        }
    }

    #[tokio::test]
    async fn later_stream_error_does_not_replace_terminal_outcome() {
        let fixture = Fixture::new();
        let error = reqwest::Client::new()
            .get("http://[synthetic-invalid")
            .build()
            .unwrap_err();
        let upstream = futures_util::stream::iter([
            Ok(Bytes::from_static(
                b"event: response.completed\ndata: {}\n\n",
            )),
            Err(error),
        ]);
        let mut stream = fixture
            .body(Box::pin(upstream), &sse("identity"), "ok")
            .into_data_stream();
        stream.next().await.unwrap().unwrap();
        assert!(stream.next().await.unwrap().is_err());
        assert_eq!(fixture.outcome().await, "ok");
    }

    #[tokio::test]
    async fn oversized_named_terminal_event_finishes_without_eof() {
        let fixture = Fixture::new();
        let mut event = b"event: response.completed\ndata: ".to_vec();
        event.extend(std::iter::repeat_n(b'x', HOLD_LIMIT * 2));
        event.extend_from_slice(b"\n\n");
        let raw = Bytes::from(event);
        let first = raw.clone();
        let stream = async_stream::stream! {
            yield Ok(first);
            tokio::time::sleep(Duration::from_millis(10)).await;
        };
        let mut body = fixture
            .body(Box::pin(stream), &sse("identity"), "ok")
            .into_data_stream();
        assert_eq!(body.next().await.unwrap().unwrap(), raw);
        drop(body);
        assert_eq!(fixture.outcome().await, "ok");
    }

    #[tokio::test]
    async fn last_terminal_chunk_then_drop_records_completion_without_another_body_poll() {
        for kind in [
            "response.completed",
            "response.done",
            "message_stop",
            "response.failed",
        ] {
            for encoding in ["identity", "gzip", "deflate", "raw-deflate", "br", "zstd"] {
                let fixture = Fixture::new();
                let raw = Bytes::from(compress(
                    format!("data: {{\"type\":\"{kind}\"}}\n\n").as_bytes(),
                    encoding,
                ));
                let headers = sse(if encoding == "raw-deflate" {
                    "deflate"
                } else {
                    encoding
                });
                let upstream = futures_util::stream::iter([Ok(raw.clone())])
                    .chain(futures_util::stream::pending());
                let mut stream = fixture
                    .body(Box::pin(upstream), &headers, "ok")
                    .into_data_stream();
                assert_eq!(stream.next().await.unwrap().unwrap(), raw);
                drop(stream);
                assert_eq!(
                    fixture.outcome().await,
                    if kind == "response.failed" {
                        "upstream_error"
                    } else {
                        "ok"
                    },
                    "{kind}/{encoding}"
                );
            }
        }
        let fixture = Fixture::new();
        let upstream = futures_util::stream::iter([Ok(Bytes::from_static(b"plain response"))]);
        let mut stream = fixture
            .body(Box::pin(upstream), &HeaderMap::new(), "ok")
            .into_data_stream();
        stream.next().await.unwrap().unwrap();
        drop(stream);
        assert_eq!(fixture.outcome().await, "ok");
    }

    struct TrackedStream {
        inner: RawStream,
        dropped: Arc<AtomicBool>,
    }

    impl Stream for TrackedStream {
        type Item = Result<Bytes, reqwest::Error>;
        fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
            self.inner.as_mut().poll_next(cx)
        }
    }
    impl Drop for TrackedStream {
        fn drop(&mut self) {
            self.dropped.store(true, Ordering::SeqCst);
        }
    }

    #[tokio::test]
    async fn client_close_immediately_after_chunk_cancels_stalled_upstream() {
        for terminal in [false, true] {
            let fixture = Fixture::new();
            let chunk = Bytes::from_static(if terminal {
                b"event: response.done\ndata: {}\n\n"
            } else {
                b"data: {}\n\n"
            });
            let dropped = Arc::new(AtomicBool::new(false));
            let inner = futures_util::stream::iter([Ok(chunk.clone())])
                .chain(futures_util::stream::pending());
            let upstream = TrackedStream {
                inner: Box::pin(inner),
                dropped: dropped.clone(),
            };
            let mut stream = fixture
                .body(Box::pin(upstream), &sse("identity"), "ok")
                .into_data_stream();
            assert_eq!(stream.next().await.unwrap().unwrap(), chunk);
            drop(stream);
            assert_eq!(
                fixture.outcome().await,
                if terminal { "ok" } else { "client_drop" }
            );
            tokio::time::timeout(Duration::from_secs(2), async {
                while !dropped.load(Ordering::SeqCst) {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
        }
    }

    #[tokio::test]
    async fn terminal_finishes_ledger_while_upstream_stalls_without_eof() {
        let fixture = Fixture::new();
        let upstream = async_stream::stream! {
            yield Ok(Bytes::from_static(b"event: message_stop\ndata: {}\n\n"));
            std::future::pending::<()>().await;
        };
        let mut stream = fixture
            .body(Box::pin(upstream), &sse("identity"), "ok")
            .into_data_stream();
        stream.next().await.unwrap().unwrap();
        assert_eq!(fixture.outcome().await, "ok");
        drop(stream);
    }

    #[tokio::test]
    async fn compressed_full_stream_scanner_is_bounded_and_raw_bytes_are_unchanged() {
        // 64 KiB를 넘는 전체 스트림과 단일 과대 이벤트 뒤에도 terminal을 찾는다.
        let mut events = b"data: ".to_vec();
        events.extend(vec![b'x'; HOLD_LIMIT + 100]);
        events.extend_from_slice(b"\r\n\r\n");
        for _ in 0..10_000 {
            events.extend_from_slice(b": ping\r\n\r\n");
        }
        events.extend_from_slice(b"event: response.completed\r\ndata: {}\r\n\r\n");
        for encoding in ["identity", "gzip", "deflate", "raw-deflate", "br", "zstd"] {
            let raw = compress(&events, encoding);
            let headers = sse(if encoding == "raw-deflate" {
                "deflate"
            } else {
                encoding
            });
            let mut observer = Observer::new(&headers);
            for byte in &raw {
                observer.feed(std::slice::from_ref(byte));
                assert!(observer.decoder.as_ref().unwrap().sink().event.len() <= HOLD_LIMIT);
            }
            assert!(observer.terminal(), "{encoding}");
            let fixture = Fixture::new();
            let chunks: Vec<_> = raw
                .chunks(7)
                .map(|bytes| Ok(Bytes::copy_from_slice(bytes)))
                .collect();
            let mut stream = fixture
                .body(Box::pin(futures_util::stream::iter(chunks)), &headers, "ok")
                .into_data_stream();
            let mut received = Vec::new();
            while received.len() < raw.len() {
                received.extend_from_slice(&stream.next().await.unwrap().unwrap());
            }
            drop(stream);
            assert_eq!(received, raw, "{encoding}");
            assert_eq!(fixture.outcome().await, "ok", "{encoding}");
        }
    }

    #[tokio::test]
    async fn split_and_compressed_json_cache_usage_is_numeric_and_wire_verbatim() {
        let payload = br#"{"usage":{"input_tokens":100,"input_tokens_details":{"cached_tokens":80}},"private":"conversation-secret"}"#;
        for encoding in ["identity", "gzip", "zstd"] {
            let raw = compress(payload, encoding);
            let fixture = Fixture::new();
            let mut headers = HeaderMap::new();
            headers.insert("content-type", "application/json".parse().unwrap());
            headers.insert("content-encoding", encoding.parse().unwrap());
            let chunks: Vec<_> = raw
                .chunks(7)
                .map(|chunk| Ok(Bytes::copy_from_slice(chunk)))
                .collect();
            let received = axum::body::to_bytes(
                fixture.body(Box::pin(futures_util::stream::iter(chunks)), &headers, "ok"),
                usize::MAX,
            )
            .await
            .unwrap();
            assert_eq!(received.as_ref(), raw, "{encoding}");
            let row = fixture.row().unwrap();
            assert_eq!(row["cache_usage"]["cached_tokens"], 80);
            assert!(!row.to_string().contains("conversation-secret"));
        }
    }

    #[tokio::test]
    async fn eof_records_ledger_before_body_eof_and_preserves_first_error_outcome() {
        for outcome in ["ok", "first_event_error", "upstream_status_error"] {
            let fixture = Fixture::new();
            let upstream = futures_util::stream::iter([Ok(Bytes::from_static(b"data: {}\n\n"))]);
            let mut stream = fixture
                .body(Box::pin(upstream), &sse("identity"), outcome)
                .into_data_stream();
            while stream.next().await.is_some() {}
            assert_eq!(fixture.row().unwrap()["outcome"], outcome);
        }
    }

    #[tokio::test]
    async fn unpolled_body_drop_cancels_pending_upstream() {
        let fixture = Fixture::new();
        let dropped = Arc::new(AtomicBool::new(false));
        let upstream = TrackedStream {
            inner: Box::pin(futures_util::stream::pending()),
            dropped: dropped.clone(),
        };
        drop(fixture.body(Box::pin(upstream), &sse("identity"), "ok"));
        assert_eq!(fixture.outcome().await, "client_drop");
        assert!(dropped.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn producer_backpressure_bounds_upstream_reads() {
        let fixture = Fixture::new();
        let polls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let seen = polls.clone();
        let upstream = futures_util::stream::poll_fn(move |_| {
            seen.fetch_add(1, Ordering::SeqCst);
            Poll::Ready(Some(Ok(Bytes::from_static(b"data: {}\n\n"))))
        });
        let body = fixture.body(Box::pin(upstream), &sse("identity"), "ok");
        tokio::time::sleep(Duration::from_millis(10)).await;
        // 채널의 한 조각과 send 대기 중인 한 조각까지만 upstream에서 읽는다.
        assert_eq!(polls.load(Ordering::SeqCst), 2);
        drop(body);
        assert_eq!(fixture.outcome().await, "client_drop");
        assert_eq!(polls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn post_commit_errors_are_sanitized_and_recorded_before_body_eof() {
        let fixture = Fixture::new();
        let error = reqwest::Client::new()
            .get("http://[private-upstream-secret")
            .build()
            .unwrap_err();
        let upstream = futures_util::stream::iter([
            Ok(Bytes::from_static(b"data: {}\n\n")),
            Ok(Bytes::from_static(b"data: {\"type\":\"error\",\"error\":{\"code\":\"server_error\",\"message\":\"never-record\"}}\n\n")),
            Err(error),
        ]);
        let mut stream = fixture
            .body(Box::pin(upstream), &sse("identity"), "ok")
            .into_data_stream();
        assert_eq!(
            stream.next().await.unwrap().unwrap(),
            b"data: {}\n\n".as_slice()
        );
        assert!(
            stream
                .next()
                .await
                .unwrap()
                .unwrap()
                .starts_with(b"data: {\"type\":\"error\"")
        );
        let error = stream.next().await.unwrap().unwrap_err().to_string();
        assert!(error.contains("Upstream response stream interrupted"));
        assert!(!error.contains("private-upstream-secret"));
        assert!(stream.next().await.is_none());
        assert_eq!(fixture.row().unwrap()["outcome"], "upstream_stream_error");
        assert_eq!(
            fixture.row().unwrap()["upstream_error_code"],
            "server_error"
        );
    }

    #[tokio::test]
    async fn held_prefix_remainder_and_terminal_error_preserve_wire_order() {
        let fixture = Fixture::new();
        let held = HeldResponse {
            prefix: Bytes::from_static(b"prefix"),
            remainder: Some(Bytes::from_static(b"remainder")),
            stream: Box::pin(futures_util::stream::pending()),
            terminal: Some(io::Error::other("private held upstream error")),
            decision: CommitDecision::StreamError,
            complete: false,
        };
        let completion = Completion::new(
            fixture.obs.clone(),
            &Method::POST,
            "/v1/responses",
            Provider::Codex,
            &HeaderMap::new(),
        );
        let mut stream =
            body(completion, held, StatusCode::OK, &HeaderMap::new(), "ok").into_data_stream();
        assert_eq!(stream.next().await.unwrap().unwrap(), b"prefix".as_slice());
        assert_eq!(
            stream.next().await.unwrap().unwrap(),
            b"remainder".as_slice()
        );
        assert!(
            !stream
                .next()
                .await
                .unwrap()
                .unwrap_err()
                .to_string()
                .contains("private")
        );
        assert!(stream.next().await.is_none());
        let row = fixture.row().unwrap();
        assert_eq!(row["outcome"], "upstream_stream_error");
        assert_eq!(row["bytes_out"], 15);
    }

    // RCA 2026-12-17: Codex HTTP 응답에서 usage가 한 번도 기록되지 않는 원인 재현.
    // Codex 0.178.0은 POST /v1/responses에 `accept-encoding: zstd,gzip`을 보내고
    // `response.completed`를 받자마자 스트림을 놓는다(codex-api sse/responses.rs:704-712).
    // 상류 연결은 그 뒤에도 열려 있을 수 있으므로 모의 상류는 마지막 이벤트 뒤 pending이다.
    fn rca_codex_events(completed_padding: usize, event_lines: bool) -> Vec<Vec<u8>> {
        let completed = serde_json::json!({
            "type": "response.completed",
            "response": {
                "id": "resp_rca",
                "object": "response",
                "status": "completed",
                "error": null,
                "incomplete_details": null,
                "instructions": "x".repeat(completed_padding),
                "output": [],
                "usage": {
                    "input_tokens": 1000,
                    "input_tokens_details": {"cached_tokens": 900},
                    "output_tokens": 5,
                    "output_tokens_details": {"reasoning_tokens": 0},
                    "total_tokens": 1005
                }
            }
        });
        [
            serde_json::json!({"type":"response.created","response":{"id":"resp_rca","status":"in_progress","usage":null}}),
            serde_json::json!({"type":"response.in_progress","response":{"id":"resp_rca","status":"in_progress","usage":null}}),
            serde_json::json!({"type":"response.output_text.delta","item_id":"msg_rca","output_index":0,"content_index":0,"delta":"ok"}),
            completed,
        ]
        .into_iter()
        .map(|event| {
            let name = event["type"].as_str().unwrap().to_owned();
            if event_lines {
                format!("event: {name}\ndata: {event}\n\n").into_bytes()
            } else {
                format!("data: {event}\n\n").into_bytes()
            }
        })
        .collect()
    }

    /// 실제 상류처럼 이벤트마다 flush하고 프레임은 끝내지 않는 압축 스트림을 만든다.
    fn rca_streamed(events: &[Vec<u8>], encoding: &str, zstd_window_log: u32) -> Vec<Bytes> {
        let mut chunks = Vec::new();
        match encoding {
            "identity" => chunks.extend(events.iter().map(|e| Bytes::from(e.clone()))),
            "gzip" => {
                let mut writer =
                    flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
                for event in events {
                    writer.write_all(event).unwrap();
                    writer.flush().unwrap();
                    chunks.push(Bytes::from(std::mem::take(writer.get_mut())));
                }
            }
            "zstd" => {
                let mut writer = zstd::stream::write::Encoder::new(Vec::new(), 3).unwrap();
                writer
                    .set_parameter(zstd::stream::raw::CParameter::WindowLog(zstd_window_log))
                    .unwrap();
                for event in events {
                    writer.write_all(event).unwrap();
                    writer.flush().unwrap();
                    chunks.push(Bytes::from(std::mem::take(writer.get_mut())));
                }
            }
            "br" => {
                let mut writer = brotli::CompressorWriter::new(Vec::new(), 4096, 5, 22);
                for event in events {
                    writer.write_all(event).unwrap();
                    writer.flush().unwrap();
                    chunks.push(Bytes::from(std::mem::take(writer.get_mut())));
                }
            }
            _ => unreachable!(),
        }
        chunks.retain(|chunk| !chunk.is_empty());
        chunks
    }

    /// 클라이언트가 마지막 바이트까지 받은 직후 응답을 놓았을 때 원장 행.
    async fn rca_row(
        encoding: &str,
        window: u32,
        padding: usize,
        event_lines: bool,
    ) -> serde_json::Value {
        let fixture = Fixture::new();
        let chunks = rca_streamed(&rca_codex_events(padding, event_lines), encoding, window);
        let total: usize = chunks.iter().map(Bytes::len).sum();
        let upstream = futures_util::stream::iter(chunks.into_iter().map(Ok))
            .chain(futures_util::stream::pending());
        let mut headers = sse(encoding);
        if encoding == "identity" {
            headers.remove("content-encoding");
        }
        let mut stream = fixture
            .body(Box::pin(upstream), &headers, "ok")
            .into_data_stream();
        let mut received = 0;
        while received < total {
            received += stream.next().await.unwrap().unwrap().len();
        }
        drop(stream);
        fixture.outcome().await;
        fixture.row().unwrap()
    }

    #[tokio::test]
    async fn rca_codex_http_streamed_terminal_records_ok_and_usage() {
        let mut failures = Vec::new();
        for (encoding, window, padding, event_lines) in [
            ("identity", 0, 0, true),
            ("gzip", 0, 0, true),
            ("br", 0, 0, true),
            ("zstd", 21, 0, true),
            ("zstd", 23, 0, true),
        ] {
            let row = rca_row(encoding, window, padding, event_lines).await;
            assert_eq!(row["stream_observer"], stream_observer::COMPLETED);
            let label = format!("{encoding}/w{window}/pad{padding}/event_lines={event_lines}");
            let outcome = row["outcome"].as_str().unwrap_or_default().to_owned();
            let cached = row["cache_usage"]["cached_tokens"].as_u64();
            eprintln!("RCA {label}: outcome={outcome} cached_tokens={cached:?}");
            if outcome != "ok" || cached != Some(900) {
                failures.push(format!("{label}: outcome={outcome} cached={cached:?}"));
            }
        }
        assert!(failures.is_empty(), "{failures:#?}");
    }

    /// 모은 케이스 중 실패한 것을 나열한다. 기대는 outcome `ok`와 cached 900이다.
    async fn rca_failures(cases: &[(&str, u32, usize, bool)]) -> Vec<String> {
        let mut failures = Vec::new();
        for &(encoding, window, padding, event_lines) in cases {
            let row = rca_row(encoding, window, padding, event_lines).await;
            let outcome = row["outcome"].as_str().unwrap_or_default().to_owned();
            let cached = row["cache_usage"]["cached_tokens"].as_u64();
            if outcome != "ok" || cached != Some(900) {
                failures.push(format!(
                    "{encoding}/w{window}/pad{padding}/event_lines={event_lines}: \
                     outcome={outcome} cached={cached:?} observer={}",
                    row["stream_observer"]
                ));
            }
        }
        failures
    }

    // 창이 8 MiB를 넘는 zstd 스트림. 관측기 창 한도를 올리거나 상류 요청의
    // accept-encoding을 바꾸는 일은 제품 결정이라 이번 수정 범위가 아니다.
    // 실사용 원장의 `stream_observer` 범주로 실제 원인을 확인한 뒤 결정한다.
    #[tokio::test]
    #[ignore = "pending live diagnosis: zstd window above 8 MiB needs a product decision (ws-age-and-usage)"]
    async fn rca_codex_http_zstd_large_window_records_ok_and_usage() {
        let failures = rca_failures(&[("zstd", 24, 0, true), ("zstd", 27, 0, true)]).await;
        assert!(failures.is_empty(), "{failures:#?}");
    }

    // response.completed가 관측 한도(64 KiB)를 넘는 경우. 이번 수정 범위가 아니다.
    #[tokio::test]
    #[ignore = "pending live diagnosis: oversized terminal events are outside the ws-age-and-usage fix"]
    async fn rca_codex_http_oversized_terminal_records_ok_and_usage() {
        let failures = rca_failures(&[
            ("identity", 0, 70 * 1024, true),
            ("identity", 0, 70 * 1024, false),
        ])
        .await;
        assert!(failures.is_empty(), "{failures:#?}");
    }

    /// (label, content-type, content-encoding, body chunks, end with EOF, expected)
    type CategoryCase = (
        &'static str,
        Option<&'static str>,
        Vec<&'static str>,
        Vec<Bytes>,
        bool,
        &'static str,
    );

    #[tokio::test]
    async fn stream_observer_records_each_category() {
        // (label, content-type, content-encoding, body chunks, end with EOF, expected)
        let events = rca_codex_events(0, true);
        let sse_body: Vec<Bytes> = events.iter().map(|e| Bytes::from(e.clone())).collect();
        let gzip_body = rca_streamed(&events, "gzip", 0);
        let zstd_wide = rca_streamed(&events, "zstd", 24);
        let oversized = rca_streamed(&rca_codex_events(70 * 1024, false), "identity", 0);
        let partial: Vec<Bytes> = sse_body[..3].to_vec();
        let json = vec![Bytes::from_static(b"{\"ok\":true}")];
        let cases: Vec<CategoryCase> = vec![
            (
                "completed",
                Some("text/event-stream"),
                vec![],
                sse_body.clone(),
                false,
                stream_observer::COMPLETED,
            ),
            (
                "sniffed",
                None,
                vec![],
                sse_body.clone(),
                false,
                stream_observer::COMPLETED,
            ),
            (
                "not-sse",
                Some("application/json"),
                vec![],
                json.clone(),
                true,
                stream_observer::NOT_SSE,
            ),
            (
                "untyped-not-sse",
                Some("application/octet-stream"),
                vec![],
                json,
                true,
                stream_observer::NOT_SSE,
            ),
            (
                "sniff-pending",
                None,
                vec![],
                vec![Bytes::from_static(b"\n\n")],
                true,
                stream_observer::SNIFF_PENDING,
            ),
            (
                "untyped-encoded",
                None,
                vec!["gzip"],
                gzip_body.clone(),
                true,
                stream_observer::UNTYPED_ENCODED,
            ),
            (
                "encoding-unsupported",
                Some("text/event-stream"),
                vec!["compress"],
                sse_body.clone(),
                true,
                stream_observer::ENCODING_UNSUPPORTED,
            ),
            (
                "two-codings",
                Some("text/event-stream"),
                vec!["gzip", "gzip"],
                gzip_body,
                true,
                stream_observer::ENCODING_UNSUPPORTED,
            ),
            (
                "decode-error",
                Some("text/event-stream"),
                vec!["gzip"],
                sse_body.clone(),
                true,
                stream_observer::DECODE_ERROR,
            ),
            (
                "zstd-window",
                Some("text/event-stream"),
                vec!["zstd"],
                zstd_wide,
                true,
                stream_observer::ZSTD_WINDOW,
            ),
            (
                "event-oversized",
                Some("text/event-stream"),
                vec![],
                oversized,
                true,
                stream_observer::EVENT_OVERSIZED,
            ),
            (
                "no-terminal",
                Some("text/event-stream"),
                vec![],
                partial,
                true,
                stream_observer::NO_TERMINAL,
            ),
        ];
        for (label, content_type, encodings, chunks, eof, expected) in cases {
            let fixture = Fixture::new();
            let total: usize = chunks.iter().map(Bytes::len).sum();
            let sent = chunks.clone();
            let upstream: RawStream = if eof {
                Box::pin(futures_util::stream::iter(chunks.into_iter().map(Ok)))
            } else {
                Box::pin(
                    futures_util::stream::iter(chunks.into_iter().map(Ok))
                        .chain(futures_util::stream::pending()),
                )
            };
            let mut headers = HeaderMap::new();
            if let Some(value) = content_type {
                headers.insert("content-type", value.parse().unwrap());
            }
            for value in encodings {
                headers.append("content-encoding", value.parse().unwrap());
            }
            let mut stream = fixture.body(upstream, &headers, "ok").into_data_stream();
            let mut received = Vec::new();
            while received.len() < total {
                received.extend_from_slice(&stream.next().await.unwrap().unwrap());
            }
            // 본문 불변: 관측 범주와 무관하게 받은 바이트가 그대로다.
            assert_eq!(received, sent.concat(), "{label}: body invariance");
            drop(stream);
            fixture.outcome().await;
            let row = fixture.row().unwrap();
            assert_eq!(row["stream_observer"], expected, "{label}: {row}");
            let text = row.to_string();
            assert!(
                !text.contains("resp_rca") && !text.contains("msg_rca"),
                "{label}: no content"
            );
        }
    }

    fn claude_events(blocks: &[&str]) -> Vec<serde_json::Value> {
        use serde_json::json;
        let mut events = vec![json!({"type":"message_start","message":{"id":"private-id",
            "usage":{"input_tokens":10,"cache_read_input_tokens":4,"output_tokens":3}}})];
        for (index, kind) in blocks.iter().enumerate() {
            events.push(json!({"type":"content_block_start","index":index,
                "content_block":{"type":kind,"id":"private-id","name":"private-tool"}}));
            events.push(json!({"type":"content_block_delta","index":index,
                "delta":{"type":"input_json_delta","partial_json":"private-args"}}));
            events.push(json!({"type":"content_block_stop","index":index}));
        }
        // Cumulative, as documented: the last one is the reply's total.
        events.push(json!({"type":"message_delta","usage":{"output_tokens":5}}));
        events.push(json!({"type":"message_delta","usage":{"output_tokens":40}}));
        events.push(json!({"type":"message_stop"}));
        events
    }

    fn codex_events(items: &[&str], last: &str, padding: usize) -> Vec<serde_json::Value> {
        use serde_json::json;
        let mut events = vec![json!({"type":"response.created","response":{"id":"private-id"}})];
        for kind in items {
            events.push(json!({"type":"response.output_item.added",
                "item":{"type":kind,"id":"private-id","name":"private-tool"}}));
            events.push(json!({"type":"response.output_item.done",
                "item":{"type":kind,"id":"private-id","name":"private-tool",
                    "arguments":format!("private-args{}", "x".repeat(padding))}}));
        }
        events.push(
            json!({"type":last,"response":{"id":"private-id","output":[],"usage":{
            "input_tokens":10,"input_tokens_details":{"cached_tokens":4},"output_tokens":40}}}),
        );
        events
    }

    /// The ledger row after the client read `read` events and left.
    async fn reply_row(
        provider: Provider,
        events: &[serde_json::Value],
        read: usize,
    ) -> serde_json::Value {
        let fixture = Fixture::new();
        let chunks: Vec<_> = events
            .iter()
            .map(|event| {
                let kind = event["type"].as_str().unwrap();
                Bytes::from(format!("event: {kind}\ndata: {event}\n\n"))
            })
            .collect();
        let sent = chunks[..read].concat();
        let upstream = futures_util::stream::iter(chunks.into_iter().take(read).map(Ok))
            .chain(futures_util::stream::pending());
        let headers = sse("identity");
        let mut stream = body(
            Completion::new(
                fixture.obs.clone(),
                &Method::POST,
                "/v1/synthetic",
                provider,
                &HeaderMap::new(),
            ),
            HeldResponse {
                prefix: Bytes::new(),
                remainder: None,
                stream: Box::pin(upstream),
                terminal: None,
                decision: CommitDecision::NormalData,
                complete: false,
            },
            StatusCode::OK,
            &headers,
            "ok",
        )
        .into_data_stream();
        let mut received = Vec::new();
        while received.len() < sent.len() {
            received.extend_from_slice(&stream.next().await.unwrap().unwrap());
        }
        assert_eq!(received, sent, "relayed bytes are unchanged");
        drop(stream);
        fixture.outcome().await;
        let row = fixture.row().unwrap();
        assert!(!row.to_string().contains("private-"), "{row}");
        row
    }

    #[tokio::test]
    async fn http_replies_record_final_output_and_tool_count() {
        for (blocks, tools) in [
            (&["thinking", "text"][..], 0),
            (
                &[
                    "text",
                    "tool_use",
                    "tool_use",
                    "server_tool_use",
                    "web_search_tool_result",
                ][..],
                3,
            ),
        ] {
            let events = claude_events(blocks);
            let row = reply_row(Provider::Claude, &events, events.len()).await;
            assert_eq!(row["outcome"], "ok");
            assert_eq!(row["tool_calls"], tools);
            assert_eq!(row["cache_usage"]["output_tokens"], 40);
        }
        for (items, tools) in [
            (&["reasoning", "message"][..], 0),
            (&["function_call", "custom_tool_call", "message"][..], 2),
        ] {
            let events = codex_events(items, "response.completed", 0);
            let row = reply_row(Provider::Codex, &events, events.len()).await;
            assert_eq!(row["outcome"], "ok");
            assert_eq!(row["tool_calls"], tools);
            assert_eq!(row["cache_usage"]["output_tokens"], 40);
        }
    }

    #[tokio::test]
    async fn http_replies_without_complete_evidence_have_no_counts() {
        // The client left before the end: the provisional output is not final.
        for (provider, events) in [
            (Provider::Claude, claude_events(&["tool_use"])),
            (
                Provider::Codex,
                codex_events(&["function_call"], "response.completed", 0),
            ),
        ] {
            let row = reply_row(provider, &events, events.len() - 1).await;
            assert_eq!(row["outcome"], "client_drop");
            assert!(row.get("tool_calls").is_none(), "{row}");
            assert!(row["cache_usage"].get("output_tokens").is_none(), "{row}");
            if provider == Provider::Claude {
                assert_eq!(row["cache_usage"]["input_tokens"], 10);
            } else {
                assert!(row.get("cache_usage").is_none());
            }
        }
        // An oversized event may have been a tool call. The usage is still read.
        let events = codex_events(&["function_call", "message"], "response.completed", 70_000);
        let row = reply_row(Provider::Codex, &events, events.len()).await;
        assert_eq!(row["stream_observer"], stream_observer::COMPLETED);
        assert!(row.get("tool_calls").is_none(), "{row}");
        assert_eq!(row["cache_usage"]["output_tokens"], 40);
        for (provider, events) in [
            (Provider::Claude, claude_events(&["tool_use", "new_block"])),
            (
                Provider::Codex,
                codex_events(&["function_call", "new_item"], "response.completed", 0),
            ),
            (
                Provider::Codex,
                codex_events(&["function_call"], "response.failed", 0),
            ),
        ] {
            let row = reply_row(provider, &events, events.len()).await;
            assert!(row.get("tool_calls").is_none(), "{row}");
            assert_eq!(row["cache_usage"]["output_tokens"], 40);
        }
    }

    #[tokio::test]
    async fn whole_json_replies_record_output_and_tool_count() {
        let claude = r#"{"type":"message","content":[{"type":"text"},{"type":"tool_use","name":"private-tool"}],"usage":{"input_tokens":1,"output_tokens":9}}"#;
        let compact = r#"{"object":"response.compaction","output":[],"usage":{"input_tokens":1,"output_tokens":9}}"#;
        for (payload, tools) in [(claude, Some(1)), (compact, None)] {
            let fixture = Fixture::new();
            let mut headers = HeaderMap::new();
            headers.insert("content-type", "application/json".parse().unwrap());
            let chunks: Vec<_> = payload
                .as_bytes()
                .chunks(7)
                .map(|chunk| Ok(Bytes::copy_from_slice(chunk)))
                .collect();
            let received = axum::body::to_bytes(
                fixture.body(Box::pin(futures_util::stream::iter(chunks)), &headers, "ok"),
                usize::MAX,
            )
            .await
            .unwrap();
            assert_eq!(received.as_ref(), payload.as_bytes());
            let row = fixture.row().unwrap();
            assert_eq!(row["cache_usage"]["output_tokens"], 9);
            assert_eq!(
                row.get("tool_calls").and_then(serde_json::Value::as_u64),
                tools
            );
            assert!(!row.to_string().contains("private-"));
        }
    }

    #[tokio::test]
    async fn rca_codex_http_header_shapes_record_ok_and_usage() {
        // 같은 identity SSE 본문, 응답 헤더 모양만 바꾼다.
        let mut failures = Vec::new();
        for (label, content_type, encodings) in [
            ("sse", Some("text/event-stream; charset=utf-8"), vec![]),
            ("no-content-type", None, vec![]),
            ("octet-stream", Some("application/octet-stream"), vec![]),
            (
                "stacked-identity",
                Some("text/event-stream"),
                vec!["identity", "identity"],
            ),
        ] {
            let fixture = Fixture::new();
            let chunks = rca_streamed(&rca_codex_events(0, true), "identity", 0);
            let total: usize = chunks.iter().map(Bytes::len).sum();
            let upstream = futures_util::stream::iter(chunks.into_iter().map(Ok))
                .chain(futures_util::stream::pending());
            let mut headers = HeaderMap::new();
            if let Some(value) = content_type {
                headers.insert("content-type", value.parse().unwrap());
            }
            for value in encodings {
                headers.append("content-encoding", value.parse().unwrap());
            }
            let mut stream = fixture
                .body(Box::pin(upstream), &headers, "ok")
                .into_data_stream();
            let mut received = 0;
            while received < total {
                received += stream.next().await.unwrap().unwrap().len();
            }
            drop(stream);
            fixture.outcome().await;
            let row = fixture.row().unwrap();
            let outcome = row["outcome"].as_str().unwrap_or_default().to_owned();
            let cached = row["cache_usage"]["cached_tokens"].as_u64();
            eprintln!("RCA header {label}: outcome={outcome} cached_tokens={cached:?}");
            if outcome != "ok" || cached != Some(900) {
                failures.push(format!("{label}: outcome={outcome} cached={cached:?}"));
            }
        }
        assert!(failures.is_empty(), "{failures:#?}");
    }
}
