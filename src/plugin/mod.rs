mod alpha;
mod audio;
mod lyrics_view;
mod overlay;
pub use overlay::PreviewPainter;

use crate::{
    radio::{Caption, Channel, Cue, Lyrics, PoliceCard, Radio, Stream},
    runtime_status::{ChannelStatus, Report},
    settings::{Display, Settings, MAX_SUBTITLE_OFFSET_MS},
    Result,
};
use std::{
    collections::VecDeque,
    ffi::c_void,
    fs::OpenOptions,
    io::Write,
    path::{Path, PathBuf},
    ptr::{null, null_mut},
    sync::{
        atomic::{AtomicI32, AtomicU8, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError},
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
        record(&log, "HearClear DLL attached");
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

fn module_path(module: HMODULE) -> Result<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    let mut wide = vec![0; 32_768];
    let size = unsafe { GetModuleFileNameW(module, wide.as_mut_ptr(), wide.len() as u32) } as usize;
    if size == 0 || size == wide.len() {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(PathBuf::from(std::ffi::OsString::from_wide(&wide[..size])))
}

#[derive(Clone, Default)]
struct Hud {
    captions: [Option<Caption>; Channel::ALL.len()],
    police: Option<PoliceCard>,
    police_broadcasts: VecDeque<PoliceBroadcast>,
    lyrics: Option<Lyrics>,
    status: [ChannelStatus; 4],
}

const POLICE_FEED_LIMIT: usize = 3;
const POLICE_FEED_LIFE: Duration = Duration::from_secs(25);

#[derive(Clone)]
struct PoliceBroadcast {
    text: Caption,
    show_until: Instant,
}

struct LiveControls {
    enabled: AtomicU8,
    offsets: [AtomicI32; 4],
}

impl LiveControls {
    fn new(settings: &Settings) -> Self {
        Self {
            enabled: AtomicU8::new(settings.channels.mask()),
            offsets: Channel::ALL
                .map(|channel| AtomicI32::new(settings.subtitle_styles.channel(channel).offset_ms)),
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
    }

    fn enable_channel(&self, channel: Channel) {
        self.enabled.fetch_or(1 << channel as usize, Ordering::Relaxed);
    }
}

fn run(directory: &Path, log: &Path, module: HMODULE) -> Result<()> {
    let settings = Settings::read(&directory.join("hearclear.json"))?;
    let root = settings.resource_root(directory);
    let shared = Arc::new(Mutex::new(Hud::default()));
    let controls = Arc::new(LiveControls::new(&settings));
    let mut overlay = overlay::Window::create(module)?;
    let pid = unsafe { GetCurrentProcessId() };
    let mut report = Report::new(pid, root.clone(), settings.language.clone());
    if let Some(report) = &report {
        let _ = report.write(directory);
    }
    let mut senders = Vec::new();
    for channel in Channel::ALL {
        let (sender, receiver) = mpsc::sync_channel(32);
        let log = log.to_path_buf();
        let root = root.clone();
        let language = settings.language.clone();
        let state = Arc::clone(&shared);
        let controls = Arc::clone(&controls);
        thread::Builder::new()
            .name(format!("GameSub {}", channel.id()))
            .spawn(move || {
                let runner = ChannelWorker {
                    channel,
                    root,
                    language,
                    state: &state,
                    controls: &controls,
                    log: &log,
                };
                runner.run(receiver);
            })?;
        senders.push((channel, sender));
    }
    let audio_log = log.to_path_buf();
    let capture_controls = Arc::clone(&controls);
    thread::Builder::new()
        .name("HearClear audio capture".into())
        .spawn(move || capture_audio(pid, senders, &capture_controls.enabled, &audio_log))?;
    overlay.run(
        pid,
        &shared,
        &controls,
        report.as_mut(),
        &settings,
        directory,
        log,
    );
    Ok(())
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
}

impl ChannelWorker<'_> {
    fn publish(&self, status: ChannelStatus) {
        if let Ok(mut hud) = self.state.lock() {
            hud.status[self.channel as usize] = status;
            if status != ChannelStatus::Ready {
                hud.captions[self.channel as usize] = None;
                if self.channel == Channel::Police {
                    hud.police = None;
                    hud.police_broadcasts.clear();
                }
                if self.channel == Channel::Music {
                    hud.lyrics = None;
                }
            }
        }
    }

    fn run(&self, receiver: Receiver<AudioPacket>) {
        loop {
            if !is_enabled(&self.controls.enabled, self.channel) {
                self.publish(ChannelStatus::Disabled);
                while !is_enabled(&self.controls.enabled, self.channel) {
                    match receiver.recv_timeout(Duration::from_millis(150)) {
                        Err(RecvTimeoutError::Disconnected) => return,
                        _ => {}
                    }
                }
            }
            self.publish(ChannelStatus::Loading);
            let presence = ChannelStatus::inspect(&self.root, self.channel);
            if presence == ChannelStatus::Missing {
                self.publish(ChannelStatus::Missing);
            } else {
                match (|| {
                    let stream = Radio::open_channel(&self.root, &self.language, self.channel)?
                        .stream(audio::RATE)?;
                    self.publish(ChannelStatus::Ready);
                    record(
                        self.log,
                        &format!("{} resource ready ({})", self.channel.id(), self.language),
                    );
                    match_audio(
                        stream,
                        self.channel,
                        &receiver,
                        self.state,
                        self.controls,
                        self.log,
                    )
                })() {
                    Ok(true) => continue,
                    Ok(false) => return,
                    Err(error) => {
                        self.publish(ChannelStatus::Failed);
                        record(
                            self.log,
                            &format!("{} resource stopped: {error}", self.channel.id()),
                        );
                    }
                }
            }
            while is_enabled(&self.controls.enabled, self.channel) {
                match receiver.recv_timeout(Duration::from_millis(250)) {
                    Err(RecvTimeoutError::Disconnected) => return,
                    _ => {}
                }
            }
        }
    }
}

fn record(path: &Path, message: &str) {
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(file, "{message}");
    }
}

#[derive(Clone)]
struct AudioPacket {
    samples: Arc<[f32]>,
    end: f64,
    discontinuity: bool,
    sequence: u64,
}

fn capture_audio(
    pid: u32,
    mut senders: Vec<(Channel, SyncSender<AudioPacket>)>,
    enabled: &AtomicU8,
    log: &Path,
) {
    let mut samples = Vec::new();
    let mut sequence = 0u64;
    let mut last_error = String::new();
    loop {
        let result: Result<()> = (|| {
            let capture = audio::Capture::start(pid)?;
            last_error.clear();
            record(
                log,
                &format!(
                    "WASAPI process loopback ready (PID {pid}, {} Hz)",
                    audio::RATE
                ),
            );
            while !senders.is_empty() {
                while let Some(packet) = capture.read(&mut samples)? {
                    sequence = sequence.wrapping_add(1);
                    if enabled.load(Ordering::Relaxed) == 0 {
                        continue;
                    }
                    let packet = AudioPacket {
                        samples: Arc::from(samples.as_slice()),
                        end: packet.end,
                        discontinuity: packet.discontinuity,
                        sequence,
                    };
                    senders.retain(|(channel, sender)| {
                        !is_enabled(enabled, *channel)
                            || !matches!(
                                sender.try_send(packet.clone()),
                                Err(TrySendError::Disconnected(_))
                            )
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
        thread::sleep(Duration::from_secs(3));
    }
}

fn match_audio(
    mut stream: Stream,
    channel: Channel,
    receiver: &Receiver<AudioPacket>,
    shared: &Mutex<Hud>,
    controls: &LiveControls,
    log: &Path,
) -> Result<bool> {
    let clock = audio::Clock::new()?;
    let mut previous = None::<(u64, f64)>;
    let mut stats = AudioStats::new(stream.attempted_windows());
    let mut last_audio_id = None;
    let mut report_at = Instant::now() + Duration::from_secs(4);
    let slot = channel as usize;
    let mut card_at = Instant::now();
    for notice in stream.take_notices() {
        record(log, &notice);
    }
    let mut stable = StableCaption::default();
    let mut timing = SubtitleTiming::default();
    while is_enabled(&controls.enabled, channel) {
        match receiver.recv_timeout(Duration::from_millis(25)) {
            Ok(packet) => {
                if clock.now() - packet.end > 0.25 {
                    if previous.take().is_some() {
                        stream.reset();
                        stats.gaps += 1;
                    }
                } else {
                    let start = packet.end - packet.samples.len() as f64 / f64::from(audio::RATE);
                    if packet.discontinuity
                        || previous.is_some_and(|(sequence, end)| {
                            packet.sequence != sequence.wrapping_add(1)
                                || (start - end).abs() > 0.15
                        })
                    {
                        stats.gaps += 1;
                        stream.reset();
                    }
                    stats.packet(&packet.samples);
                    stream.push(&packet.samples, packet.end)?;
                    previous = Some((packet.sequence, packet.end));
                }
            }
            Err(RecvTimeoutError::Timeout) => {
                if previous.is_some_and(|(_, end)| clock.now() - end > 0.25) {
                    stats.gaps += 1;
                    previous = None;
                    stream.reset();
                }
            }
            Err(RecvTimeoutError::Disconnected) => return Ok(false),
        }
        let clock_now = clock.now();
        let offset = controls.offsets[slot].load(Ordering::Relaxed);
        let lead = offset.max(0);
        if timing.lead != lead {
            timing.lead = lead;
            timing.events.clear();
            stable = StableCaption::default();
        }
        let lead_seconds = f64::from(lead) / 1000.0;
        let observed = if channel == Channel::Music {
            SubtitleFrame {
                caption: None,
                lyrics: stream.lyrics_with_lead(clock_now, lead_seconds),
            }
        } else {
            SubtitleFrame {
                caption: stable
                    .present(stream.caption_with_lead(clock_now, lead_seconds), clock_now, channel),
                lyrics: None,
            }
        };
        let SubtitleFrame {
            caption: current,
            lyrics,
        } = timing.display(clock_now, offset, observed);
        if lyrics.as_ref().is_some_and(|lyrics| lyrics.active) {
            stats.had_caption = true;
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
        }
        let now = Instant::now();
        let card = if channel == Channel::Police && now >= card_at {
            card_at = now + Duration::from_millis(100);
            for notice in stream.take_notices() {
                record(log, &notice);
            }
            Some(stream.police_card(clock.now()))
        } else {
            None
        };
        {
            let mut hud = shared.lock().map_err(|_| "HUD state unavailable")?;
            if channel == Channel::Police {
                hud.police_broadcasts.retain(|entry| now < entry.show_until);
                if let Some(new) = &current {
                    let show_until = now + POLICE_FEED_LIFE;
                    if let Some(latest) = hud.police_broadcasts.front_mut().filter(|entry| &entry.text == new) {
                        latest.show_until = show_until;
                    } else {
                        hud.police_broadcasts.retain(|entry| &entry.text != new);
                        hud.police_broadcasts.push_front(PoliceBroadcast { text: new.clone(), show_until });
                        hud.police_broadcasts.truncate(POLICE_FEED_LIMIT);
                    }
                }
            }
            hud.captions[slot] = current;
            if channel == Channel::Music {
                hud.lyrics = lyrics;
            }
            if let Some(card) = card {
                hud.police = card;
            }
        }
        if now >= report_at {
            stats.report(log, channel, stream.attempted_windows());
            report_at = now + Duration::from_secs(12);
        }
    }
    Ok(true)
}

#[derive(Clone, Default, PartialEq)]
struct SubtitleFrame {
    caption: Option<Caption>,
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

#[derive(Default)]
struct StableCaption {
    seen: Option<Caption>,
    shown_until: f64,
    hidden: bool,
    last_observed: f64,
}

fn reading_time(cue: &Cue) -> Duration {
    let length = |text: &str| {
        text.chars()
            .filter(|character| !character.is_whitespace())
            .map(|character| if character.is_ascii() { 0.42 } else { 1.0 })
            .sum::<f64>()
    };
    let units = length(&cue.source).max(length(&cue.translation));
    Duration::from_secs_f64((0.9 + units / 6.5).clamp(1.8, 7.0))
}

impl StableCaption {
    fn present(&mut self, next: Option<Caption>, now: f64, channel: Channel) -> Option<Caption> {
        if let Some(next) = next {
            let same = self.seen.as_ref().is_some_and(|old| {
                old.audio_id == next.audio_id
                    && old.cue.start == next.cue.start
                    && old.cue.source == next.cue.source
                    && old.cue.translation == next.cue.translation
            });
            if !same || (self.hidden && now - self.last_observed > 1.0) {
                let seconds = reading_time(&next.cue).as_secs_f64();
                self.shown_until = now + if channel == Channel::Police {
                    (seconds + 3.0).max(7.0)
                } else {
                    seconds
                };
                self.hidden = false;
                self.seen = Some(next);
            }
            self.last_observed = now;
            return if self.hidden { None } else { self.seen.clone() };
        }
        if !self.hidden && now < self.shown_until.max(self.last_observed + 0.45) {
            return self.seen.clone();
        }
        self.hidden = true;
        None
    }
}

struct AudioStats {
    frames: usize,
    peak: f32,
    gaps: u32,
    previous_queries: u64,
    had_caption: bool,
}

impl AudioStats {
    fn new(queries: u64) -> Self {
        Self {
            frames: 0,
            peak: 0.0,
            gaps: 0,
            previous_queries: queries,
            had_caption: false,
        }
    }

    fn packet(&mut self, samples: &[f32]) {
        self.frames += samples.len();
        self.peak = samples
            .iter()
            .fold(self.peak, |peak, &sample| peak.max(sample.abs()));
    }

    fn report(&mut self, log: &Path, channel: Channel, queries: u64) {
        let peak_db = 20.0 * self.peak.max(1e-8).log10();
        record(
            log,
            &format!(
                "{} diagnostics: frames={} peak={peak_db:.1} dBFS gaps={} queries={} caption={}",
                channel.id(),
                self.frames,
                self.gaps,
                queries - self.previous_queries,
                self.had_caption
            ),
        );
        *self = Self::new(queries);
    }
}
