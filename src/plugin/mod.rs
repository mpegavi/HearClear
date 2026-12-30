mod alpha;
mod audio;
mod font_render;
mod frame_timing;
mod game_audio;
mod game_data;
mod gpu;
mod lyrics_view;
mod overlay;
pub use font_render::initialize_hud_fonts;
pub use overlay::PreviewPainter;

use crate::{
    broadcast_front::BroadcastFront,
    caption_timing::StableCaption,
    latest_queue::{LatestQueue, Popped, Pushed},
    media_hint::MediaHint,
    police_feed::{self, Broadcast},
    police_status::display_model::DisplayCard,
    radio::{Caption, Channel, Lyrics, Radio, Stream},
    runtime_status::{ChannelStatus, Report},
    settings::{CaptionHistory, Display, NpcMode, Settings, MAX_SUBTITLE_OFFSET_MS},
    Result,
};
use std::{
    collections::VecDeque,
    ffi::c_void,
    fs::{File, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    ptr::{null, null_mut},
    sync::{
        atomic::{AtomicBool, AtomicI32, AtomicU64, AtomicU8, Ordering},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, BOOL, HMODULE},
    System::{
        LibraryLoader::{
            GetModuleFileNameW, GetModuleHandleExW, GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
            GET_MODULE_HANDLE_EX_FLAG_PIN,
        },
        SystemServices::DLL_PROCESS_ATTACH,
        Threading::{CreateThread, GetCurrentProcessId},
    },
};

#[no_mangle]
unsafe extern "system" fn DllMain(module: HMODULE, reason: u32, _: *mut c_void) -> BOOL {
    if reason == DLL_PROCESS_ATTACH {
        // DF/LARP retains the DLL for the life of the host. Do not wait or
        // touch files, User32, GDI or COM while the loader lock is held.
        let worker = unsafe {
            CreateThread(
                null(),
                0,
                Some(bootstrap),
                module as *const c_void,
                0,
                null_mut(),
            )
        };
        if worker == 0 {
            return 0;
        }
        unsafe { CloseHandle(worker) };
    }
    1
}

unsafe extern "system" fn bootstrap(parameter: *mut c_void) -> u32 {
    let result = std::panic::catch_unwind(|| {
        let mut pinned = 0;
        let module = parameter as HMODULE;
        if unsafe {
            GetModuleHandleExW(
                GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_PIN,
                parameter.cast(),
                &mut pinned,
            )
        } == 0
        {
            return 1;
        }
        let Ok(path) = module_path(module) else {
            return 1;
        };
        let Some(directory) = path.parent() else {
            return 1;
        };
        let log = directory.join("hearclear.log");
        // 任何线程 panic 都先写进日志再退：否则覆盖层线程一死，字幕和快捷键
        // 一起消失，日志里却什么都没有，根本没法查。
        let hook_log = log.clone();
        std::panic::set_hook(Box::new(move |info| {
            record(&hook_log, &format!("HearClear panic: {info}"));
        }));
        record(&log, "HearClear DLL attached");
        record(
            &log,
            &format!(
                "HearClear module {} ({} bytes, modified {}, sha256 {})",
                path.display(),
                std::fs::metadata(&path).map(|info| info.len()).unwrap_or(0),
                modified_time(&path),
                file_digest(&path),
            ),
        );
        match run(directory, &log, module) {
            Ok(()) => 0,
            Err(error) => {
                record(&log, &format!("HearClear stopped: {error}"));
                1
            }
        }
    });
    result.unwrap_or(1)
}

fn modified_time(path: &Path) -> String {
    std::fs::metadata(path)
        .and_then(|info| info.modified())
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|elapsed| elapsed.as_secs().to_string())
        .unwrap_or_else(|| "unknown".into())
}

fn file_digest(path: &Path) -> String {
    use sha2::{Digest, Sha256};
    let Ok(bytes) = std::fs::read(path) else {
        return "unknown".into();
    };
    let digest = Sha256::digest(&bytes);
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn module_path(module: HMODULE) -> Result<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    let mut wide = vec![0; 32_768];
    let size = unsafe { GetModuleFileNameW(module, wide.as_mut_ptr(), wide.len() as u32) } as usize;
    if size == 0 || size == wide.len() {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(PathBuf::from(std::ffi::OsString::from_wide(&wide[..size])))
}

/// NPC 每行字幕的说话人编号（和 captions / companions / secondary 一一对应；
/// `None`／0 表示没有探针身份，显示原来的「路人：」）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct CaptionNumbers {
    pub current: Option<u8>,
    pub secondary: Vec<Option<u8>>,
    pub companions: Vec<Option<u8>>,
    /// 其他对话每行是否正在说（点亮）。
    pub secondary_active: Vec<bool>,
    /// 主对话上一句是否还在说（点亮）。
    pub companions_active: Vec<bool>,
    /// 其他对话按组划分的每组件数（与 secondary 顺序一致，近组在前）。
    pub secondary_groups: Vec<usize>,
}

#[derive(Clone, Default)]
struct Hud {
    captions: [Option<Caption>; Channel::ALL.len()],
    /// 聊天式历史旧句，最近的在前（`[0]` 紧挨当前句上方），每通道最多 8 句。
    companions: [Vec<Caption>; Channel::ALL.len()],
    /// 附近其他对话组（每组最新一句，按距离由近到远；次行显示）。
    secondary: [Vec<Caption>; Channel::ALL.len()],
    /// 每行对应的说话人编号。
    numbers: [CaptionNumbers; Channel::ALL.len()],
    // 大对象放 Arc：overlay 每帧 clone 一份 Hud，深拷贝整张卡太浪费。
    police: Option<Arc<DisplayCard>>,
    #[cfg(any(windows, test))]
    police_upstream: Option<Arc<crate::police_status::upstream::UpstreamStatus>>,
    /// 最近一次识别线程看到的音频时钟，供上游状态卡的年龄/定时使用。
    audio_clock: f64,
    police_broadcasts: police_feed::Feed,
    lyrics: Option<Lyrics>,
    status: [ChannelStatus; 4],
    detail: [String; 4],
    loaded: [String; 4],
}

/// Settings travel through the mixer thread as an `AtomicU8`; keep the mapping
/// in one place so a new mode cannot silently map to the wrong branch.
fn npc_mode_code(mode: NpcMode) -> u8 {
    match mode {
        NpcMode::Completion => 0,
        NpcMode::Precision => 1,
    }
}

fn npc_mode_from(code: u8) -> NpcMode {
    if code == 1 {
        NpcMode::Precision
    } else {
        NpcMode::Completion
    }
}

/// 警频显示范围（`settings::PoliceTrigger`）与热更新通道之间的编码。
fn police_trigger_code(trigger: crate::settings::PoliceTrigger) -> u8 {
    match trigger {
        crate::settings::PoliceTrigger::Auto => 0,
        crate::settings::PoliceTrigger::WantedOnly => 1,
        crate::settings::PoliceTrigger::Always => 2,
    }
}

fn police_trigger_from(code: u8) -> crate::settings::PoliceTrigger {
    match code {
        2 => crate::settings::PoliceTrigger::Always,
        1 => crate::settings::PoliceTrigger::WantedOnly,
        _ => crate::settings::PoliceTrigger::Auto,
    }
}

struct LiveControls {
    enabled: AtomicU8,
    offsets: [AtomicI32; 4],
    police_idle_seconds: AtomicU8,
    /// 警频什么时候显示（0 = 只在追捕期间，1 = 连环境警情一起）。
    police_trigger: AtomicU8,
    media_stereo_filter: AtomicBool,
    npc_mode: AtomicU8,
    /// 补全模式下的额外首句探测（实验开关，默认关）。
    npc_completion_startup: AtomicBool,
    /// NPC 次行同时显示附近其他说话人的条数（0 关闭）。
    npc_nearby_lines: AtomicU8,
    /// NPC 字幕最多显示几行（含主行、其他对话组与历史句）。
    npc_max_lines: AtomicU8,
    /// 字幕历史停顿后是否保留（`CaptionHistory::Keep`）。
    keep_caption_history: AtomicBool,
    /// Set when the DLL is being torn down so every loop can leave promptly.
    stop: AtomicBool,
}

impl LiveControls {
    fn new(settings: &Settings) -> Self {
        crate::wanted::set_game_data_enabled(settings.game_data);
        crate::recognition::set_fingerprint_fallback(settings.fingerprint_fallback);
        Self {
            enabled: AtomicU8::new(settings.channels.mask()),
            offsets: Channel::ALL
                .map(|channel| AtomicI32::new(settings.subtitle_styles.channel(channel).offset_ms)),
            police_idle_seconds: AtomicU8::new(settings.subtitle_styles.police_idle_seconds()),
            police_trigger: AtomicU8::new(police_trigger_code(settings.subtitle_styles.police_trigger)),
            media_stereo_filter: AtomicBool::new(settings.media_stereo_filter),
            npc_mode: AtomicU8::new(npc_mode_code(settings.npc_mode)),
            npc_completion_startup: AtomicBool::new(settings.npc_completion_startup),
            npc_nearby_lines: AtomicU8::new(settings.npc_nearby_lines),
            npc_max_lines: AtomicU8::new(settings.npc_max_lines),
            keep_caption_history: AtomicBool::new(
                settings.subtitle_styles.caption_history.keeps_history(),
            ),
            stop: AtomicBool::new(false),
        }
    }

    fn apply(&self, settings: &Settings) {
        for channel in Channel::ALL {
            self.offsets[channel as usize].store(
                settings.subtitle_styles.channel(channel).offset_ms,
                Ordering::Relaxed,
            );
        }
        self.enabled
            .store(settings.channels.mask(), Ordering::Relaxed);
        self.police_idle_seconds.store(
            settings.subtitle_styles.police_idle_seconds(),
            Ordering::Relaxed,
        );
        self.police_trigger.store(
            police_trigger_code(settings.subtitle_styles.police_trigger),
            Ordering::Relaxed,
        );
        self.media_stereo_filter
            .store(settings.media_stereo_filter, Ordering::Relaxed);
        self.npc_mode
            .store(npc_mode_code(settings.npc_mode), Ordering::Relaxed);
        self.npc_completion_startup
            .store(settings.npc_completion_startup, Ordering::Relaxed);
        self.npc_nearby_lines
            .store(settings.npc_nearby_lines, Ordering::Relaxed);
        self.npc_max_lines
            .store(settings.npc_max_lines, Ordering::Relaxed);
        self.keep_caption_history.store(
            settings.subtitle_styles.caption_history.keeps_history(),
            Ordering::Relaxed,
        );
        crate::wanted::set_game_data_enabled(settings.game_data);
        crate::recognition::set_fingerprint_fallback(settings.fingerprint_fallback);
    }

    fn enable_channel(&self, channel: Channel) {
        self.enabled
            .fetch_or(1 << channel as usize, Ordering::Relaxed);
    }

    /// Ask every worker and the capture loop to unwind so `run` can join them.
    fn stop_all(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }

    fn stopping(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }
}

/// 会话头（V7-06）：启动引导行 + 四个频道各自最新的有效会话头。
/// 日志轮转裁掉旧文件后写回全部当前头，而不是只保留最先初始化的那一个；
/// 热更新改了 NPC 模式/首句开关时相应频道的最新头会被替换。
static SESSION_BOOTSTRAP: Mutex<String> = Mutex::new(String::new());
static SESSION_HEADERS: Mutex<Vec<(Channel, String)>> = Mutex::new(Vec::new());

fn store_session_bootstrap(line: String) {
    *SESSION_BOOTSTRAP
        .lock()
        .unwrap_or_else(|poison| poison.into_inner()) = line;
}

/// 会话头 + 探针锚点健康度：把「游戏内获取到底能不能用」写进每个频道的会话头，
/// 这样「没字幕」时一眼能分清是探针没对上锚点，还是库里没有这条录音。
fn session_header_with_probe(stream: &crate::radio::Stream) -> String {
    let header = stream.session_header();
    let health = match game_audio::health() {
        Some(health) => health,
        None => return header,
    };
    if health.total == 0 {
        format!("{header} | game data: probe not started")
    } else {
        format!(
            "{header} | game data: anchors {}/{} (radio={} speech={} wanted={})",
            health.resolved, health.total, health.radio, health.speech, health.wanted
        )
    }
}

fn store_session_header(channel: Channel, header: String) {
    let mut headers = SESSION_HEADERS
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    match headers.iter_mut().find(|(known, _)| *known == channel) {
        Some((_, current)) => *current = header,
        None => headers.push((channel, header)),
    }
}

fn run(directory: &Path, log: &Path, module: HMODULE) -> Result<()> {
    use windows_sys::Win32::UI::HiDpi::{
        SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
    };
    unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    initialize_hud_fonts(directory);
    let settings = match Settings::read(&directory.join("hearclear.json")) {
        Ok(settings) => settings,
        Err(error) => {
            record(
                log,
                &format!("hearclear.json unreadable ({error}); falling back to default settings"),
            );
            Settings::default()
        }
    };
    // 方案 §05：可选的 `police_lifecycle.json` 覆盖内置寿命表；读不出来或条目
    // 非法时逐条跳过并告警，不影响启动（安全回退到默认表）。
    if let Some(name) = settings.subtitle_styles.police_lifecycle() {
        match crate::police_status::lifecycle::load(&directory.join(name)) {
            Ok(0) => {}
            Ok(count) => eprintln!("police_lifecycle.json：{} 条寿命覆盖已生效", count),
            Err(reason) => eprintln!("police_lifecycle.json 忽略：{reason}"),
        }
    }
    let root = settings.resource_root(directory);
    // 电台节目的录音哈希索引要读游戏目录里的 audio.rpf：先记下游戏进程 exe 的目录
    // （`GetModuleFileNameW(NULL)`），找不到时由 `audio_rpf` 再沿资源目录向上找。
    if let Ok(executable) = module_path(0) {
        if let Some(game_dir) = executable.parent() {
            crate::audio_rpf::set_game_dir(game_dir.to_path_buf());
        }
    }
    let bootstrap = format!(
        "HearClear {} build {} starting: resource_root={} language={} channels={:?} npc_mode={:?} npc_completion_startup={} media_stereo_filter={} game_data={} police_idle_seconds={} capture_rate={} downmix=channel-masked mid + raw views (one physical stream)",
        env!("CARGO_PKG_VERSION"),
        option_env!("HEARCLEAR_BUILD_SHA").unwrap_or("unknown"),
        root.display(),
        settings.language,
        settings.channels,
        settings.npc_mode,
        settings.npc_completion_startup,
        settings.media_stereo_filter,
        settings.game_data,
        settings.subtitle_styles.police_idle_seconds(),
        audio::RATE,
    );
    store_session_bootstrap(format!("HearClear session bootstrap: {bootstrap}"));
    record(log, &bootstrap);
    // L01：结构化追踪的启动快照（配置、资源路径、模式）。未设置 HEARCLEAR_TRACE=off
    // 时默认 normal；写入 hearclear-trace.jsonl，与人类可读日志并存。
    crate::trace::init(directory);
    let mut settings_hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in format!("{settings:?}").as_bytes() {
        settings_hash ^= u64::from(*byte);
        settings_hash = settings_hash.wrapping_mul(0x100_0000_01b3);
    }
    crate::trace::emit(
        "session.start",
        serde_json::json!({
            "version": env!("CARGO_PKG_VERSION"),
            "build_sha": option_env!("HEARCLEAR_BUILD_SHA").unwrap_or("unknown"),
            "pid": std::process::id(),
            "resource_root": root.display().to_string(),
            "language": format!("{:?}", settings.language),
            "channels": format!("{:?}", settings.channels),
            "police_idle_seconds": settings.subtitle_styles.police_idle_seconds(),
            "settings_hash": format!("{settings_hash:016x}"),
            "audio_rate": audio::RATE,
            "trace_mode": crate::trace::mode_name(),
        }),
    );
    record(
        log,
        "recognition profile: police sequence=enabled residual=enabled; media mix fast path=enabled; reference waveform/spectrum availability is reported by each channel once it opens",
    );
    let shared = Arc::new(Mutex::new(Hud::default()));
    let controls = Arc::new(LiveControls::new(&settings));
    game_data::start(log, module);
    let mut overlay = overlay::Window::create(module)?;
    let pid = unsafe { GetCurrentProcessId() };
    let mut report = Report::new(pid, root.clone(), settings.language.clone());
    if let Some(report) = &report {
        let _ = report.write(directory);
    }
    let mut queues = Vec::new();
    let mut workers = Vec::new();
    // Per app instance: one-shot mission progress survives a channel worker
    // restart or language switch, and disappears when this session ends.
    let mission_session = MissionSession::create();
    let mission_session_path = mission_session.path().map(Path::to_path_buf);
    // J09: radio and music share one actual streaming front (one resampler +
    // extractor over the same captured audio), matching upstream
    // `BroadcastFront`; votes stay in each channel's own session/library.
    let broadcast_front = Arc::new(BroadcastFront::new());
    // Media -> NPC per-window reference hint (upstream `MultiWorker`: each
    // channel publishes its latest hint and every NPC window reads the one
    // valid at its end). Opaque immutable rows; only the NPC startup worker
    // consumes it.
    let media_hint: Arc<Mutex<Option<MediaHint>>> = Arc::new(Mutex::new(None));
    for channel in Channel::ALL {
        // 队列满了丢**最旧**的一包、留最新的（上游只识别最新的窗：新窗覆盖旧窗，
        // 溢出后重建并标 gap）。原来用 `mpsc::sync_channel(256)` 是反过来的：
        // 满了丢最新、留着最旧的 256 包，于是匹配线程永远在补历史，日志里的
        // `late` 只会越涨越大，而真正新采集的那句被丢掉了。
        //
        // 启动期另留一段积压区：识别线程要先加载通道资源库（警频 113 万条
        // track，实机 9~23 秒），这期间采集线程照常推包，256 的稳态容量会被
        // 塞满，启动那几秒的音频整段被挤掉（实机丢了警频 645~1999 包、npc
        // 868 包）。所以消费端还没开始取包时，队列可以涨到 4096 包
        // （约 40 秒音频、峰值约 20MB）；积压消化完就回到 256 的稳态语义。
        let queue = Arc::new(LatestQueue::with_startup_buffer(256, 4096));
        let worker_queue = Arc::clone(&queue);
        let ended_queue = Arc::clone(&queue);
        let log = log.to_path_buf();
        let root = root.clone();
        let language = settings.language.clone();
        let state = Arc::clone(&shared);
        let controls = Arc::clone(&controls);
        let panic_state = Arc::clone(&shared);
        let panic_log = log.clone();
        let front = if matches!(channel, Channel::Radio | Channel::Music) {
            Some(Arc::clone(&broadcast_front))
        } else {
            None
        };
        let media_hint = Arc::clone(&media_hint);
        let mission_session = mission_session_path.clone();
        workers.push(
            thread::Builder::new()
                .name(format!("GameSub {}", channel.id()))
                .spawn(move || {
                    // A panic inside one channel must not leave its status stuck on
                    // "Ready" while it silently stops consuming audio. Catch it,
                    // publish the failure, and let the thread end.
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        let runner = ChannelWorker {
                            channel,
                            root,
                            language,
                            state: &state,
                            controls: &controls,
                            log: &log,
                            front,
                            mission_session,
                            media_hint: &media_hint,
                        };
                        runner.run(worker_queue);
                    }));
                    // 这个通道的线程结束了，采集线程不必再往里塞。
                    ended_queue.close();
                    if result.is_err() {
                        if let Ok(mut hud) = panic_state.lock() {
                            hud.status[channel as usize] = ChannelStatus::Failed;
                            hud.detail[channel as usize] = "通道线程崩溃（内部错误）".into();
                            hud.captions[channel as usize] = None;
                            hud.companions[channel as usize].clear();
                            hud.secondary[channel as usize].clear();
                        }
                        record(
                            &panic_log,
                            &format!("{} worker panicked; channel marked failed", channel.id()),
                        );
                    }
                })?,
        );
        queues.push((channel, queue));
    }
    let audio_log = log.to_path_buf();
    let capture_controls = Arc::clone(&controls);
    let audio_stop = Arc::clone(&controls);
    let audio = thread::Builder::new()
        .name("HearClear audio capture".into())
        .spawn(move || {
            capture_audio(
                pid,
                queues,
                &capture_controls.enabled,
                &audio_stop,
                &audio_log,
            )
        })?;
    overlay.run(
        pid,
        &shared,
        &controls,
        report.as_mut(),
        &settings,
        directory,
        log,
    );
    // Tear down in order: stop the capture loop first (it is the only producer,
    // so its exit ends the audio), then join the workers. Leaving them detached
    // let a reload stack a second set of threads on the old ones.
    controls.stop_all();
    let _ = audio.join();
    for worker in workers {
        let _ = worker.join();
    }
    drop(mission_session);
    Ok(())
}

/// Temporary directory holding this app instance's mission persistence file.
struct MissionSession {
    directory: Option<PathBuf>,
    file: Option<PathBuf>,
}

impl MissionSession {
    fn create() -> Self {
        let pid = unsafe { GetCurrentProcessId() };
        let directory = std::env::temp_dir().join(format!("hearclear-mission-session-{pid}"));
        let _ = std::fs::remove_dir_all(&directory);
        match std::fs::create_dir_all(&directory) {
            Ok(()) => {
                let file = directory.join("mission-session.json");
                Self {
                    directory: Some(directory),
                    file: Some(file),
                }
            }
            Err(_) => Self {
                directory: None,
                file: None,
            },
        }
    }

    fn path(&self) -> Option<&Path> {
        self.file.as_deref()
    }
}

impl Drop for MissionSession {
    fn drop(&mut self) {
        if let Some(directory) = &self.directory {
            let _ = std::fs::remove_dir_all(directory);
        }
    }
}

fn is_enabled(mask: &AtomicU8, channel: Channel) -> bool {
    mask.load(Ordering::Relaxed) & (1 << channel as usize) != 0
}

struct ChannelWorker<'a> {
    channel: Channel,
    root: PathBuf,
    language: String,
    state: &'a Mutex<Hud>,
    controls: &'a LiveControls,
    log: &'a Path,
    front: Option<Arc<BroadcastFront>>,
    mission_session: Option<PathBuf>,
    media_hint: &'a Mutex<Option<MediaHint>>,
}

impl ChannelWorker<'_> {
    fn publish(&self, status: ChannelStatus, detail: &str, loaded: &str) {
        if let Ok(mut hud) = self.state.lock() {
            let index = self.channel as usize;
            hud.status[index] = status;
            hud.detail[index] = detail.to_string();
            hud.loaded[index] = loaded.to_string();
            if status != ChannelStatus::Ready {
                hud.captions[self.channel as usize] = None;
                hud.companions[self.channel as usize].clear();
                hud.secondary[self.channel as usize].clear();
                if self.channel == Channel::Police {
                    hud.police = None;
                    #[cfg(any(windows, test))]
                    {
                        hud.police_upstream = None;
                    }
                    hud.police_broadcasts.reset();
                }
                if self.channel == Channel::Music {
                    hud.lyrics = None;
                }
            }
        }
    }

    fn run(&self, queue: Arc<LatestQueue<AudioPacket>>) {
        loop {
            channel_heartbeat(self.channel, 0);
            if !is_enabled(&self.controls.enabled, self.channel) {
                self.publish(ChannelStatus::Disabled, "", "");
                while !is_enabled(&self.controls.enabled, self.channel) {
                    if self.controls.stopping() {
                        return;
                    }
                    match queue.pop_timeout(Duration::from_millis(150)) {
                        Popped::Closed => return,
                        _ => {}
                    }
                }
            }
            if self.controls.stopping() {
                return;
            }
            self.publish(ChannelStatus::Loading, "", "");
            channel_stage(self.channel, 5);
            let presence = ChannelStatus::inspect(&self.root, self.channel);
            if presence == ChannelStatus::Missing {
                self.publish(ChannelStatus::Missing, "", "");
            } else {
                match (|| {
                    let radio = Radio::open_channel_with_session(
                        &self.root,
                        &self.language,
                        self.channel,
                        self.mission_session.as_deref(),
                    )?;
                    // Where the reference rows of a known recording come from.
                    // The NPC admission path needs them for every candidate, so
                    // `none` in the log means the pack cannot confirm a known
                    // recording at all and every candidate is dropped.
                    let reference_source = radio.reference_source();
                    if self.channel == Channel::Radio {
                        if let Some(notice) = radio.radio_recordings_notice() {
                            record(self.log, &format!("radio recordings: {notice}"));
                        }
                    }
                    if !radio.fingerprint_ready() {
                        record(
                            self.log,
                            &format!(
                                "{} 省空间安装：没有指纹索引，只使用游戏内获取{}",
                                self.channel.id(),
                                if crate::wanted::game_data_enabled() {
                                    ""
                                } else {
                                    "（设置里还没打开「从游戏里直接读取」，这个频道不会有字幕）"
                                }
                            ),
                        );
                    }
                    let mut stream = radio.stream_with_front(audio::RATE, self.front.clone())?;
                    // The NPC mode and the completion startup switch are applied
                    // before the session header is taken: the header reports what
                    // the stream is actually running, so it must not be read
                    // before the settings that shape it are in force.
                    if self.channel == Channel::Npc {
                        stream.set_npc_mode(npc_mode_from(
                            self.controls.npc_mode.load(Ordering::Relaxed),
                        ));
                        stream.set_completion_startup(
                            self.controls.npc_completion_startup.load(Ordering::Relaxed),
                        );
                    }
                    let loaded =
                        crate::database_version::installed_version(&self.root, self.channel)
                            .ok()
                            .flatten()
                            .map(|version| version.to_string())
                            .unwrap_or_default();
                    self.publish(ChannelStatus::Ready, "", &loaded);
                    record(
                        self.log,
                        &format!(
                            "{} resource ready (language={}, version={}, references={})",
                            self.channel.id(),
                            self.language,
                            if loaded.is_empty() {
                                "unreported"
                            } else {
                                &loaded
                            },
                            reference_source,
                        ),
                    );
                    let header = session_header_with_probe(&stream);
                    record(
                        self.log,
                        &format!("{} session header: {header}", self.channel.id()),
                    );
                    crate::trace::emit(
                        "session.channel",
                        serde_json::json!({
                            "channel": self.channel.id(),
                            "header": header,
                            "resource_version": loaded,
                            "reference_source": reference_source.to_string(),
                            "audio_rate": audio::RATE,
                        }),
                    );
                    store_session_header(
                        self.channel,
                        format!("HearClear session header: {header}"),
                    );
                    match_audio(
                        stream,
                        self.channel,
                        &queue,
                        self.state,
                        self.controls,
                        self.log,
                        self.media_hint,
                    )
                })() {
                    Ok(true) => continue,
                    Ok(false) => return,
                    Err(error) => {
                        let detail = brief_error(&error.to_string());
                        self.publish(ChannelStatus::Failed, &detail, "");
                        record(
                            self.log,
                            &format!("{} resource stopped: {error}", self.channel.id()),
                        );
                    }
                }
            }
            while is_enabled(&self.controls.enabled, self.channel) {
                if self.controls.stopping() {
                    return;
                }
                match queue.pop_timeout(Duration::from_millis(250)) {
                    Popped::Closed => return,
                    _ => {}
                }
            }
        }
    }
}

/// RMS level of a packet in dBFS, floored so silence is a real number.
fn level_db(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return -100.0;
    }
    let power = samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32;
    10.0 * power.max(1e-10).log10()
}

fn brief_error(error: &str) -> String {
    let line = error.lines().next().unwrap_or(error).trim();
    line.chars().take(48).collect()
}

fn record(path: &Path, message: &str) {
    // Several workers (capture, each channel, overlay) append to the same file.
    // Serialize the rotate+append so two diagnostics can never interleave into a
    // single malformed line.
    static LOG_LOCK: Mutex<()> = Mutex::new(());
    // 打开的文件句柄缓存住：诊断行变多时，每行都 open 一次是几百次系统调用。
    static LOG_FILE: Mutex<Option<(std::path::PathBuf, File)>> = Mutex::new(None);
    // 轮转检查节流：文件大小每 2 秒查一次就够了。
    static LOG_ROTATE_CHECK: Mutex<Option<Instant>> = Mutex::new(None);
    let _guard = LOG_LOCK.lock().unwrap_or_else(|poison| poison.into_inner());
    let mut rotated = false;
    let check_due = LOG_ROTATE_CHECK
        .lock()
        .ok()
        .and_then(|slot| *slot)
        .is_none_or(|at| at.elapsed() >= Duration::from_secs(2));
    if check_due {
        if let Ok(mut slot) = LOG_ROTATE_CHECK.lock() {
            *slot = Some(Instant::now());
        }
        if std::fs::metadata(path).is_ok_and(|info| info.len() > 512 * 1024) {
            if let Ok(bytes) = std::fs::read(path) {
                let tail = bytes.len().saturating_sub(64 * 1024);
                let start = bytes[tail..]
                    .iter()
                    .position(|byte| *byte == b'\n')
                    .map_or(tail, |index| tail + index + 1);
                // 轮转前把整份旧日志留成 hearclear.log.old：只保留尾部 64KB 会把
                // 会话开头写的关键诊断（例如 game data: 探针结果）裁掉。
                let _ = std::fs::write(path.with_extension("log.old"), &bytes);
                let _ = std::fs::write(path, &bytes[start..]);
                rotated = true;
            }
        }
    }
    // 轮转重写了同一个文件（同一个 inode），已打开的句柄仍然有效；只有路径换了
    // （例如 panic 用别的日志）才重新打开。
    let mut handle = LOG_FILE.lock().unwrap_or_else(|poison| poison.into_inner());
    let needs_open = handle
        .as_ref()
        .is_none_or(|(known, _)| known.as_path() != path);
    if needs_open {
        *handle = OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .ok()
            .map(|file| (path.to_path_buf(), file));
    }
    if let Some((_, file)) = handle.as_mut() {
        let _ = writeln!(file, "{message}");
        if rotated {
            let bootstrap = SESSION_BOOTSTRAP
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            if !bootstrap.is_empty() {
                let _ = writeln!(file, "{}", *bootstrap);
            }
            let headers = SESSION_HEADERS
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            for (_, header) in headers.iter() {
                let _ = writeln!(file, "{header}");
            }
        }
    }
}

/// 每个频道 worker 的心跳（单调毫秒）。worker 在每拍循环开头刷新；采集线程
/// 用它判断「队列在丢包但 worker 已经很久没推进」，定位卡死。
static CHANNEL_HEARTBEAT_MS: [AtomicU64; 4] = [
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
];
/// worker 当前所处的阶段编号（见 [`channel_stage_name`]）。卡死时写进日志。
static CHANNEL_STAGE: [AtomicU8; 4] = [
    AtomicU8::new(0),
    AtomicU8::new(0),
    AtomicU8::new(0),
    AtomicU8::new(0),
];
/// 已经为某个频道写过「stalled」告警；worker 恢复推进时由 worker 自己写恢复行。
static CHANNEL_STALL_REPORTED: [AtomicBool; 4] = [
    AtomicBool::new(false),
    AtomicBool::new(false),
    AtomicBool::new(false),
    AtomicBool::new(false),
];
/// 上次写 stalled 告警的单调毫秒：卡着不恢复时每 30 秒补一行。
static CHANNEL_STALL_LOG_MS: [AtomicU64; 4] = [
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
];

fn monotonic_ms() -> u64 {
    static ORIGIN: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    ORIGIN.get_or_init(Instant::now).elapsed().as_millis() as u64
}

fn channel_stage(channel: Channel, stage: u8) {
    CHANNEL_STAGE[channel as usize].store(stage, Ordering::Relaxed);
}

fn channel_heartbeat(channel: Channel, stage: u8) {
    let slot = channel as usize;
    CHANNEL_STAGE[slot].store(stage, Ordering::Relaxed);
    CHANNEL_HEARTBEAT_MS[slot].store(monotonic_ms().max(1), Ordering::Relaxed);
}

fn channel_stage_name(stage: u8) -> &'static str {
    match stage {
        1 => "event-reset",
        2 => "clear-hud",
        3 => "push-audio",
        4 => "hud-update",
        5 => "open-channel",
        6 => "suspend-reset",
        7 => "vehicle-reset",
        _ => "loop",
    }
}

/// 采集线程在看门狗检查时调用：worker 心跳超过 `stall_ms` 没刷新就写一行
/// stalled 日志（之后每 30 秒补一行，直到 worker 恢复）。只在队列真的在丢包
/// （也就是 worker 没在消费）时才会走到这里。
fn report_channel_stall(
    channel: Channel,
    log: &Path,
    now_ms: u64,
    dropped: u64,
    stall_ms: u64,
) {
    let slot = channel as usize;
    let heartbeat = CHANNEL_HEARTBEAT_MS[slot].load(Ordering::Relaxed);
    if heartbeat == 0 || now_ms.saturating_sub(heartbeat) < stall_ms {
        return;
    }
    let already = CHANNEL_STALL_REPORTED[slot].swap(true, Ordering::Relaxed);
    let last_log = CHANNEL_STALL_LOG_MS[slot].load(Ordering::Relaxed);
    if already && now_ms.saturating_sub(last_log) < 30_000 {
        return;
    }
    CHANNEL_STALL_LOG_MS[slot].store(now_ms, Ordering::Relaxed);
    let stage = CHANNEL_STAGE[slot].load(Ordering::Relaxed);
    let stalled_for = now_ms.saturating_sub(heartbeat) / 1000;
    record(
        log,
        &format!(
            "{} channel stalled: worker made no progress for {stalled_for}s (stage={}, dropped={dropped})",
            channel.id(),
            channel_stage_name(stage),
        ),
    );
}

/// worker 心跳超过这么久没刷新、且队列还在丢包，就认为该频道 worker 卡死。
const CHANNEL_STALL_MS: u64 = 8_000;

#[derive(Clone)]
struct AudioPacket {
    /// `views[0]` 是下混 mid，其余是原始声道（上游 protocol 2 保留原生布局）。
    views: Vec<Arc<[f32]>>,
    end: f64,
    discontinuity: bool,
    sequence: u64,
    /// 这一包的采样率。端点原生率，识别线程按它换算窗口长度和节奏。
    rate: u32,
    /// 端点原生混音格式的 WAVE Channel Mask（0 = Unknown）。
    channel_mask: u32,
}

fn capture_audio(
    pid: u32,
    mut queues: Vec<(Channel, Arc<LatestQueue<AudioPacket>>)>,
    enabled: &AtomicU8,
    controls: &LiveControls,
    log: &Path,
) {
    let mut samples = Vec::new();
    let mut sequence = 0u64;
    let mut last_error = String::new();
    // Consecutive failed (re)starts. Reset as soon as a capture comes up, so
    // only a flapping device backs off; a one-off glitch still retries fast.
    let mut attempt: u32 = 0;
    loop {
        let result: Result<()> = (|| {
            let capture = audio::Capture::start(pid)?;
            last_error.clear();
            attempt = 0;
            record(
                log,
                &format!(
                    "WASAPI process loopback ready (PID {pid}, {} Hz, {} ch, mask 0x{:x}, views mid+{} raw)",
                    capture.rate(),
                    capture.channels(),
                    capture.channel_mask(),
                    capture.channels(),
                ),
            );
            'capture: while !queues.is_empty() {
                if controls.stopping() {
                    break 'capture;
                }
                while let Some(packet) = capture.read(&mut samples)? {
                    if controls.stopping() {
                        break 'capture;
                    }
                    sequence = sequence.wrapping_add(1);
                    if enabled.load(Ordering::Relaxed) == 0 {
                        continue;
                    }
                    let packet = AudioPacket {
                        views: packet
                            .views
                            .iter()
                            .map(|view| Arc::from(view.as_slice()))
                            .collect(),
                        end: packet.end,
                        discontinuity: packet.discontinuity,
                        sequence,
                        rate: packet.rate,
                        channel_mask: capture.channel_mask(),
                    };
                    queues.retain(|(channel, queue)| {
                        if !is_enabled(enabled, *channel) {
                            return true;
                        }
                        // 通道线程已经结束了（关闭或崩溃），没人再取音频。
                        if queue.is_closed() {
                            return false;
                        }
                        match queue.push(packet.clone()) {
                            Pushed::Kept => true,
                            // 匹配线程落后了：丢的是**最旧**的一包，最新的留下来。
                            // 上游也是这个语义（只识别最新的窗），否则识别永远在
                            // 补历史，越补越晚。记账，每 200 包写一行日志。
                            Pushed::DroppedOldest => {
                                let dropped = crate::runtime_status::note_drop(*channel);
                                if dropped == 1 || dropped % 200 == 0 {
                                    record(
                                        log,
                                        &format!(
                                            "dropped {dropped} {} audio packets (keeping the newest)",
                                            channel.id()
                                        ),
                                    );
                                }
                                report_channel_stall(
                                    *channel,
                                    log,
                                    monotonic_ms(),
                                    dropped,
                                    CHANNEL_STALL_MS,
                                );
                                true
                            }
                        }
                    });
                }
                capture.wait()?;
            }
            Ok(())
        })();
        let Err(error) = result else { return };
        let error = error.to_string();
        if error != last_error {
            record(log, &format!("WASAPI capture interrupted: {error}"));
            last_error = error;
        }
        // Make a restarted capture distinguishable from the previous stream.
        sequence = sequence.wrapping_add(1);
        // Back off 1s,2s,3s,4s, then hold at 5s while the device keeps failing,
        // the same ramp WASAPI's own reconnect uses. Without it a device that
        // disappears (unplugged headset, driver reset) spins a full open attempt
        // every three seconds forever.
        attempt = attempt.saturating_add(1).min(5);
        let wait = Duration::from_secs(u64::from(attempt));
        record(
            log,
            &format!("WASAPI capture restart {attempt} in {}s", wait.as_secs()),
        );
        thread::sleep(wait);
    }
}

/// 最近看到的对话位置（话题 -> 上次看到的位置与时刻）。同一句录音可以挂在多个
/// 话题下（几种开场共用同一句回应）：按「上一句在哪场对话的哪个位置」把句子接回
/// 正在进行的对话，避免把同一场对话拆成两组。太久没动的话题忘掉，下一场对话
/// 重新认起。
const NPC_TOPIC_MEMORY: Duration = Duration::from_secs(30);

#[derive(Default)]
struct NpcTopicMemory {
    topics: Vec<(u32, usize, Instant)>,
}

impl NpcTopicMemory {
    /// 给这条录音挑一个对话位置 `(topic, position, opens)`：优先接上是同一场
    /// 对话上一句所在的话题（位置正好 +1），其次选最近出现的那个话题，都不行
    /// 就用目录里的第一个位置。只读，不改记忆（给历史句查所属话题用）。
    fn resolve(
        &self,
        stream: &Stream,
        audio_id: &str,
        now: Instant,
    ) -> Option<(u32, usize, bool)> {
        let placements = stream.conversation_placements(audio_id)?;
        let mut best: Option<(bool, Instant, std::cmp::Reverse<usize>, (u32, usize, bool))> =
            None;
        for (index, &placement) in placements.iter().enumerate() {
            let (topic, position, _) = placement;
            let Some(&(_, last_position, at)) = self
                .topics
                .iter()
                .find(|(known, _, _)| *known == topic)
                .filter(|(_, _, at)| now.saturating_duration_since(*at) <= NPC_TOPIC_MEMORY)
            else {
                continue;
            };
            let continues = position > 0 && last_position + 1 == position;
            let key = (continues, at, std::cmp::Reverse(index));
            if best
                .as_ref()
                .is_none_or(|(best_continues, best_at, best_index, _)| {
                    key > (*best_continues, *best_at, *best_index)
                })
            {
                best = Some((continues, at, std::cmp::Reverse(index), placement));
            }
        }
        Some(
            best.map(|(_, _, _, placement)| placement)
                .unwrap_or(placements[0]),
        )
    }

    /// 给当前/附近的句子挑位置，并记下这场对话进行到哪个位置。
    fn placement(
        &mut self,
        stream: &Stream,
        audio_id: &str,
        now: Instant,
    ) -> Option<(u32, usize, bool)> {
        let chosen = self.resolve(stream, audio_id, now)?;
        self.topics
            .retain(|(_, _, at)| now.saturating_duration_since(*at) <= NPC_TOPIC_MEMORY);
        if let Some(entry) = self.topics.iter_mut().find(|(known, _, _)| *known == chosen.0) {
            entry.1 = chosen.1;
            entry.2 = now;
        } else {
            self.topics.push((chosen.0, chosen.1, now));
        }
        Some(chosen)
    }
}

/// 记下这句 NPC 字幕最后一次「正在说」的时刻（按 audio_id + cue.start 定位）。
/// 停止刷新后仍按朗读停留时间保持点亮（见 `npc_line_lit`）。
fn remember_npc_lit(
    lit: &mut Vec<((String, f64), Instant)>,
    audio_id: &str,
    start: f64,
    now: Instant,
) {
    // 朗读停留最长 7 秒：超过 30 秒的旧记录顺手清掉，列表不会一直涨。
    lit.retain(|(_, at)| now.saturating_duration_since(*at) <= Duration::from_secs(30));
    if let Some(entry) = lit
        .iter_mut()
        .find(|((id, known), _)| id == audio_id && (*known - start).abs() <= 0.05)
    {
        entry.1 = now;
    } else {
        lit.push(((audio_id.to_owned(), start), now));
    }
}

/// 这句刚说完的 NPC 字幕是否还在朗读停留时间内（保持点亮，看得清再压暗）。
fn npc_line_lit(
    lit: &[((String, f64), Instant)],
    audio_id: &str,
    start: f64,
    cue: &crate::radio::Cue,
    now: Instant,
) -> bool {
    lit.iter()
        .find(|((id, known), _)| id == audio_id && (*known - start).abs() <= 0.05)
        .is_some_and(|(_, at)| {
            now.saturating_duration_since(*at) <= crate::caption_timing::reading_time(cue)
        })
}

/// 挂起 / 事件重置时立刻清掉这个频道在 HUD 上的字幕与派生状态。
fn clear_channel_hud(shared: &Mutex<Hud>, channel: Channel) {
    let Ok(mut hud) = shared.lock() else {
        return;
    };
    let slot = channel as usize;
    hud.captions[slot] = None;
    hud.companions[slot].clear();
    hud.secondary[slot].clear();
    hud.numbers[slot] = CaptionNumbers::default();
    if channel == Channel::Music {
        hud.lyrics = None;
    }
    if channel == Channel::Police {
        hud.police = None;
        hud.police_upstream = None;
        hud.police_broadcasts.reset();
    }
}

fn match_audio(
    mut stream: Stream,
    channel: Channel,
    queue: &LatestQueue<AudioPacket>,
    shared: &Mutex<Hud>,
    controls: &LiveControls,
    log: &Path,
    media_hint: &Mutex<Option<MediaHint>>,
) -> Result<bool> {
    let clock = audio::Clock::new()?;
    let mut previous = None::<(u64, f64)>;
    // 上一次收到包时的墙钟时刻。断流看的是「多久没收到包」，不是包里那个
    // 时间戳——包迟到时戳也旧，用它判断会把每一次排队都当成断流。
    let mut last_arrival = Instant::now();
    // C01：断流边沿锁存。一次持续断流只在边沿做一次完整重置（清声学段/字幕/
    // 警情事实），恢复首个包才重新武装；否则每 25ms 一拍都会重复 reset、重复
    // 记 gap、重复清事实。
    let mut disconnected = false;
    // 短暂断流只重置声学时已经保留事实；持续超过宽限期才清一次事实。
    let mut gap_forgotten = false;
    let mut stats = AudioStats::new(stream.attempted_windows());
    let mut last_audio_id = None;
    // 电台最近一次记过日志的那一句（`audio_id@cue.start`）。
    let mut last_radio_line: Option<String> = None;
    // 电台「锁着却没有字幕」诊断的上一次 key（audio_id + 位置每 5 秒一档）。
    let mut last_locked_cue: Option<(String, i64)> = None;
    // 电台最近一次记过「没匹配上」日志的 entry hash。
    let mut last_unmatched_radio: Option<u32> = None;
    // 电台接收器表诊断（只在电台/音乐频道）：上一次记录的 key 与时刻。key 不含
    // 播放进度，只有接收器 / 曲目 / 命中结果变化时才记；包一层 Option 让第一次
    // 检查（哪怕表一开始就是 unavailable）也能落一行。站台表通了之后，路过的
    // 车辆/店面收音机会让「在收的接收器」一直变（4.38 日志里 5 秒节流仍占了
    // 17% 的日志量），所以变化日志压到 30 秒一次。
    const STATION_PROBE_CHECK: Duration = Duration::from_millis(250);
    const STATION_PROBE_LOG_EVERY: Duration = Duration::from_secs(30);
    let mut last_station_probe: Option<Option<Vec<(u32, u32, u32, Option<String>)>>> = None;
    let mut next_station_probe = Instant::now();
    let mut last_station_probe_log: Option<Instant> = None;
    let mut report_at = Instant::now() + Duration::from_secs(4);
    let slot = channel as usize;
    let mut card_at = Instant::now();
    // 上一拍采样到的追捕状态：用来抓「追捕彻底结束」的边沿（星级和警情分数都归零）。
    let mut last_pursuit = false;
    // 上一张警情卡所属的警情轮次：换轮（新一轮警情）时上一轮的警频字幕不再
    // 属于当前报告，要一起清掉。
    let mut last_incident_epoch: Option<String> = None;
    // 队列溢出（丢最旧、留最新）的累计数；每 30 秒报一次增量，
    // 这样「采集跟不上」和「识别跟不上」在日志里能分开看。
    let mut dropped_reported = 0u64;
    let mut stable = StableCaption::default();
    let mut npc_speakers = crate::npc_speakers::NpcSpeakerNumbers::default();
    let mut npc_groups = crate::npc_speakers::NpcGroups::default();
    let mut npc_topics = NpcTopicMemory::default();
    // 主对话最近一次的话题与时刻：当前句暂时不在屏上（句间停顿）时沿用，
    // 让同一场对话的上下文照常留着。
    let mut last_main_topic: Option<(u32, Instant)> = None;
    // 主对话组里正在说 / 刚说完的句子最后一次还在说的时刻（按 audio_id +
    // cue.start 定位）：停下后按朗读停留时间保持点亮，再压暗。
    let mut npc_lit: Vec<((String, f64), Instant)> = Vec::new();
    // 最近几拍探针的（是否新鲜, 语音条数, 带身份条数, 能对上字幕库的条数, 当前话题），
    // 写进日志便于排查编号缺失与漏字幕。
    let mut npc_probe_log: Vec<(bool, usize, usize, usize, Option<u32>)> = Vec::new();
    let mut npc_log_at = Instant::now() + Duration::from_secs(2);
    // `npc probe` 日志只在状态变化时写；状态一直不变时最多 10 秒补一行心跳，
    // 免得空闲时每 2 秒重复一行把日志轮转掉。
    const NPC_PROBE_HEARTBEAT: Duration = Duration::from_secs(10);
    let mut last_npc_probe: Option<String> = None;
    let mut npc_probe_logged_at = Instant::now();
    // 探针快照 250 ms 才更新一次，NPC 循环约 25 ms 一拍：按 `snapshot.updated`
    // 缓存 `game_extra_captions` 的结果，快照没换（或已过期）就不重新对身份/查 cue。
    let mut npc_mapped_ready = false;
    let mut npc_mapped_updated: Option<Instant> = None;
    let mut npc_mapped_captions: Vec<crate::radio::NearbyCaption> = Vec::new();
    let mut timing = SubtitleTiming::default();
    // 打开流时已经按当前配置设过一遍，所以这里先记下生效值；只有热更新真的
    // 改了模式或首句开关时才重新写头，不每拍打印。
    let mut effective_npc: Option<(NpcMode, bool)> = (channel == Channel::Npc).then(|| {
        (
            npc_mode_from(controls.npc_mode.load(Ordering::Relaxed)),
            controls.npc_completion_startup.load(Ordering::Relaxed),
        )
    });
    // 同理：空闲关门秒数与媒体滤波也只在热更新真的改变时下发，避免每拍
    // 都去碰状态。
    let mut effective_idle: Option<u8> =
        (channel == Channel::Police).then(|| controls.police_idle_seconds.load(Ordering::Relaxed));
    // 警频显示范围：初始留空，第一拍就把设置里的值下发下去（默认是「只在追捕期间」，
    // 但用户可能一启动就选了「总是」）。
    let mut effective_trigger: Option<crate::settings::PoliceTrigger> = None;
    let mut effective_media_filter: Option<bool> =
        matches!(channel, Channel::Radio | Channel::Music)
            .then(|| controls.media_stereo_filter.load(Ordering::Relaxed));
    // 事件边沿 / 游戏状态挂起的本地已见序号。
    let mut last_reset_seq = game_data::event_reset().0;
    let mut last_vehicle_seq = game_data::vehicle_event_seq();
    let mut game_suspended_local = false;
    while is_enabled(&controls.enabled, channel) {
        channel_heartbeat(channel, 0);
        if CHANNEL_STALL_REPORTED[slot].swap(false, Ordering::Relaxed) {
            record(
                log,
                &format!("{} channel recovered after stall", channel.id()),
            );
        }
        // 事件边沿：死亡 / 重生 / 存档（硬重置）与上下车（电台/音乐软重置）。
        let (reset_seq, reset_code) = game_data::event_reset();
        if reset_seq != last_reset_seq {
            last_reset_seq = reset_seq;
            let reset_at = Instant::now();
            let reason = game_data::reset_reason_name(reset_code);
            record(
                log,
                &format!("{} game event reset begin: {reason}", channel.id()),
            );
            channel_stage(channel, 1);
            // 存档（save_done）不是音频断点：声音没断、警情事实也没过期。
            // 硬重置会把屏幕上的字幕和警情卡一起抹掉，而游戏每隔一两分钟就
            // 自动存一次档——那样每次存档都会让正在播的电台/警频字幕和警情卡
            // 凭空消失（4.41 日志里 120 次存档重置）。只有死亡 / 重生（真正的
            // 场景切换）才清。
            if game_data::reset_clears_display(reset_code) {
                stream.reset();
                channel_stage(channel, 2);
                clear_channel_hud(shared, channel);
            } else {
                stream.reset_acoustic();
            }
            channel_stage(channel, 0);
            record(
                log,
                &format!(
                    "{} game event reset: {reason} ({} ms)",
                    channel.id(),
                    reset_at.elapsed().as_millis()
                ),
            );
        }
        let vehicle_seq = game_data::vehicle_event_seq();
        if vehicle_seq != last_vehicle_seq {
            last_vehicle_seq = vehicle_seq;
            if matches!(channel, Channel::Radio | Channel::Music) {
                channel_stage(channel, 7);
                stream.reset_acoustic();
                clear_channel_hud(shared, channel);
                channel_stage(channel, 0);
                record(log, &format!("{} vehicle event: soft reset", channel.id()));
            }
        }
        // 暂停 / 加载 / 过场 / 死亡等：挂起识别并清掉当前字幕。
        let (game_suspended, game_suspended_hard) = game_audio::game_suspended();
        if game_suspended {
            if !game_suspended_local {
                game_suspended_local = true;
                channel_stage(channel, 6);
                if game_suspended_hard {
                    stream.reset();
                } else {
                    stream.reset_acoustic();
                }
                clear_channel_hud(shared, channel);
                channel_stage(channel, 0);
                record(
                    log,
                    &format!(
                        "{} suspended by game state (hard={game_suspended_hard})",
                        channel.id()
                    ),
                );
            }
            // 挂起期间不识别，但照样把队列里积压的包取出来丢掉：否则队列攒到
            // hard_cap 后每来一包就记一次丢包（状态里的 drops 和日志里的
            // `dropped N audio packets` 刷屏），恢复后还要把挂起前几十秒的旧
            // 音频喂给识别器（late 计数暴涨、真正的新音频被拖后）。
            match queue.pop_timeout(Duration::from_millis(25)) {
                Popped::Closed => return Ok(false),
                _ => {}
            }
            continue;
        } else if game_suspended_local {
            game_suspended_local = false;
            stream.reset_acoustic();
            record(
                log,
                &format!("{} resumed from game state suspension", channel.id()),
            );
        }
        // Notices are one-shot facts about the stream (bank unavailable, reset
        // stingers ready, ...). Drain them every tick, not just once at open, or
        // the non-police channels never log the ones raised after startup.
        for notice in stream.take_notices() {
            record(log, &notice);
        }
        if channel == Channel::Police {
            let idle = controls.police_idle_seconds.load(Ordering::Relaxed);
            if effective_idle != Some(idle) {
                effective_idle = Some(idle);
                stream.set_police_idle_seconds(idle);
                crate::trace::debug(
                    "session.settings",
                    serde_json::json!({
                        "channel": channel.id(),
                        "setting": "police_idle_seconds",
                        "value": idle,
                    }),
                );
            }
            // 警频显示范围（只在追捕期间 / 连环境警情一起）。
            let trigger = police_trigger_from(controls.police_trigger.load(Ordering::Relaxed));
            if effective_trigger != Some(trigger) {
                effective_trigger = Some(trigger);
                stream.set_police_trigger(trigger);
                record(
                    log,
                    &format!(
                        "police trigger effective: {}",
                        match trigger {
                            crate::settings::PoliceTrigger::Auto => "auto",
                            crate::settings::PoliceTrigger::WantedOnly => "wanted-only",
                            crate::settings::PoliceTrigger::Always => "always",
                        }
                    ),
                );
            }
        } else if matches!(channel, Channel::Radio | Channel::Music) {
            let enabled = controls.media_stereo_filter.load(Ordering::Relaxed);
            if effective_media_filter != Some(enabled) {
                effective_media_filter = Some(enabled);
                stream.set_media_stereo_filter(enabled);
            }
        } else if channel == Channel::Npc {
            let mode = npc_mode_from(controls.npc_mode.load(Ordering::Relaxed));
            let startup = controls.npc_completion_startup.load(Ordering::Relaxed);
            if effective_npc.map(|(m, _)| m) != Some(mode) {
                stream.set_npc_mode(mode);
            }
            // 补全模式的额外首句探测（实验开关）：只在值真的变化时才会作废
            // 在途的首句任务，重复下发同一个值不会打断正在算的首句。
            stream.set_completion_startup(startup);
            if effective_npc != Some((mode, startup)) {
                effective_npc = Some((mode, startup));
                let header = session_header_with_probe(&stream);
                record(
                    log,
                    &format!(
                        "npc config effective: {} session header: {header}",
                        channel.id()
                    ),
                );
                store_session_header(channel, format!("HearClear session header: {header}"));
            }
        }
        // A gap means the audio after it cannot be attributed to the lines that
        // were on screen, so their reading deadlines stop counting from there.
        let mut gapped = false;
        // The offset changed this tick, so anything on screen is stale.
        let mut reframed = false;
        match queue.pop_timeout(Duration::from_millis(25)) {
            Popped::Item(packet) => {
                let arrival_gap_ms = last_arrival.elapsed().as_millis();
                last_arrival = Instant::now();
                let resumed = disconnected;
                disconnected = false;
                gap_forgotten = false;
                // 迟到的包也要喂给识别器。丢掉它等于把警频那句的中间挖空：
                // 匹配线程一旦跟不上采集，最先被丢的就是识别最需要的音频。
                // 这里只记账，不丢音频。
                if clock.now() - packet.end > 0.25 {
                    stats.late += 1;
                }
                let mid = packet.views.first().map(Arc::as_ref).unwrap_or(&[]);
                let start = packet.end - mid.len() as f64 / f64::from(packet.rate);
                // 采集采样率以端点原生率为准。第一个包到达时按真实采样率
                // 重算窗口长度和查询节奏，之前按 44.1k 估的数全部作废。
                stream.set_capture_rate(packet.rate)?;
                // A full matcher queue drops packets. Continuous timestamps are
                // the same stream; only a real time jump starts over.
                let jumped = packet.discontinuity
                    || previous.is_some_and(|(_, end)| (start - end).abs() > 0.15);
                if jumped && !resumed {
                    stats.gaps += 1;
                    // 短暂跳变只作废声学证据；已确认的警情事实保留。
                    stream.reset_acoustic();
                    gapped = true;
                }
                if resumed {
                    // 恢复首包：这一条是本次断流的同一次边沿（断流期间已经完整
                    // 重置过）；首个包上的 discontinuity 标志不再重复触发 reset。
                    record(
                        log,
                        &format!(
                            "{} capture resume (sequence={}, packet_end={:.3}, arrival_gap_ms={arrival_gap_ms}, discontinuity={})",
                            channel.id(),
                            packet.sequence,
                            packet.end,
                            packet.discontinuity
                        ),
                    );
                    crate::trace::emit(
                        "capture.resume",
                        serde_json::json!({
                            "channel": channel.id(),
                            "packet_sequence": packet.sequence,
                            "packet_end": packet.end,
                            "arrival_gap_ms": arrival_gap_ms as u64,
                            "discontinuity": packet.discontinuity,
                            "audio_time": packet.end,
                        }),
                    );
                }
                stats.packet(mid);
                crate::runtime_status::note_level(level_db(mid));
                let view_refs: Vec<&[f32]> = packet.views.iter().map(Arc::as_ref).collect();
                if channel == Channel::Npc {
                    let hint = media_hint.lock().ok().and_then(|slot| slot.clone());
                    stream.set_media_hint(hint);
                }
                stream.apply_game_audio(&game_audio::snapshot(), packet.end);
                if channel == Channel::Radio {
                    if let Some((entry, stream_hash, duration)) = stream.take_unmatched_radio() {
                        // 电台在播但电台库里对不上：每条 entry 记一行，看是哪个电台的什么内容漏了。
                        if last_unmatched_radio != Some(entry) {
                            last_unmatched_radio = Some(entry);
                            record(
                                log,
                                &format!(
                                    "radio unmatched: entry=0x{entry:08X} stream=0x{stream_hash:08X} duration={duration:.2}s"
                                ),
                            );
                        }
                    }
                }
                if matches!(channel, Channel::Radio | Channel::Music)
                    && Instant::now() >= next_station_probe
                {
                    next_station_probe = Instant::now() + STATION_PROBE_CHECK;
                    let (key, text) = stream.station_diagnostic();
                    let due = last_station_probe_log
                        .is_none_or(|at| at.elapsed() >= STATION_PROBE_LOG_EVERY);
                    if last_station_probe.as_ref() != Some(&key) && due {
                        last_station_probe = Some(key);
                        last_station_probe_log = Some(Instant::now());
                        record(
                            log,
                            &format!("game probe: stations [{}] {}", channel.id(), text),
                        );
                    }
                }
                let match_start = Instant::now();
                channel_stage(channel, 3);
                stream.push_views_layout(
                    &view_refs,
                    packet.end,
                    (packet.channel_mask != 0).then_some(packet.channel_mask),
                )?;
                if matches!(channel, Channel::Radio | Channel::Music) {
                    let hint = stream.media_hint_snapshot();
                    if let Ok(mut slot) = media_hint.lock() {
                        *slot = hint;
                    }
                }
                crate::runtime_status::note_match(match_start.elapsed());
                channel_stage(channel, 0);
                previous = Some((packet.sequence, packet.end));
            }
            Popped::Timeout => {
                // 断流看的是「多久没收到包」，不是包里那个时间戳：包迟到时，
                // 戳仍然是旧的，用它判断会把每一次排队都当成断流。
                let quiet = last_arrival.elapsed();
                if !disconnected && quiet > Duration::from_millis(250) {
                    disconnected = true;
                    gap_forgotten = false;
                    let gap_ms = quiet.as_millis();
                    let (last_sequence, last_packet_end) = previous
                        .map(|(sequence, end)| (Some(sequence), Some(end)))
                        .unwrap_or((None, None));
                    stats.gaps += 1;
                    previous = None;
                    // 短暂断流：只作废在途声学证据，已确认的警情事实与卡片保留。
                    stream.reset_acoustic();
                    gapped = true;
                    record(
                        log,
                        &format!(
                            "{} capture gap (arrival_gap_ms={gap_ms}, last_sequence={last_sequence:?}, last_packet_end={last_packet_end:?}): acoustic reset, facts kept",
                            channel.id()
                        ),
                    );
                    crate::trace::emit(
                        "capture.gap",
                        serde_json::json!({
                            "channel": channel.id(),
                            "reason": "timeout",
                            "arrival_gap_ms": gap_ms as u64,
                            "last_sequence": last_sequence,
                            "last_packet_end": last_packet_end,
                            "facts_cleared": false,
                            "caption_cleared": true,
                            "acoustic_reset": true,
                        }),
                    );
                } else if disconnected && !gap_forgotten && quiet >= Duration::from_secs(5) {
                    // 持续断流超过宽限期：清一次事实并显示退场，只发生一次。
                    gap_forgotten = true;
                    let gap_ms = quiet.as_millis();
                    stream.reset();
                    gapped = true;
                    record(
                        log,
                        &format!(
                            "{} capture gap extended (arrival_gap_ms={gap_ms}): facts cleared once",
                            channel.id()
                        ),
                    );
                    crate::trace::emit(
                        "capture.gap",
                        serde_json::json!({
                            "channel": channel.id(),
                            "reason": "long_gap",
                            "arrival_gap_ms": gap_ms as u64,
                            "facts_cleared": channel == Channel::Police,
                            "caption_cleared": true,
                            "acoustic_reset": true,
                            "audio_time": serde_json::Value::Null,
                        }),
                    );
                }
            }
            Popped::Closed => return Ok(false),
        }
        let clock_now = clock.now();
        // 字幕跟着音频走，不跟着墙钟走。匹配线程落后时墙钟已经跑到音频前面，
        // 照墙钟取字幕会越过它该在的那一句；用最后喂进去的音频时刻对齐。
        let audio_now = previous.map(|(_, end)| end).unwrap_or(clock_now);
        let offset = controls.offsets[slot].load(Ordering::Relaxed);
        let lead = offset.max(0);
        if timing.lead != lead {
            timing.lead = lead;
            timing.events.clear();
            stable = StableCaption::default();
            npc_groups.reset();
            npc_speakers.reset();
            // A new offset moves every cue, so a police line still on screen no
            // longer describes this moment. Upstream drops the reading hold for
            // the same reason, and it is handled where the feed is written.
            if channel == Channel::Police {
                reframed = true;
            }
        }
        let lead_seconds = f64::from(lead) / 1000.0;
        let observed = if channel == Channel::Music {
            SubtitleFrame {
                lyrics: stream.lyrics_with_lead(audio_now, lead_seconds),
                ..SubtitleFrame::default()
            }
        } else if channel == Channel::Police {
            let (broadcast, partner) = stream.police_broadcasts(audio_now, lead_seconds);
            SubtitleFrame {
                broadcast,
                partner,
                ..SubtitleFrame::default()
            }
        } else {
            SubtitleFrame {
                caption: stream.caption_with_lead(audio_now, lead_seconds),
                ..SubtitleFrame::default()
            }
        };
        let SubtitleFrame {
            caption: recognized,
            broadcast,
            partner,
            lyrics,
        } = timing.display(clock_now, offset, observed);
        let recognized =
            recognized.or_else(|| broadcast.as_ref().map(|entry| entry.caption.clone()));
        let mut current = if channel == Channel::Music {
            None
        } else {
            let history_mode = if controls.keep_caption_history.load(Ordering::Relaxed) {
                CaptionHistory::Keep
            } else {
                CaptionHistory::Clear
            };
            stable.present(recognized.clone(), clock_now, channel, history_mode)
        };
        if lyrics.as_ref().is_some_and(|lyrics| lyrics.active) {
            stats.had_caption = true;
        }
        // 电台：锁着某条录音却没有字幕可显示时，隔一会儿记一行——这条录音的 cue
        // 覆盖到哪、槽位报的位置是多少。分清「在两句之间的空档」和「这条根本没 cue
        // / 时间轴对不上」（匹配错了或库里缺文本）。
        if channel == Channel::Radio && current.is_none() {
            if let Some((audio_id, position, cues, first, last)) =
                stream.locked_cue_summary(audio_now)
            {
                let key = (audio_id.clone(), (position / 5.0).floor() as i64);
                if last_locked_cue.as_ref() != Some(&key) {
                    last_locked_cue = Some(key);
                    record(
                        log,
                        &format!(
                            "radio locked without cue: audio_id={audio_id} pos={position:.1}s cues={cues} span={first:.1}..{last:.1}s"
                        ),
                    );
                }
            }
        }
        if let Some(current) = &current {
            stats.had_caption = true;
            if last_audio_id.as_ref() != Some(&current.audio_id) {
                record(
                    log,
                    &format!(
                        "{} caption matched (audio_id={})",
                        channel.id(),
                        current.audio_id
                    ),
                );
                last_audio_id = Some(current.audio_id.clone());
            }
            // 电台换句也记一行：时间轴 + 文本摘录。和叠加层的 `HUD radio caption`
            // 对照，就能看出电台字幕是没送到 HUD、没被叠加层取到，还是没上屏。
            if channel == Channel::Radio {
                let key = format!("{}@{:.2}", current.audio_id, current.cue.start);
                if last_radio_line.as_deref() != Some(key.as_str()) {
                    last_radio_line = Some(key);
                    let text = if current.cue.translation.trim().is_empty() {
                        &current.cue.source
                    } else {
                        &current.cue.translation
                    };
                    let excerpt: String = text.chars().take(24).collect();
                    record(
                        log,
                        &format!(
                            "radio caption line: audio_id={} cue={:.2}-{:.2}s pos={:.2}s text={excerpt:?}",
                            current.audio_id, current.cue.start, current.cue.end, audio_now,
                        ),
                    );
                }
            }
        }
        let now = Instant::now();
        let mut upstream = None;
        let mut upstream_sampled = false;
        let mut wanted_cleared = false;
        let mut pursuit_ended = false;
        let mut incident_changed = false;
        let card = if channel == Channel::Police && now >= card_at {
            card_at = now + Duration::from_millis(100);
            Some({
                wanted_cleared = stream.set_wanted_stars(crate::wanted::player_stars());
                // 追捕结束（星级与警情分数都归零）是另一个边沿：消星时只收卡片，
                // 播报还要撑到追捕真正结束（围捕/逃脱通报就在消星之后）。
                let pursuit = crate::wanted::pursuit_active();
                pursuit_ended = std::mem::replace(&mut last_pursuit, pursuit) && !pursuit;
                // 方案 V2 §5.2 / D17：字幕不再参与事实的寿命推导。警频在屏上多久、
                // 重播几遍都只影响字幕本身，卡片只跟随事实自己的生命周期。
                upstream = stream.police_upstream(audio_now);
                upstream_sampled = true;
                // 只有标题、没有正文的卡（刚开一轮的纯阶段事实）先不上屏：
                // 看起来像「什么都没收到」。等第一条有内容的播报再出现；
                // 结束摘要（「各单位撤回」这类自动收起的卡）照常显示。
                let shown = stream
                    .police_display(audio_now)
                    .filter(|card| card.has_body() || card.is_collapsing());
                if let Some(shown) = &shown {
                    if last_incident_epoch.as_deref() != Some(shown.incident_epoch.as_str()) {
                        // 换了一轮警情：上一轮的警频行不再属于当前报告，清掉。
                        incident_changed = last_incident_epoch.is_some();
                        last_incident_epoch = Some(shown.incident_epoch.clone());
                    }
                }
                shown
            })
        } else {
            None
        };
        {
            channel_stage(channel, 4);
            let mut hud = shared.lock().map_err(|_| "HUD state unavailable")?;
            hud.audio_clock = audio_now;
            if channel == Channel::Police {
                // A gap invalidates the lines that were up: nothing after it can
                // confirm them, so their reading deadlines stop counting. The
                // same holds when the offset moved under them.
                if gapped || reframed {
                    hud.police_broadcasts.reset();
                }
                if incident_changed {
                    // 新一轮警情：上一轮的警频字幕不再属于当前报告。
                    hud.police_broadcasts.reset();
                }
                police_feed::observe(&mut hud.police_broadcasts, broadcast, now);
                police_feed::observe(&mut hud.police_broadcasts, partner, now);
            }
            let mut companions = stable.history();
            let mut secondary = Vec::new();
            let mut numbers = CaptionNumbers::default();
            let mut npc_group_detail: Vec<String> = Vec::new();
            if channel == Channel::Npc {
                let snapshot = game_audio::snapshot();
                let max_other_groups = usize::from(
                    controls
                        .npc_nearby_lines
                        .load(Ordering::Relaxed)
                        .min(crate::npc_speakers::MAX_OTHER_GROUPS as u8),
                );
                let nearby_on = max_other_groups > 0;
                let same = |left: &Caption, right: &Caption| {
                    left.audio_id == right.audio_id
                        && (left.cue.start - right.cue.start).abs() <= 0.05
                };
                // 探针给的、能对上字幕的正在说的语音（对白库，或警员库兜底），
                // 按距离由近到远。注意：`npc_nearby_lines` 只管「其他对话组」显示
                // 几组，不能把同一场对话的另一个人和警员兜底一起关掉——它们也走
                // 这份列表（当前句缺省时最近的一条会提成主行）。
                let snapshot_fresh = snapshot.fresh();
                let snapshot_updated = if snapshot_fresh {
                    snapshot.updated
                } else {
                    None
                };
                if !npc_mapped_ready || npc_mapped_updated != snapshot_updated {
                    npc_mapped_ready = true;
                    npc_mapped_updated = snapshot_updated;
                    npc_mapped_captions = if snapshot_fresh {
                        stream.game_extra_captions(&snapshot, None, 8)
                    } else {
                        Vec::new()
                    };
                }
                let mapped = npc_mapped_captions.len();
                let mut extras: Vec<_> = npc_mapped_captions
                    .iter()
                    .filter(|extra| {
                        current
                            .as_ref()
                            .is_none_or(|shown| !same(shown, &extra.caption))
                    })
                    .cloned()
                    .collect();
                // 这一拍仍在说的字幕（在过滤历史重复之前记下，已经变成上一句但
                // 说话人还在继续说时也要保持点亮）。
                let active_ids: Vec<(String, f64)> = extras
                    .iter()
                    .map(|extra| (extra.caption.audio_id.clone(), extra.caption.cue.start))
                    .collect();
                // 记下这一拍还在说的句子，停下后仍按朗读停留时间保持点亮。
                for (audio_id, start) in &active_ids {
                    remember_npc_lit(&mut npc_lit, audio_id, *start, now);
                }
                extras.retain(|extra| !companions.iter().any(|line| same(line, &extra.caption)));
                let mut current_meta =
                    current.as_ref().and_then(|c| stream.speech_meta(&snapshot, &c.audio_id));
                // 当前句缺省：最近的候选提成主行（满亮），不再只剩次行那么淡。
                if current.is_none() && !extras.is_empty() {
                    let nearest = extras.remove(0);
                    current_meta = Some((nearest.speaker, nearest.distance, nearest.elapsed));
                    current = Some(nearest.caption);
                    stats.had_caption = true;
                }
                let current_placement = current
                    .as_ref()
                    .and_then(|caption| npc_topics.placement(&stream, &caption.audio_id, now));
                let current_topic = current_placement.map(|(topic, _, _)| topic);
                if let Some(topic) = current_topic {
                    last_main_topic = Some((topic, now));
                }
                // 当前句暂时不在屏上（句间停顿、阅读停留到期）时沿用刚才的主话题：
                // `caption_history = keep` 下历史句还在屏上，之前会被当成「没有
                // 话题」把上下文从 5 句收成 1 句。当前句本身在屏但没有话题（临时
                // 招呼 / 警员喊话）时仍按无话题处理。
                let effective_topic = current_topic.or_else(|| {
                    if current.is_some() {
                        return None;
                    }
                    last_main_topic
                        .filter(|(_, at)| now.saturating_duration_since(*at) <= NPC_TOPIC_MEMORY)
                        .map(|(topic, _)| topic)
                });
                // 诊断：探针有没有给出带身份的语音（编号靠它），以及其中有多少条
                // 能对上字幕库（对白库或警员库兜底）——`mapped < with_speaker`
                // 说明库里没有这条，`mapped > 0` 却没上屏才该看可听性闸门。
                npc_probe_log.push((
                    snapshot.fresh(),
                    snapshot.speeches.len(),
                    snapshot
                        .speeches
                        .iter()
                        .filter(|speech| speech.speaker != 0)
                        .count(),
                    mapped,
                    current_topic,
                ));
                if npc_probe_log.len() > 8 {
                    npc_probe_log.remove(0);
                }
                let main_group = effective_topic
                    .map(u64::from)
                    .unwrap_or(crate::npc_speakers::MAIN_GROUP);
                // 对话目录里的开场句换了：新的一场对话开始，这一组的编号从 1 重新开始。
                if let (Some(caption), Some((_, _, true))) =
                    (current.as_ref(), current_placement)
                {
                    npc_speakers.begin_conversation(main_group, &caption.audio_id, now);
                }

                // 这一拍还在说话的其他对话候选（与主对话同 topic 的接话跳过，
                // 等它成为主行），交给分组状态保留每组最近两句。
                let mut active_others: Vec<(u64, crate::radio::NearbyCaption)> = Vec::new();
                // 与主对话同一场对话、同时还在说话的另一个人：放进主对话组的
                // 第二行（和当前句一起点亮），不能当成「另一场对话」。
                let mut same_topic_extras: Vec<crate::radio::NearbyCaption> = Vec::new();
                for extra in extras {
                    let placement = npc_topics.placement(&stream, &extra.caption.audio_id, now);
                    let topic = placement.map(|(topic, _, _)| topic);
                    if let (Some(main), Some(own)) = (current_topic, topic) {
                        if main == own {
                            same_topic_extras.push(extra);
                            continue;
                        }
                    }
                    let key = crate::npc_speakers::other_group_key(topic, extra.speaker);
                    if let Some((_, _, true)) = placement {
                        if key != main_group {
                            npc_speakers.begin_conversation(
                                key,
                                &extra.caption.audio_id,
                                now,
                            );
                        }
                    }
                    active_others.push((key, extra));
                }
                if gapped {
                    npc_groups.reset();
                    npc_lit.clear();
                } else if nearby_on {
                    npc_groups.observe(now, active_others);
                } else {
                    npc_groups.reset();
                }
                // 主对话的 topic 一旦成为当前对话，旧的其他对话分组里可能还留着
                // 同一句；直接丢掉这一组，避免同一句在两个组里各显示一次。
                if let Some(main_topic) = effective_topic {
                    npc_groups.forget(u64::from(main_topic));
                }

                // 主对话组内编号：当前句和同组同时说话的所有人按「谁先开口」排序
                // 编号（先开始的先拿 1，后开口的 2、3…）；语音结束后探针
                // 快照里没有这个说话人时，沿用这条录音在本组记住的编号。
                // 同组其他人按「刚开口的在前」排（elapsed 越小越新），和主对话
                // 数组「新的在前」的口径一致。
                let mut same_topic_extras = same_topic_extras;
                same_topic_extras.sort_by(|left, right| left.elapsed.total_cmp(&right.elapsed));
                let current_number;
                let mut extra_numbers: Vec<Option<u8>> = vec![None; same_topic_extras.len()];
                {
                    let mut entries: Vec<(f64, u8, usize, u32)> = Vec::new();
                    if current.is_some() {
                        entries.push((
                            // 当前句没有探针读数时按「刚开口」算，排在同组其他人之后。
                            current_meta.map(|(_, _, elapsed)| elapsed).unwrap_or(0.0),
                            0,
                            0,
                            current_meta.map(|(speaker, _, _)| speaker).unwrap_or(0),
                        ));
                    }
                    for (index, extra) in same_topic_extras.iter().enumerate() {
                        entries.push((extra.elapsed, 1, index, extra.speaker));
                    }
                    // 谁先开口谁拿 1：按已播时长从大到小（先开始的播得更久）；
                    // 不同录音的 cue.start 都从 0 起，不能拿来比先后。相同时
                    // 当前句排前（sort 稳定，当前句先入）。
                    entries.sort_by(|left, right| right.0.total_cmp(&left.0));
                    let mut current_assigned = None;
                    for (_, slot, extra_index, speaker) in entries {
                        let caption = if slot == 0 {
                            current.as_ref()
                        } else {
                            same_topic_extras.get(extra_index).map(|extra| &extra.caption)
                        };
                        let Some(caption) = caption else {
                            continue;
                        };
                        let number = if speaker != 0 {
                            let assigned = npc_speakers.number_for(main_group, speaker, now);
                            if assigned > 0 {
                                npc_speakers.remember_line(
                                    main_group,
                                    &caption.audio_id,
                                    assigned,
                                );
                            }
                            (assigned > 0).then_some(assigned)
                        } else {
                            None
                        }
                        .or_else(|| {
                            npc_speakers
                                .line_number_in(main_group, &caption.audio_id)
                                .or_else(|| npc_speakers.line_number(&caption.audio_id))
                        });
                        if slot == 0 {
                            current_assigned = number;
                        } else {
                            extra_numbers[extra_index] = number;
                        }
                    }
                    current_number = current_assigned;
                }

                // 主对话组：当前句 + 同一场对话里此刻还在说话的所有人（都点亮）+
                // 同一场对话最近几句（压暗上下文，能看出这场对话在聊什么）。数组
                // 按「新的在前」排；绘制端按高度取前 N 句后翻回旧→新，所以高度不够
                // 时优先保住正在说和最新的句子，够了就多显示几句上下文。
                if let Some(main_topic) = effective_topic {
                    companions.retain(|line| {
                        npc_topics
                            .resolve(&stream, &line.audio_id, now)
                            .map(|(own, _, _)| own)
                            .is_none_or(|own| own == main_topic)
                    });
                }
                const MAIN_CONTEXT_LINES: usize = 5;
                let mut main_companions: Vec<(Caption, Option<u8>, bool)> = Vec::new();
                // `same_topic_extras` 已按「刚开口的在前」排好，直接按这个顺序
                // 放进主对话组（紧挨在当前句上方）。
                let active_extras: Vec<(Caption, Option<u8>)> = same_topic_extras
                    .iter()
                    .enumerate()
                    .map(|(index, extra)| (extra.caption.clone(), extra_numbers[index]))
                    .collect();
                for (caption, number) in active_extras {
                    main_companions.push((caption, number, true));
                }
                // 有话题的对话保留同一话题的最近几句作上下文；没有话题（临时招呼 /
                // 警员喊话）只保留上一句，免得把无关路人的话串成一场对话。
                let history_lines: Vec<Caption> = if effective_topic.is_some() {
                    companions
                        .iter()
                        .take(MAIN_CONTEXT_LINES)
                        .cloned()
                        .collect()
                } else {
                    companions.iter().take(1).cloned().collect()
                };
                for line in history_lines {
                    let number = npc_speakers
                        .line_number_in(main_group, &line.audio_id)
                        .or_else(|| npc_speakers.line_number(&line.audio_id));
                    let active = active_ids.iter().any(|(audio_id, start)| {
                        audio_id == &line.audio_id && (start - line.cue.start).abs() <= 0.05
                    }) || npc_line_lit(&npc_lit, &line.audio_id, line.cue.start, &line.cue, now);
                    main_companions.push((line, number, active));
                }
                companions = main_companions
                    .iter()
                    .map(|(caption, _, _)| caption.clone())
                    .collect();
                numbers.companions = main_companions
                    .iter()
                    .map(|(_, number, _)| *number)
                    .collect();
                numbers.companions_active = main_companions
                    .iter()
                    .map(|(_, _, active)| *active)
                    .collect();

                // 其他对话组（最多 3 组，不含当前组），每组各自从 1 开始编号；
                // 每组最新两句，正在说的行标记点亮。显示前再按字幕去重一遍：
                // 不能让同一句同时出现在主对话和另一场对话、或两个其他组里。
                let mut shown_lines: Vec<(String, f64)> = Vec::new();
                if let Some(caption) = current.as_ref() {
                    shown_lines.push((caption.audio_id.clone(), caption.cue.start));
                }
                for caption in companions.iter() {
                    shown_lines.push((caption.audio_id.clone(), caption.cue.start));
                }
                let already_shown = |shown: &[(String, f64)], caption: &Caption| {
                    shown.iter().any(|(audio_id, start)| {
                        audio_id == &caption.audio_id
                            && (start - caption.cue.start).abs() <= 0.05
                    })
                };
                for group in npc_groups.display(max_other_groups, now) {
                    if group.key == main_group {
                        continue;
                    }
                    let lines: Vec<_> = group
                        .lines
                        .into_iter()
                        .filter(|line| !already_shown(&shown_lines, &line.caption))
                        .collect();
                    let count = lines.len();
                    if count == 0 {
                        continue;
                    }
                    let active_count = lines.iter().filter(|line| line.active).count();
                    npc_group_detail.push(format!("{active_count}/{count}"));
                    // 组内按时间从旧到新编号：先说话的人拿 1；显示顺序仍是
                    // 最新句在前（`lines` 原顺序）。
                    let mut assigned: Vec<Option<u8>> = vec![None; count];
                    for (slot, line) in lines.iter().enumerate() {
                        if line.speaker == 0 {
                            continue;
                        }
                        let number = npc_speakers.number_for(group.key, line.speaker, now);
                        if number > 0 {
                            npc_speakers.remember_line(
                                group.key,
                                &line.caption.audio_id,
                                number,
                            );
                            assigned[slot] = Some(number);
                        }
                    }
                    for (index, line) in lines.into_iter().enumerate() {
                        shown_lines.push((line.caption.audio_id.clone(), line.caption.cue.start));
                        secondary.push(line.caption);
                        numbers.secondary.push(assigned[index]);
                        numbers.secondary_active.push(line.active);
                    }
                    numbers.secondary_groups.push(count);
                }
                numbers.current = current_number;
                // 屏幕上已经没有任何 NPC 字幕了：无话题的主对话组当作结束，
                // 下一场路人开口编号从 1 重新开始（有 topic 的组仍按开场句/空闲重置）。
                if current.is_none() && companions.is_empty() && secondary.is_empty() {
                    npc_speakers.reset_group(crate::npc_speakers::MAIN_GROUP);
                }
            }
            if channel == Channel::Npc && now >= npc_log_at {
                npc_log_at = now + Duration::from_secs(2);
                let (fresh, speeches, identified, mapped, topic) = npc_probe_log
                    .last()
                    .copied()
                    .unwrap_or((false, 0, 0, 0, None));
                let (shown_groups, shown_lines, hidden_active, group_shown) =
                    overlay::npc_display_stats();
                let group_shown: Vec<String> = group_shown
                    .iter()
                    .take(npc_group_detail.len().min(3))
                    .map(u32::to_string)
                    .collect();
                // 真正要追踪的是显示状态（当前句编号/话题/分组/历史/实际显示）；
                // 前面的 `snapshot_fresh/speeches/with_speaker/mapped` 是探针里
                // 此刻在播的语音条数，行人来来去去每拍都在变（4.38 日志里近一半
                // 的 npc probe 行只是这几个数变了），只拿来打印，不单独触发一行。
                let state = format!(
                    "current_number={:?} topic={:?} groups={} history={} group_active=[{}] group_shown=[{}] shown_groups={} shown_lines={} hidden_active={}",
                    numbers.current,
                    topic,
                    numbers.secondary_groups.len(),
                    companions.len(),
                    npc_group_detail.join(","),
                    group_shown.join(","),
                    shown_groups,
                    shown_lines,
                    hidden_active
                );
                let line = format!(
                    "npc probe: snapshot_fresh={} speeches={} with_speaker={} mapped={} {}",
                    fresh, speeches, identified, mapped, state
                );
                // 显示状态没变就不重复写：只在它变化或距上次记录超过心跳间隔时落盘
                // （语音条数变化会随下一次落盘的 fresh/speeches 一起带出来）。
                if last_npc_probe.as_deref() != Some(state.as_str())
                    || now.saturating_duration_since(npc_probe_logged_at) >= NPC_PROBE_HEARTBEAT
                {
                    record(log, &line);
                    last_npc_probe = Some(state);
                    npc_probe_logged_at = now;
                }
            }
            hud.captions[slot] = current;
            hud.companions[slot] = companions;
            hud.secondary[slot] = secondary;
            hud.numbers[slot] = numbers;
            if channel == Channel::Music {
                hud.lyrics = lyrics;
            }
            // 消星之后（追捕已经结束，只剩宽限窗口在放宽频字幕）：不让新的播报
            // 再撑起警情卡——那时候听到的常常是别的警情或与玩家无关的环境警情，
            // 卡片会把这些不相关的信息摆到屏幕上，而且追捕结束后还要挂到静默超时。
            let pursuit_over =
                channel == Channel::Police && crate::wanted::player_stars() == Some(0);
            if pursuit_over {
                hud.police = None;
                hud.police_upstream = None;
            } else {
                if channel == Channel::Police && upstream_sampled {
                    // 事实全部过期时快照为 None，必须同步清掉，否则旧状态卡会一直残留。
                    hud.police_upstream = upstream.map(Arc::new);
                }
                // `card` 外层是 100 ms 刷新门：没到刷新拍（None）时保持上一张卡不动，
                // 否则每拍都会被清成 None，卡片会不停闪。
                if let Some(card) = card {
                    hud.police = card.map(Arc::new);
                }
            }
            if channel == Channel::Police && wanted_cleared {
                // 消星（ViceHook 读到通缉等级归零）：警情卡立刻退场，不让上一轮
                // 追捕的卡片挂到静默超时。但屏幕上的这句播报让它自己读完——上游
                // `finishing_pursuit` 就是这么处理的：消星那一刻正在播的那句仍然
                // 认，消星之后新来的围捕/逃脱通报也照常显示（追捕状态还没结束）。
                // 播报列表不清：新的通报按时间插到前面，旧的自然被顶出去。
                hud.companions[slot].clear();
                hud.police_upstream = None;
                hud.police = None;
            }
            if channel == Channel::Police && pursuit_ended {
                // 追捕彻底结束（星级和警情分数都归零）：上一轮的播报列表、残留
                // 字幕和警情卡这时才真正退场。
                stable = StableCaption::default();
                hud.captions[slot] = None;
                hud.companions[slot].clear();
                hud.police_broadcasts.reset();
                hud.police = None;
                hud.police_upstream = None;
            }
            channel_stage(channel, 0);
        }
        if channel == Channel::Police && wanted_cleared {
            record(log, "police pursuit cleared: wanted stars reached 0");
        }
        if channel == Channel::Police && pursuit_ended {
            record(log, "police pursuit ended: no pursuit context left");
        }
        if now >= report_at {
            let mut detail = stream.take_diagnostics();
            let dropped = queue.dropped();
            let dropped_delta = dropped.saturating_sub(dropped_reported);
            if dropped != dropped_reported {
                detail.push_str(&format!(" queue_dropped {}", dropped - dropped_reported));
                dropped_reported = dropped;
            }
            if channel == Channel::Police {
                // 计数只能说明「探了多少」，说不清「屏幕上写的是什么」。
                // 用户报「卡片内容不对 / 条数漏」时，唯一能核对的就是卡片本身：
                // 把它按行打进同一行日志，事后可以和音频里真正说过的话对齐。
                let card = shared.lock().ok().and_then(|hud| hud.police.clone());
                detail.push_str(&card_summary(card.as_deref()));
            }
            stats.report(log, channel, stream.attempted_windows(), &detail);
            let detail_bytes = detail.len();
            crate::trace::emit(
                "capture.health",
                serde_json::json!({
                    "channel": channel.id(),
                    "attempted_windows": stream.attempted_windows(),
                    "queue_dropped_delta": dropped_delta,
                    "detail": detail,
                    "audio_time": audio_now,
                }),
            );
            // 完整统计文本只在 capture.health 里输出一次；这里只留长度与引用，
            // 避免每 30 秒把同一份几 KB 的文本再写一遍。
            crate::trace::emit(
                "perf.window",
                serde_json::json!({
                    "channel": channel.id(),
                    "audio_time": audio_now,
                    "detail_bytes": detail_bytes,
                    "detail_event": "capture.health",
                }),
            );
            report_at = now + Duration::from_secs(30);
        }
    }
    Ok(true)
}

/// 警情卡这一刻写着什么：标题加每一行的正文。
///
/// 只为排查「卡片内容不对」而存在，进日志不进界面，所以只取文本、不带样式与
/// 条目种类。空卡片写成 `card none`，这样日志里能分清「卡没出」和「卡是空的」。
fn card_summary(card: Option<&DisplayCard>) -> String {
    let Some(card) = card else {
        return " card none".to_string();
    };
    let mut text = String::from(" card ");
    text.push_str(
        &card
            .heading
            .time
            .as_ref()
            .map_or_else(String::new, |time| time.bucket_text.clone()),
    );
    text.push_str(" | ");
    text.push_str(&title_text(card));
    for line in card.line_texts() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        text.push_str(" | ");
        text.push_str(line);
    }
    text
}

/// 卡头文字（日志用）。
fn title_text(card: &DisplayCard) -> String {
    card.heading
        .spans
        .iter()
        .map(|span| span.text.as_str())
        .collect()
}

#[derive(Clone, Default, PartialEq)]
struct SubtitleFrame {
    caption: Option<Caption>,
    broadcast: Option<Broadcast>,
    /// A second police line confirmed in the same window.
    partner: Option<Broadcast>,
    lyrics: Option<Lyrics>,
}

#[derive(Default)]
struct SubtitleTiming {
    lead: i32,
    events: VecDeque<(f64, SubtitleFrame)>,
}

impl SubtitleTiming {
    fn display(&mut self, now: f64, offset_ms: i32, observed: SubtitleFrame) -> SubtitleFrame {
        if offset_ms > 0 {
            return observed;
        }
        if self
            .events
            .back()
            .is_none_or(|(_, previous)| *previous != observed)
        {
            self.events.push_back((now, observed.clone()));
        }
        let cutoff = now - f64::from(MAX_SUBTITLE_OFFSET_MS) / 1000.0;
        while self.events.get(1).is_some_and(|(time, _)| *time <= cutoff) {
            self.events.pop_front();
        }
        if offset_ms == 0 {
            return observed;
        }
        let target = now + f64::from(offset_ms) / 1000.0;
        self.events
            .iter()
            .rev()
            .find(|(time, _)| *time <= target)
            .map(|(_, frame)| frame.clone())
            .unwrap_or_default()
    }
}

/// `diagnostics:` 行里只统计高于这个电平（dBFS）的音频包，和 `EngineConfig::silence_db`
/// 的默认静音门一致；静音包不计入，免得最低值永远被静音拉到下限。
const AUDIBLE_LOG_FLOOR_DB: f32 = -65.0;

struct AudioStats {
    frames: usize,
    peak: f32,
    /// 高于静音门的音频包 RMS 电平：平均 / 最低 / 最高（dBFS），用于对照识别门的阈值。
    level_sum: f64,
    level_count: usize,
    level_min: f32,
    level_max: f32,
    gaps: u32,
    late: u32,
    previous_queries: u64,
    had_caption: bool,
}

impl AudioStats {
    fn new(queries: u64) -> Self {
        Self {
            frames: 0,
            peak: 0.0,
            level_sum: 0.0,
            level_count: 0,
            level_min: f32::INFINITY,
            level_max: f32::NEG_INFINITY,
            gaps: 0,
            late: 0,
            previous_queries: queries,
            had_caption: false,
        }
    }

    fn packet(&mut self, samples: &[f32]) {
        self.frames += samples.len();
        self.peak = samples
            .iter()
            .fold(self.peak, |peak, &sample| peak.max(sample.abs()));
        if !samples.is_empty() {
            let power = samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32;
            let db = 10.0 * power.max(1e-10).log10();
            if db > AUDIBLE_LOG_FLOOR_DB {
                self.level_sum += f64::from(db);
                self.level_count += 1;
                self.level_min = self.level_min.min(db);
                self.level_max = self.level_max.max(db);
            }
        }
    }

    fn report(&mut self, log: &Path, channel: Channel, queries: u64, detail: &str) {
        let peak_db = 20.0 * self.peak.max(1e-8).log10();
        let level = if self.level_count > 0 {
            format!(
                "{:.1}/{:.1}/{:.1} dBFS",
                self.level_sum / self.level_count as f64,
                self.level_min,
                self.level_max
            )
        } else {
            "none".to_string()
        };
        record(
            log,
            &format!(
                "{} diagnostics: frames={} peak={peak_db:.1} dBFS level={level} gaps={} late={} queries={} caption={}{detail}",
                channel.id(),
                self.frames,
                self.gaps,
                self.late,
                queries - self.previous_queries,
                self.had_caption
            ),
        );
        *self = Self::new(queries);
    }
}
