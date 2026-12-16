//! 结构化事件追踪（schema v1）。
//!
//! 与人类可读的 `hearclear.log` 并存：这里只写每行一条 JSON 的
//! `hearclear-trace.jsonl`，用于把「音频识别 → 警情报告 → 事实 → 标题 → 卡面模型 →
//! 实际绘制」串成同一条可离线重放的关联链。
//!
//! 约束：
//! - 入队非阻塞、有限容量；队列满或超字节上限时丢弃并记账，绝不阻塞 HUD/识别线程。
//! - 写入在后台单线程批量进行，不持有任何 HUD/资源锁。
//! - 按大小轮转，保留 `archive_count` 个归档；每次轮转/周期/关闭输出 `trace.health`
//!   或 `trace.health/rotate`，明确报告丢弃数与 writer 错误，不把不完整流说成完整。
//! - 单事件超过 `max_event_bytes` 时按 UTF-8 字符边界分片（同一 `event_seq`，
//!   带 `snapshot_id` / `part_index` / `parts`），不静默截断 JSON。
//! - 默认不启用；`init(directory)` 读取环境变量配置（见 [`Config::from_env`]）。
//!   库测试里不初始化，因此不会写盘。

use std::collections::BTreeSet;
use std::fs::{self, File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value};

pub const SCHEMA_VERSION: u64 = 1;
pub const TRACE_FILE: &str = "hearclear-trace.jsonl";

/// 日志模式。`Off` 只关闭本追踪，不影响 `hearclear.log`。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Off,
    Normal,
    Debug,
}

impl Mode {
    fn parse(text: &str) -> Self {
        match text.trim().to_ascii_lowercase().as_str() {
            "off" | "0" | "false" | "no" => Mode::Off,
            "debug" | "2" | "full" => Mode::Debug,
            _ => Mode::Normal,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Config {
    pub mode: Mode,
    /// `None` = 所有频道；否则只有这些 channel 的事件通过（无 channel 字段的始终通过）。
    pub channels: Option<BTreeSet<String>>,
    pub directory: PathBuf,
    pub max_segment_bytes: u64,
    pub archive_count: usize,
    pub queue_capacity: usize,
    pub max_queued_bytes: usize,
    pub max_event_bytes: usize,
    pub batch_size: usize,
    pub flush_interval: Duration,
    pub summary_interval: Duration,
    pub candidate_top_k: usize,
}

impl Config {
    /// 默认值来自《全链路日志设计》的初始建议，均可用环境变量覆盖：
    /// `HEARCLEAR_TRACE=off|normal|debug`、`HEARCLEAR_TRACE_CHANNELS`（逗号分隔或 all）、
    /// `HEARCLEAR_TRACE_MAX_MIB`、`HEARCLEAR_TRACE_ARCHIVES`、`HEARCLEAR_TRACE_QUEUE`、
    /// `HEARCLEAR_TRACE_MAX_EVENT_BYTES`、`HEARCLEAR_TRACE_BATCH`。
    pub fn from_env(directory: &Path) -> Self {
        let env = |name: &str| std::env::var(name).ok();
        let mode = env("HEARCLEAR_TRACE")
            .map(|value| Mode::parse(&value))
            .unwrap_or(Mode::Normal);
        let channels = env("HEARCLEAR_TRACE_CHANNELS").and_then(|value| {
            let value = value.trim().to_owned();
            if value.is_empty() || value.eq_ignore_ascii_case("all") {
                return None;
            }
            Some(
                value
                    .split(',')
                    .map(|item| item.trim().to_ascii_lowercase())
                    .filter(|item| !item.is_empty())
                    .collect::<BTreeSet<_>>(),
            )
        });
        let number = |name: &str, fallback: u64| -> u64 {
            env(name)
                .and_then(|value| value.trim().parse::<u64>().ok())
                .filter(|value| *value > 0)
                .unwrap_or(fallback)
        };
        let max_mib = number("HEARCLEAR_TRACE_MAX_MIB", 10);
        Self {
            mode,
            channels,
            directory: directory.to_path_buf(),
            max_segment_bytes: max_mib.saturating_mul(1024 * 1024),
            archive_count: number("HEARCLEAR_TRACE_ARCHIVES", 3) as usize,
            queue_capacity: number("HEARCLEAR_TRACE_QUEUE", 4096) as usize,
            max_queued_bytes: 8 * 1024 * 1024,
            max_event_bytes: number("HEARCLEAR_TRACE_MAX_EVENT_BYTES", 64 * 1024) as usize,
            batch_size: number("HEARCLEAR_TRACE_BATCH", 64) as usize,
            flush_interval: Duration::from_millis(200),
            summary_interval: Duration::from_secs(12),
            candidate_top_k: 8,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Level {
    Normal,
    Debug,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    pub queued_bytes: u64,
    pub highwater_bytes: u64,
    pub dropped_critical: u64,
    pub dropped_debug: u64,
    pub writer_errors: u64,
    pub written_lines: u64,
}

enum Message {
    Line { seq: u64, bytes: String },
    Close,
}

struct Inner {
    config: Config,
    sender: SyncSender<Message>,
    event_seq: AtomicU64,
    queued_bytes: AtomicU64,
    highwater_bytes: AtomicU64,
    dropped_critical: AtomicU64,
    dropped_debug: AtomicU64,
    writer_errors: AtomicU64,
    written_lines: AtomicU64,
    started: Instant,
    session_id: String,
    build: String,
    duplicate_cache: Mutex<std::collections::HashMap<String, u64>>,
}

impl Inner {
    fn session_id() -> String {
        let millis = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|time| time.as_millis() as u64)
            .unwrap_or(0);
        format!("pid{}-{}", std::process::id(), millis)
    }

    fn build() -> String {
        format!(
            "{}@{}",
            env!("CARGO_PKG_VERSION"),
            option_env!("HEARCLEAR_BUILD_SHA").unwrap_or("unknown")
        )
    }

    fn accepts(&self, level: Level, fields: &Map<String, Value>) -> bool {
        if self.config.mode == Mode::Off {
            return false;
        }
        if level == Level::Debug && self.config.mode != Mode::Debug {
            return false;
        }
        let Some(channels) = &self.config.channels else {
            return true;
        };
        let Some(channel) = fields.get("channel").and_then(Value::as_str) else {
            return true;
        };
        channels.contains(&channel.to_ascii_lowercase())
    }

    fn next_seq(&self) -> u64 {
        self.event_seq.fetch_add(1, Ordering::Relaxed) + 1
    }

    fn envelope(
        &self,
        event_type: &str,
        level: Level,
        seq: u64,
        fields: &Map<String, Value>,
    ) -> Map<String, Value> {
        let mut object = fields.clone();
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|time| time.as_millis() as u64)
            .unwrap_or(0);
        let producer = PRODUCER_SEQ.with(|cell| {
            let value = cell.get().wrapping_add(1);
            cell.set(value);
            value
        });
        object.insert("schema_version".into(), Value::from(SCHEMA_VERSION));
        object.insert("event_seq".into(), Value::from(seq));
        object.insert("producer_seq".into(), Value::from(producer));
        object.insert("event_type".into(), Value::from(event_type));
        object.insert(
            "level".into(),
            Value::from(if level == Level::Debug {
                "debug"
            } else {
                "normal"
            }),
        );
        object.insert("session_id".into(), Value::from(self.session_id.clone()));
        object.insert("build_sha".into(), Value::from(self.build.clone()));
        object.insert(
            "monotonic_ms".into(),
            Value::from(self.started.elapsed().as_millis() as u64),
        );
        object.insert("utc_time_ms".into(), Value::from(now_ms));
        object
    }

    fn enqueue(&self, seq: u64, line: String, level: Level) {
        let len = line.len() as u64;
        let queued = self.queued_bytes.fetch_add(len, Ordering::Relaxed) + len;
        let mut high = self.highwater_bytes.load(Ordering::Relaxed);
        while queued > high {
            match self.highwater_bytes.compare_exchange_weak(
                high,
                queued,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => break,
                Err(current) => high = current,
            }
        }
        if queued > self.config.max_queued_bytes as u64 {
            self.queued_bytes.fetch_sub(len, Ordering::Relaxed);
            self.count_drop(level);
            return;
        }
        match self.sender.try_send(Message::Line { seq, bytes: line }) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) => {
                self.queued_bytes.fetch_sub(len, Ordering::Relaxed);
                self.count_drop(level);
            }
        }
    }

    fn count_drop(&self, level: Level) {
        match level {
            Level::Debug => self.dropped_debug.fetch_add(1, Ordering::Relaxed),
            Level::Normal => self.dropped_critical.fetch_add(1, Ordering::Relaxed),
        };
    }

    fn emit(&self, event_type: &str, level: Level, fields: Value) {
        let fields = match fields {
            Value::Object(map) => map,
            other => {
                let mut map = Map::new();
                map.insert("value".into(), other);
                map
            }
        };
        if !self.accepts(level, &fields) {
            return;
        }
        let seq = self.next_seq();
        let envelope = self.envelope(event_type, level, seq, &fields);
        let rendered = Value::Object(envelope).to_string();
        let max = self.config.max_event_bytes.max(256);
        if rendered.len() <= max {
            self.enqueue(seq, rendered, level);
            return;
        }
        // 超限：把原始字段载荷切块，同一 event_seq 多条事件，带 snapshot_id/part_index/parts。
        let payload = Value::Object(fields).to_string();
        let chunk_cap = max.saturating_sub(256).max(64);
        let parts = split_utf8(&payload, chunk_cap);
        let total = parts.len();
        let snapshot_id = format!("snap-{seq}");
        for (index, part) in parts.into_iter().enumerate() {
            let mut map = Map::new();
            map.insert("snapshot_id".into(), Value::from(snapshot_id.clone()));
            map.insert("part_index".into(), Value::from(index as u64));
            map.insert("parts".into(), Value::from(total as u64));
            map.insert("payload_part".into(), Value::from(part));
            let envelope = self.envelope(event_type, level, seq, &map);
            self.enqueue(seq, Value::Object(envelope).to_string(), level);
        }
    }

    fn stats(&self) -> Stats {
        Stats {
            queued_bytes: self.queued_bytes.load(Ordering::Relaxed),
            highwater_bytes: self.highwater_bytes.load(Ordering::Relaxed),
            dropped_critical: self.dropped_critical.load(Ordering::Relaxed),
            dropped_debug: self.dropped_debug.load(Ordering::Relaxed),
            writer_errors: self.writer_errors.load(Ordering::Relaxed),
            written_lines: self.written_lines.load(Ordering::Relaxed),
        }
    }

    /// 同一 key 只在字段签名变化时输出一次（用于模型/标题/布局等周期性重复事件）。
    pub fn emit_once(&self, key: &str, event_type: &str, fields: Value) {
        if self.config.mode == Mode::Off {
            return;
        }
        let signature = {
            // 去重只比较内容字段：每拍都会变的时刻/序号不参与签名，否则周期
            // 重建的卡面会退化成每拍都输出。
            let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
            let hashed = match &fields {
                Value::Object(map) => {
                    let filtered: Map<String, Value> = map
                        .iter()
                        .filter(|(name, _)| {
                            !matches!(
                                name.as_str(),
                                "audio_time" | "built_at" | "present_seq" | "dirty"
                            )
                        })
                        .map(|(name, value)| (name.clone(), value.clone()))
                        .collect();
                    Value::Object(filtered).to_string()
                }
                other => other.to_string(),
            };
            for byte in hashed.as_bytes() {
                hash ^= u64::from(*byte);
                hash = hash.wrapping_mul(0x100_0000_01b3);
            }
            hash
        };
        {
            let mut cache = self
                .duplicate_cache
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            if cache.get(key) == Some(&signature) {
                return;
            }
            if cache.len() > 256 {
                cache.clear();
            }
            cache.insert(key.to_owned(), signature);
        }
        self.emit(event_type, Level::Normal, fields);
    }
}

thread_local! {
    static PRODUCER_SEQ: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

fn split_utf8(text: &str, cap: usize) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    for ch in text.chars() {
        if !current.is_empty() && current.len() + ch.len_utf8() > cap {
            parts.push(std::mem::take(&mut current));
        }
        current.push(ch);
    }
    if !current.is_empty() || parts.is_empty() {
        parts.push(current);
    }
    parts
}

struct Writer {
    inner: Arc<Inner>,
    file: Option<File>,
    bytes_written: u64,
    segment_start_seq: u64,
    reported_dropped_critical: u64,
    reported_dropped_debug: u64,
    reported_errors: u64,
    last_summary: Instant,
}

impl Writer {
    fn path(&self) -> PathBuf {
        self.inner.config.directory.join(TRACE_FILE)
    }

    fn open(&mut self) {
        let directory = &self.inner.config.directory;
        let opened = fs::create_dir_all(directory).and_then(|_| {
            OpenOptions::new()
                .create(true)
                .append(true)
                .open(self.path())
        });
        match opened {
            Ok(file) => {
                self.bytes_written = file.metadata().map(|meta| meta.len()).unwrap_or(0);
                self.file = Some(file);
            }
            Err(_) => {
                self.inner.writer_errors.fetch_add(1, Ordering::Relaxed);
                self.file = None;
            }
        }
    }

    fn rotate(&mut self) {
        self.file = None;
        let base = self.path();
        let archives = self.inner.config.archive_count;
        if archives > 0 {
            let _ = fs::remove_file(archive_path(&base, archives));
            for index in (1..archives).rev() {
                let _ = fs::rename(archive_path(&base, index), archive_path(&base, index + 1));
            }
            let _ = fs::rename(&base, archive_path(&base, 1));
        } else {
            let _ = fs::remove_file(&base);
        }
        self.bytes_written = 0;
        self.open();
        let health = self.health("trace.health/rotate", Some(self.segment_start_seq));
        self.segment_start_seq = self.inner.event_seq.load(Ordering::Relaxed);
        self.write_raw(&health);
    }

    fn health(&self, event_type: &str, seq_range: Option<u64>) -> String {
        let stats = self.inner.stats();
        let mut fields = Map::new();
        fields.insert("event_type".into(), Value::from(event_type));
        fields.insert("schema_version".into(), Value::from(SCHEMA_VERSION));
        fields.insert("event_seq".into(), Value::from(self.inner.next_seq()));
        fields.insert(
            "session_id".into(),
            Value::from(self.inner.session_id.clone()),
        );
        fields.insert("build_sha".into(), Value::from(self.inner.build.clone()));
        fields.insert(
            "segments".into(),
            Value::from(self.inner.config.archive_count as u64 + 1),
        );
        fields.insert("bytes".into(), Value::from(self.bytes_written));
        fields.insert("written_lines".into(), Value::from(stats.written_lines));
        fields.insert(
            "dropped_by_type".into(),
            serde_json::json!({
                "normal": stats.dropped_critical,
                "debug": stats.dropped_debug,
            }),
        );
        fields.insert(
            "queue_highwater_bytes".into(),
            Value::from(stats.highwater_bytes),
        );
        fields.insert("writer_errors".into(), Value::from(stats.writer_errors));
        fields.insert(
            "trace_complete".into(),
            Value::from(stats.dropped_critical == 0 && stats.writer_errors == 0),
        );
        if let Some(start_seq) = seq_range {
            fields.insert("seq_range_start".into(), Value::from(start_seq));
        }
        fields.insert(
            "seq_range_end".into(),
            Value::from(self.inner.event_seq.load(Ordering::Relaxed)),
        );
        Value::Object(fields).to_string()
    }

    fn write_raw(&mut self, line: &str) {
        if self.file.is_none() {
            self.open();
        }
        let Some(file) = self.file.as_mut() else {
            self.inner.written_lines.fetch_add(0, Ordering::Relaxed);
            return;
        };
        let mut writer = BufWriter::new(file);
        let result = writer
            .write_all(line.as_bytes())
            .and_then(|_| writer.write_all(b"\n"))
            .and_then(|_| writer.flush());
        match result {
            Ok(()) => {
                self.bytes_written += line.len() as u64 + 1;
                self.inner.written_lines.fetch_add(1, Ordering::Relaxed);
            }
            Err(_) => {
                self.inner.writer_errors.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    fn write_line(&mut self, seq: u64, line: &str) {
        let max = self.inner.config.max_segment_bytes.max(1024);
        if self.bytes_written > 0 && self.bytes_written + line.len() as u64 + 1 > max {
            self.rotate();
        }
        if self.segment_start_seq == 0 {
            self.segment_start_seq = seq;
        }
        self.write_raw(line);
    }

    fn report_losses(&mut self) {
        let critical = self.inner.dropped_critical.load(Ordering::Relaxed);
        let debug = self.inner.dropped_debug.load(Ordering::Relaxed);
        let errors = self.inner.writer_errors.load(Ordering::Relaxed);
        if critical != self.reported_dropped_critical
            || debug != self.reported_dropped_debug
            || errors != self.reported_errors
        {
            let delta_critical = critical - self.reported_dropped_critical;
            let delta_debug = debug - self.reported_dropped_debug;
            let delta_errors = errors - self.reported_errors;
            self.reported_dropped_critical = critical;
            self.reported_dropped_debug = debug;
            self.reported_errors = errors;
            let mut fields = Map::new();
            fields.insert("event_type".into(), Value::from("trace.loss"));
            fields.insert("schema_version".into(), Value::from(SCHEMA_VERSION));
            fields.insert("event_seq".into(), Value::from(self.inner.next_seq()));
            fields.insert("dropped_critical".into(), Value::from(delta_critical));
            fields.insert("dropped_debug".into(), Value::from(delta_debug));
            fields.insert("writer_errors".into(), Value::from(delta_errors));
            fields.insert("total_dropped_critical".into(), Value::from(critical));
            fields.insert("total_dropped_debug".into(), Value::from(debug));
            self.write_raw(&Value::Object(fields).to_string());
        }
    }

    fn run(mut self, receiver: Receiver<Message>) {
        self.open();
        let batch = self.inner.config.batch_size.max(1);
        let mut pending: Vec<(u64, String)> = Vec::new();
        loop {
            match receiver.recv_timeout(self.inner.config.flush_interval) {
                Ok(Message::Line { seq, bytes }) => {
                    self.inner
                        .queued_bytes
                        .fetch_sub(bytes.len() as u64, Ordering::Relaxed);
                    pending.push((seq, bytes));
                    if pending.len() >= batch {
                        self.flush_batch(&mut pending);
                    }
                }
                Ok(Message::Close) => {
                    while let Ok(message) = receiver.try_recv() {
                        if let Message::Line { seq, bytes } = message {
                            self.inner
                                .queued_bytes
                                .fetch_sub(bytes.len() as u64, Ordering::Relaxed);
                            pending.push((seq, bytes));
                        }
                    }
                    self.flush_batch(&mut pending);
                    let health = self.health("trace.health", Some(self.segment_start_seq));
                    self.write_raw(&health);
                    break;
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    self.flush_batch(&mut pending);
                    if self.last_summary.elapsed() >= self.inner.config.summary_interval {
                        self.last_summary = Instant::now();
                        let health = self.health("trace.health", Some(self.segment_start_seq));
                        self.write_raw(&health);
                    }
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    self.flush_batch(&mut pending);
                    break;
                }
            }
        }
    }

    fn flush_batch(&mut self, pending: &mut Vec<(u64, String)>) {
        if pending.is_empty() {
            self.report_losses();
            return;
        }
        let lines = std::mem::take(pending);
        for (seq, line) in lines {
            self.write_line(seq, &line);
        }
        self.report_losses();
    }
}

fn archive_path(base: &Path, index: usize) -> PathBuf {
    let name = base
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(TRACE_FILE);
    base.with_file_name(format!("{name}.{index}"))
}

/// 独立追踪实例（测试与全局共用一个实现）。
pub struct TraceSink {
    inner: Arc<Inner>,
    writer: Mutex<Option<JoinHandle<()>>>,
}

impl TraceSink {
    pub fn new(config: Config) -> Self {
        let (sender, receiver) = sync_channel(config.queue_capacity.max(1));
        let inner = Arc::new(Inner {
            config,
            sender,
            event_seq: AtomicU64::new(0),
            queued_bytes: AtomicU64::new(0),
            highwater_bytes: AtomicU64::new(0),
            dropped_critical: AtomicU64::new(0),
            dropped_debug: AtomicU64::new(0),
            writer_errors: AtomicU64::new(0),
            written_lines: AtomicU64::new(0),
            started: Instant::now(),
            session_id: Inner::session_id(),
            build: Inner::build(),
            duplicate_cache: Mutex::new(std::collections::HashMap::new()),
        });
        let writer = Writer {
            inner: Arc::clone(&inner),
            file: None,
            bytes_written: 0,
            segment_start_seq: 0,
            reported_dropped_critical: 0,
            reported_dropped_debug: 0,
            reported_errors: 0,
            last_summary: Instant::now(),
        };
        let handle = thread::Builder::new()
            .name("hearclear-trace".to_owned())
            .spawn(move || writer.run(receiver))
            .ok();
        Self {
            inner,
            writer: Mutex::new(handle),
        }
    }

    pub fn emit(&self, event_type: &str, fields: Value) {
        self.inner.emit(event_type, Level::Normal, fields);
    }

    pub fn debug(&self, event_type: &str, fields: Value) {
        self.inner.emit(event_type, Level::Debug, fields);
    }

    pub fn emit_once(&self, key: &str, event_type: &str, fields: Value) {
        self.inner.emit_once(key, event_type, fields);
    }

    pub fn stats(&self) -> Stats {
        self.inner.stats()
    }

    pub fn directory(&self) -> &Path {
        &self.inner.config.directory
    }

    /// 关闭通道、排空队列、写健康事件并等待 writer 线程退出。
    pub fn shutdown(&self) {
        let _ = self.inner.sender.send(Message::Close);
        let handle = self
            .writer
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .take();
        if let Some(handle) = handle {
            let _ = handle.join();
        }
    }
}

static GLOBAL: OnceLock<Option<Arc<Inner>>> = OnceLock::new();
static GLOBAL_SHUTDOWN: AtomicBool = AtomicBool::new(false);
static GLOBAL_WRITER: Mutex<Option<JoinHandle<()>>> = Mutex::new(None);

/// 按环境变量初始化全局追踪；重复调用忽略。未调用或 `HEARCLEAR_TRACE=off` 时所有
/// `emit`/`debug` 都是空操作。
pub fn init(directory: &Path) {
    let config = Config::from_env(directory);
    if config.mode == Mode::Off {
        let _ = GLOBAL.set(None);
        return;
    }
    let (sender, receiver) = sync_channel(config.queue_capacity.max(1));
    let inner = Arc::new(Inner {
        config,
        sender,
        event_seq: AtomicU64::new(0),
        queued_bytes: AtomicU64::new(0),
        highwater_bytes: AtomicU64::new(0),
        dropped_critical: AtomicU64::new(0),
        dropped_debug: AtomicU64::new(0),
        writer_errors: AtomicU64::new(0),
        written_lines: AtomicU64::new(0),
        started: Instant::now(),
        session_id: Inner::session_id(),
        build: Inner::build(),
        duplicate_cache: Mutex::new(std::collections::HashMap::new()),
    });
    let writer = Writer {
        inner: Arc::clone(&inner),
        file: None,
        bytes_written: 0,
        segment_start_seq: 0,
        reported_dropped_critical: 0,
        reported_dropped_debug: 0,
        reported_errors: 0,
        last_summary: Instant::now(),
    };
    let handle = thread::Builder::new()
        .name("hearclear-trace".to_owned())
        .spawn(move || writer.run(receiver))
        .ok();
    if let Some(handle) = handle {
        *GLOBAL_WRITER
            .lock()
            .unwrap_or_else(|poison| poison.into_inner()) = Some(handle);
    }
    let _ = GLOBAL.set(Some(inner));
}

/// 关闭全局追踪并等待写出（退出时有界 flush）。
pub fn shutdown() {
    if GLOBAL_SHUTDOWN.swap(true, Ordering::SeqCst) {
        return;
    }
    if let Some(Some(inner)) = GLOBAL.get() {
        let _ = inner.sender.send(Message::Close);
    }
    let handle = GLOBAL_WRITER
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .take();
    if let Some(handle) = handle {
        let _ = handle.join();
    }
}

fn global_inner() -> Option<&'static Arc<Inner>> {
    GLOBAL.get().and_then(|inner| inner.as_ref())
}

/// 是否启用（至少 Normal）。
pub fn is_enabled() -> bool {
    global_inner().is_some_and(|inner| inner.config.mode != Mode::Off)
}

/// 当前全局模式名（未初始化按 off）。
pub fn mode_name() -> &'static str {
    match global_inner().map(|inner| inner.config.mode) {
        Some(Mode::Normal) => "normal",
        Some(Mode::Debug) => "debug",
        _ => "off",
    }
}

/// 是否启用 Debug 事件。
pub fn is_debug() -> bool {
    global_inner().is_some_and(|inner| inner.config.mode == Mode::Debug)
}

/// Normal 级事件；未初始化时为空操作。
pub fn emit(event_type: &str, fields: Value) {
    if let Some(inner) = global_inner() {
        inner.emit(event_type, Level::Normal, fields);
    }
}

/// Debug 级事件；仅 `HEARCLEAR_TRACE=debug` 时输出。
pub fn debug(event_type: &str, fields: Value) {
    if let Some(inner) = global_inner() {
        inner.emit(event_type, Level::Debug, fields);
    }
}

/// 同一 key 仅在字段签名变化时输出一次。
pub fn emit_once(key: &str, event_type: &str, fields: Value) {
    if let Some(inner) = global_inner() {
        inner.emit_once(key, event_type, fields);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::AtomicUsize;

    static NEXT_DIR: AtomicUsize = AtomicUsize::new(1);

    fn temp_dir(name: &str) -> PathBuf {
        let id = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "hearclear-trace-test-{}-{}-{}",
            std::process::id(),
            name,
            id
        ));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    fn config(dir: &Path) -> Config {
        Config {
            mode: Mode::Normal,
            channels: None,
            directory: dir.to_path_buf(),
            max_segment_bytes: 10 * 1024 * 1024,
            archive_count: 2,
            queue_capacity: 64,
            max_queued_bytes: 1024 * 1024,
            max_event_bytes: 64 * 1024,
            batch_size: 8,
            flush_interval: Duration::from_millis(5),
            summary_interval: Duration::from_secs(60),
            candidate_top_k: 8,
        }
    }

    fn lines(sink: &TraceSink) -> Vec<Value> {
        let path = sink.directory().join(TRACE_FILE);
        fs::read_to_string(path)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .collect()
    }

    #[test]
    fn events_carry_the_schema_envelope_and_correlation_fields() {
        let dir = temp_dir("envelope");
        let sink = TraceSink::new(config(&dir));
        sink.emit(
            "police.report",
            json!({"channel": "police", "report_id": "rep-1", "audio_time": 12.5}),
        );
        sink.shutdown();
        let rows = lines(&sink);
        let report = rows
            .iter()
            .find(|row| row["event_type"] == "police.report")
            .expect("report event");
        assert_eq!(report["schema_version"], SCHEMA_VERSION);
        assert!(report["event_seq"].as_u64().unwrap() >= 1);
        assert!(report["producer_seq"].as_u64().unwrap() >= 1);
        assert_eq!(report["level"], "normal");
        assert!(report["session_id"].as_str().is_some());
        assert!(report["build_sha"].as_str().is_some());
        assert!(report["monotonic_ms"].is_u64());
        assert!(report["utc_time_ms"].is_u64());
        assert_eq!(report["channel"], "police");
        assert_eq!(report["report_id"], "rep-1");
        assert_eq!(report["audio_time"], 12.5);
        assert!(rows.iter().any(|row| row["event_type"] == "trace.health"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn debug_events_are_dropped_in_normal_mode_and_channels_can_be_filtered() {
        let dir = temp_dir("filter");
        let mut cfg = config(&dir);
        cfg.channels = Some(["police".to_owned()].into_iter().collect());
        let sink = TraceSink::new(cfg);
        sink.debug(
            "search.candidate",
            json!({"channel": "police", "candidate_id": "c1"}),
        );
        sink.emit(
            "recognition.accept",
            json!({"channel": "music", "track_id": "m1"}),
        );
        sink.emit("police.report", json!({"channel": "police"}));
        sink.shutdown();
        let rows = lines(&sink);
        assert!(!rows
            .iter()
            .any(|row| row["event_type"] == "search.candidate"));
        assert!(!rows
            .iter()
            .any(|row| row["event_type"] == "recognition.accept"));
        assert!(rows.iter().any(|row| row["event_type"] == "police.report"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn oversized_events_are_split_into_utf8_safe_parts_instead_of_truncated() {
        let dir = temp_dir("oversize");
        let mut cfg = config(&dir);
        cfg.max_event_bytes = 512;
        let sink = TraceSink::new(cfg);
        let text = "黑色超级跑车".repeat(200);
        sink.emit("card.model", json!({"channel": "police", "snapshot": text}));
        sink.shutdown();
        let rows = lines(&sink);
        let parts: Vec<&Value> = rows
            .iter()
            .filter(|row| row["event_type"] == "card.model")
            .collect();
        assert!(parts.len() > 1, "oversized event must be split");
        let total = parts[0]["parts"].as_u64().unwrap() as usize;
        assert_eq!(parts.len(), total);
        let snapshot = parts[0]["snapshot_id"].as_str().unwrap().to_owned();
        let mut rebuilt = String::new();
        for (index, part) in parts.iter().enumerate() {
            assert_eq!(part["snapshot_id"], snapshot);
            assert_eq!(part["part_index"].as_u64().unwrap() as usize, index);
            rebuilt.push_str(part["payload_part"].as_str().unwrap());
        }
        assert!(rebuilt.contains("黑色超级跑车"));
        for row in &rows {
            assert!(row.to_string().len() <= 512 + 64, "part must stay bounded");
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rotation_keeps_the_archive_count_and_reports_health() {
        let dir = temp_dir("rotate");
        let mut cfg = config(&dir);
        cfg.max_segment_bytes = 700;
        cfg.archive_count = 2;
        let sink = TraceSink::new(cfg);
        for index in 0..40 {
            sink.emit(
                "card.model",
                json!({"channel": "police", "n": index, "padding": "x".repeat(80)}),
            );
        }
        sink.shutdown();
        let base = dir.join(TRACE_FILE);
        assert!(base.exists());
        assert!(dir.join(format!("{TRACE_FILE}.1")).exists());
        assert!(dir.join(format!("{TRACE_FILE}.2")).exists());
        assert!(!dir.join(format!("{TRACE_FILE}.3")).exists());
        let mut rotated = 0;
        for entry in fs::read_dir(&dir).unwrap() {
            let content = fs::read_to_string(entry.unwrap().path()).unwrap_or_default();
            if content.contains("trace.health/rotate") {
                rotated += 1;
            }
        }
        assert!(rotated >= 1, "rotation must emit a health event");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_full_queue_drops_and_accounts_for_events_without_blocking() {
        let dir = temp_dir("loss");
        let mut cfg = config(&dir);
        cfg.queue_capacity = 1;
        cfg.max_queued_bytes = 200;
        cfg.flush_interval = Duration::from_millis(50);
        let sink = TraceSink::new(cfg);
        // 连续写大量小事件，超过 200 字节队列上限时必然有丢弃。
        for index in 0..200 {
            sink.emit(
                "police.report",
                json!({"channel": "police", "n": index, "pad": "y".repeat(40)}),
            );
        }
        let stats = sink.stats();
        sink.shutdown();
        let stats_after = sink.stats();
        assert!(
            stats.dropped_critical + stats_after.dropped_critical > 0,
            "queue overflow must be counted, got {stats:?} / {stats_after:?}"
        );
        let rows = lines(&sink);
        assert!(rows.iter().any(|row| row["event_type"] == "trace.loss"));
        let health = rows
            .iter()
            .find(|row| row["event_type"] == "trace.health")
            .expect("health event");
        assert_eq!(health["trace_complete"], false);
        assert!(health["dropped_by_type"]["normal"].as_u64().unwrap() >= 1);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn emit_once_repeats_only_when_the_signature_changes() {
        let dir = temp_dir("once");
        let sink = TraceSink::new(config(&dir));
        sink.emit_once(
            "card:1",
            "card.model",
            json!({"channel": "police", "text": "a"}),
        );
        sink.emit_once(
            "card:1",
            "card.model",
            json!({"channel": "police", "text": "a"}),
        );
        // 每拍变化的时刻/序号不参与去重签名。
        sink.emit_once(
            "card:1",
            "card.model",
            json!({
                "channel": "police",
                "text": "a",
                "audio_time": 5.0,
                "built_at": 5.0,
                "present_seq": 9,
            }),
        );
        sink.emit_once(
            "card:1",
            "card.model",
            json!({"channel": "police", "text": "b"}),
        );
        sink.shutdown();
        let rows = lines(&sink);
        let models: Vec<&Value> = rows
            .iter()
            .filter(|row| row["event_type"] == "card.model")
            .collect();
        assert_eq!(models.len(), 2);
        let _ = fs::remove_dir_all(&dir);
    }
}
