use crate::Result;
use std::{
    ffi::c_void,
    mem::{size_of, zeroed},
    ptr::{null, null_mut},
    sync::{
        atomic::{AtomicU32, Ordering},
        mpsc,
    },
    time::Duration,
};
use windows_sys::{
    core::{GUID, HRESULT},
    Win32::{
        Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT},
        Media::Audio::*,
        System::{
            Com::{
                CoInitializeEx, CoTaskMemFree, CoUninitialize, StructuredStorage::PROPVARIANT,
                BLOB, COINIT_MULTITHREADED,
            },
            Performance::{QueryPerformanceCounter, QueryPerformanceFrequency},
            Threading::{CreateEventW, WaitForSingleObject},
            Variant::VT_BLOB,
        },
    },
};

/// 读不到设备混音格式时的兜底采样率。正常情况下用的是端点原生率。
pub const RATE: u32 = 44_100;
const IID_CLIENT: GUID = GUID::from_u128(0x1cb9ad4c_dbfa_4c32_b178_c2f568a703b2);
const IID_CAPTURE: GUID = GUID::from_u128(0xc8adbd64_e71e_48a0_a4de_185c395cd317);
const IID_COMPLETION: GUID = GUID::from_u128(0x41d949ab_9862_444a_80f6_c261334da5eb);
const IID_AGILE: GUID = GUID::from_u128(0x94ea2b94_e9cc_49e0_c0ff_ee64ca8f5b90);
const IID_UNKNOWN: GUID = GUID::from_u128(0x00000000_0000_0000_c000_000000000046);

type Raw = *mut c_void;
type Release = unsafe extern "system" fn(Raw) -> u32;

fn check(status: HRESULT, operation: &str) -> Result<()> {
    if status < 0 {
        return Err(format!("{operation} failed (HRESULT {:#010x})", status as u32).into());
    }
    Ok(())
}

struct Com;
impl Com {
    fn initialize() -> Result<Self> {
        check(
            unsafe { CoInitializeEx(null(), COINIT_MULTITHREADED as u32) },
            "CoInitializeEx",
        )?;
        Ok(Self)
    }
}
impl Drop for Com {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

struct Interface(Raw);
impl Interface {
    unsafe fn method<T: Copy>(&self, slot: usize) -> T {
        unsafe { method(self.0, slot) }
    }
}
impl Drop for Interface {
    fn drop(&mut self) {
        if !self.0.is_null() {
            let release: Release = unsafe { self.method(2) };
            unsafe { release(self.0) };
        }
    }
}

unsafe fn method<T: Copy>(object: Raw, slot: usize) -> T {
    // COM interface pointers start with a pointer to the published vtable.
    unsafe {
        *(*object.cast::<*const *const c_void>())
            .add(slot)
            .cast::<T>()
    }
}

#[repr(C)]
struct Completion {
    vtable: &'static CompletionVtable,
    refs: AtomicU32,
    done: mpsc::Sender<(HRESULT, Activation)>,
    process: AUDIOCLIENT_ACTIVATION_PARAMS,
    variant: PROPVARIANT,
}

#[repr(C)]
struct CompletionVtable {
    query: unsafe extern "system" fn(*mut Completion, *const GUID, *mut Raw) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut Completion) -> u32,
    release: unsafe extern "system" fn(*mut Completion) -> u32,
    completed: unsafe extern "system" fn(*mut Completion, Raw) -> HRESULT,
}

static COMPLETION: CompletionVtable = CompletionVtable {
    query,
    add_ref,
    release,
    completed,
};

fn same_guid(a: &GUID, b: &GUID) -> bool {
    a.data1 == b.data1 && a.data2 == b.data2 && a.data3 == b.data3 && a.data4 == b.data4
}

unsafe extern "system" fn query(this: *mut Completion, iid: *const GUID, out: *mut Raw) -> HRESULT {
    if out.is_null() {
        return 0x80004003u32 as i32;
    }
    unsafe { *out = null_mut() };
    if !iid.is_null()
        && [IID_UNKNOWN, IID_AGILE, IID_COMPLETION]
            .iter()
            .any(|id| same_guid(id, unsafe { &*iid }))
    {
        unsafe {
            add_ref(this);
            *out = this.cast();
        }
        0
    } else {
        0x80004002u32 as i32
    }
}

unsafe extern "system" fn add_ref(this: *mut Completion) -> u32 {
    unsafe { (*this).refs.fetch_add(1, Ordering::Relaxed) + 1 }
}

unsafe extern "system" fn release(this: *mut Completion) -> u32 {
    let remaining = unsafe { (*this).refs.fetch_sub(1, Ordering::AcqRel) - 1 };
    if remaining == 0 {
        unsafe { drop(Box::from_raw(this)) };
    }
    remaining
}

struct Activation(Interface);
// Both the completion callback and the capture worker run in the MTA.
unsafe impl Send for Activation {}

unsafe extern "system" fn completed(this: *mut Completion, operation: Raw) -> HRESULT {
    let result: unsafe extern "system" fn(Raw, *mut HRESULT, *mut Raw) -> HRESULT =
        unsafe { method(operation, 3) };
    let mut activated = null_mut();
    let mut activation_status = 0;
    let status = unsafe { result(operation, &mut activation_status, &mut activated) };
    let status = if status < 0 {
        status
    } else {
        activation_status
    };
    let _ = unsafe { &(*this).done }.send((status, Activation(Interface(activated))));
    0
}

struct PacketEvent(HANDLE);

impl PacketEvent {
    fn create() -> Result<Self> {
        let event = unsafe { CreateEventW(null(), 0, 0, null()) };
        if event == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        Ok(Self(event))
    }
}

impl Drop for PacketEvent {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

/// 端点没报 `dwChannelMask` 时按声道数补一个标准布局掩码。
/// 5.1 = FL|FR|FC|LFE|BL|BR = 0x3F，7.1 再加两侧 = 0x63F；其余保持 0
/// （照旧等权平均），免得在非常规布局上猜错顺序。
fn standard_mask(channels: usize) -> u32 {
    match channels {
        6 => 0x3f,
        8 => 0x63f,
        _ => 0,
    }
}

/// WASAPI 的声道上限（常见 8 路）。采集侧只留这么多路，逐帧解析用固定缓冲。
const MAX_CAPTURE_CHANNELS: usize = 8;

pub struct Capture {
    capture: Interface,
    client: Interface,
    event: PacketEvent,
    _com: Com,
    clock: Clock,
    /// 设备原生混音格式的声道数与声道掩码。mid 用掩码做中置加权下混；
    /// 每个原始声道另存一份视图，好让警频/对白能逐个声道查一遍。
    channels: usize,
    mask: u32,
    /// 实际采集的采样率。请求的就是端点原生率（AUTOCONVERTPCM 只做格式转换，
    /// 不做重采样），所以这里等于设备混音格式的采样率。
    rate: u32,
}

pub struct Packet {
    pub end: f64,
    pub discontinuity: bool,
    /// 采集窗口的各路视图：`views[0]` 是下混 mid，其余是原始声道。上游在
    /// protocol 2 下保留原生声道布局、逐视图查询，这里也一样。
    pub views: Vec<Vec<f32>>,
    /// 这一包用的采样率。
    pub rate: u32,
}

pub struct Clock(i64);

impl Clock {
    pub fn new() -> Result<Self> {
        let mut frequency = 0;
        if unsafe { QueryPerformanceFrequency(&mut frequency) } == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        Ok(Self(frequency))
    }

    pub fn now(&self) -> f64 {
        let mut counter = 0;
        unsafe { QueryPerformanceCounter(&mut counter) };
        counter as f64 / self.0 as f64
    }
}

impl Capture {
    pub fn start(pid: u32) -> Result<Self> {
        let com = Com::initialize()?;
        let clock = Clock::new()?;
        let process = AUDIOCLIENT_ACTIVATION_PARAMS {
            ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
            Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
                ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                    TargetProcessId: pid,
                    ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
                },
            },
        };
        let (sender, receiver) = mpsc::channel();
        let mut callback = Box::new(Completion {
            vtable: &COMPLETION,
            refs: AtomicU32::new(1),
            done: sender,
            process,
            variant: unsafe { zeroed() },
        });
        callback.variant.Anonymous.Anonymous.vt = VT_BLOB;
        callback.variant.Anonymous.Anonymous.Anonymous.blob = BLOB {
            cbSize: size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32,
            pBlobData: (&mut callback.process as *mut AUDIOCLIENT_ACTIVATION_PARAMS).cast(),
        };
        let callback = Box::into_raw(callback);
        let mut operation = null_mut();
        let status = unsafe {
            let status = ActivateAudioInterfaceAsync(
                VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
                &IID_CLIENT,
                std::ptr::addr_of!((*callback).variant),
                callback.cast(),
                &mut operation,
            );
            release(callback);
            status
        };
        let _operation = Interface(operation);
        check(status, "ActivateAudioInterfaceAsync")?;
        let (status, Activation(client)) = receiver.recv_timeout(Duration::from_secs(5))?;
        check(status, "Process loopback activation")?;
        if client.0.is_null() {
            return Err("Process loopback returned no audio client".into());
        }

        // 先读设备原生混音格式：声道数、声道掩码、采样率全部照抄。上游
        // protocol 2 正是保留原生布局、用宿主原生率再 resample 到指纹目标率；
        // 这里同样只向 Windows 要格式转换（float32），不要它做重采样——重采样
        // 由我们自己那套 Kaiser 多相滤波做，参数和上游的 resample_poly 一致。
        // 旧做法是让 AUTOCONVERTPCM 统一到 44.1k，等于先让 Windows 换算一遍
        // 再自己 4:1 抽头，多一次分数比重采样。任一步失败就退回 2 声道 44.1k。
        let get_mix_format: unsafe extern "system" fn(Raw, *mut *mut WAVEFORMATEX) -> HRESULT =
            unsafe { client.method(8) };
        let mut mix = null_mut::<WAVEFORMATEX>();
        // WAVEFORMATEXTENSIBLE 里 dwChannelMask 固定在 WAVEFORMATEX(18 字节) +
        // 2 字节 union 之后，也就是偏移 20。
        const CHANNEL_MASK_OFFSET: usize = 20;
        let (channels, mask, rate) =
            if unsafe { get_mix_format(client.0, &mut mix) } == 0 && !mix.is_null() {
                let wave = unsafe { &*mix };
                let channels = wave.nChannels.clamp(1, 8);
                let mask = if wave.cbSize >= 22 {
                    unsafe {
                        std::ptr::read_unaligned(
                            (mix as *const u8).add(CHANNEL_MASK_OFFSET) as *const u32
                        )
                    }
                } else if channels == 2 {
                    0x1 | 0x2
                } else {
                    // 非 EXTENSIBLE 的端点不给掩码。多声道时补一个标准布局：
                    // 没有掩码只能所有声道等权平均，中置（对白最干、混响最少）
                    // 被稀释成 1/6，环绕里的湿声反而原样进来。上游 `mono()`
                    // 在有掩码时给中置 0.625、左右 0.1875，这里就是把那份权重
                    // 找回来。
                    standard_mask(usize::from(channels))
                };
                // 只接受常见的原生率。端点报出奇怪的值就退回 44.1k，
                // 免得后面按采集率算出来的节奏全错。
                let rate = match wave.nSamplesPerSec {
                    8_000 | 11_025 | 16_000 | 22_050 | 24_000 | 32_000 | 44_100 | 48_000
                    | 88_200 | 96_000 | 176_400 | 192_000 => wave.nSamplesPerSec,
                    _ => RATE,
                };
                (usize::from(channels), mask, rate)
            } else {
                (2usize, 0x1 | 0x2, RATE)
            };
        if !mix.is_null() {
            unsafe { CoTaskMemFree(mix.cast()) };
        }
        let channels = channels.clamp(1, 8);
        let block_align = (channels * 4) as u16;
        // 32 bit 浮点（WAVE_FORMAT_IEEE_FLOAT）而不是 16 bit 整数。指纹的 whitening
        // 对电平的细微差异敏感，16 bit 量化会把微弱的警频/远处路人抹掉。
        let format = WAVEFORMATEX {
            wFormatTag: 3,
            nChannels: channels as u16,
            nSamplesPerSec: rate,
            nAvgBytesPerSec: rate * u32::from(block_align),
            nBlockAlign: block_align,
            wBitsPerSample: 32,
            cbSize: 0,
        };
        // IAudioClient methods in SDK vtable order.
        let initialize: unsafe extern "system" fn(
            Raw,
            AUDCLNT_SHAREMODE,
            u32,
            i64,
            i64,
            *const WAVEFORMATEX,
            *const GUID,
        ) -> HRESULT = unsafe { client.method(3) };
        check(
            unsafe {
                initialize(
                    client.0,
                    AUDCLNT_SHAREMODE_SHARED,
                    AUDCLNT_STREAMFLAGS_LOOPBACK
                        | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                        | AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                    0,
                    0,
                    &format,
                    null(),
                )
            },
            "IAudioClient::Initialize",
        )?;

        let service: unsafe extern "system" fn(Raw, *const GUID, *mut Raw) -> HRESULT =
            unsafe { client.method(14) };
        let mut capture = null_mut();
        check(
            unsafe { service(client.0, &IID_CAPTURE, &mut capture) },
            "IAudioClient::GetService",
        )?;
        let capture = Interface(capture);
        if capture.0.is_null() {
            return Err("Process loopback returned no capture client".into());
        }
        let event = PacketEvent::create()?;
        let set_event: unsafe extern "system" fn(Raw, HANDLE) -> HRESULT =
            unsafe { client.method(13) };
        check(
            unsafe { set_event(client.0, event.0) },
            "IAudioClient::SetEventHandle",
        )?;

        let start: unsafe extern "system" fn(Raw) -> HRESULT = unsafe { client.method(10) };
        check(unsafe { start(client.0) }, "IAudioClient::Start")?;
        Ok(Self {
            capture,
            client,
            event,
            _com: com,
            clock,
            channels,
            mask,
            rate,
        })
    }

    /// 实际采集的采样率（等于请求的端点原生率）。
    pub fn rate(&self) -> u32 {
        self.rate
    }

    /// 采集的声道数：1 是 mid 之外还有几路原始声道。
    pub fn channels(&self) -> usize {
        self.channels
    }

    /// Channel mask reported by the endpoint's native mix format.
    pub fn channel_mask(&self) -> u32 {
        self.mask
    }

    /// Wait for the process-loopback stream's packet signal. The timeout also
    /// lets the caller expire old captions during gaps in audio.
    pub fn wait(&self) -> Result<()> {
        match unsafe { WaitForSingleObject(self.event.0, 25) } {
            WAIT_OBJECT_0 | WAIT_TIMEOUT => Ok(()),
            _ => Err(std::io::Error::last_os_error().into()),
        }
    }

    pub fn read(&self, samples: &mut Vec<f32>) -> Result<Option<Packet>> {
        let next: unsafe extern "system" fn(Raw, *mut u32) -> HRESULT =
            unsafe { self.capture.method(5) };
        let mut frames = 0;
        check(
            unsafe { next(self.capture.0, &mut frames) },
            "IAudioCaptureClient::GetNextPacketSize",
        )?;
        if frames == 0 {
            return Ok(None);
        }
        let buffer: unsafe extern "system" fn(
            Raw,
            *mut *mut u8,
            *mut u32,
            *mut u32,
            *mut u64,
            *mut u64,
        ) -> HRESULT = unsafe { self.capture.method(3) };
        let release: unsafe extern "system" fn(Raw, u32) -> HRESULT =
            unsafe { self.capture.method(4) };
        let (mut data, mut flags, mut qpc) = (null_mut(), 0, 0);
        check(
            unsafe {
                buffer(
                    self.capture.0,
                    &mut data,
                    &mut frames,
                    &mut flags,
                    null_mut(),
                    &mut qpc,
                )
            },
            "IAudioCaptureClient::GetBuffer",
        )?;
        if frames == 0 {
            return Ok(None);
        }
        samples.clear();
        let channels = self.channels;
        // views[0] 是 mid，views[1..] 是每个原始声道。
        let mut views: Vec<Vec<f32>> = (0..=channels.min(MAX_CAPTURE_CHANNELS))
            .map(|_| Vec::with_capacity(frames as usize))
            .collect();
        if flags & AUDCLNT_BUFFERFLAGS_SILENT as u32 != 0 || data.is_null() {
            for view in views.iter_mut() {
                view.resize(frames as usize, 0.0);
            }
        } else {
            // WASAPI owns this buffer until ReleaseBuffer on this same thread.
            // 32 bit float × channels → channels * 4 bytes per frame.
            let frame_bytes = channels * 4;
            let bytes = unsafe { std::slice::from_raw_parts(data, frames as usize * frame_bytes) };
            // 逐帧现开 `Vec` 是每秒几百次分配，而这段跑在采集线程、和 WASAPI
            // 的回调同一条时间线上。8 路以内的声道用一个栈上缓冲就够，超出的
            // 只留前 8 路（WASAPI 的常见上限就是 8）。
            let mut frame = [0.0_f32; MAX_CAPTURE_CHANNELS];
            for chunk in bytes.chunks_exact(frame_bytes) {
                for channel in 0..channels.min(MAX_CAPTURE_CHANNELS) {
                    let b = &chunk[channel * 4..channel * 4 + 4];
                    frame[channel] = f32::from_le_bytes([b[0], b[1], b[2], b[3]]);
                }
                let frame = &frame[..channels.min(MAX_CAPTURE_CHANNELS)];
                // mid 用声道掩码做中置加权下混（和上游 mono() 一致）。每个原始声道
                // 原样留存，供逐视图查询；中置常承载警频/对白，单独留一路很关键。
                views[0].push(crate::downmix::mix_channels(frame, self.mask));
                for (index, sample) in frame.iter().enumerate() {
                    views[index + 1].push(*sample);
                }
            }
        }
        samples.extend_from_slice(&views[0]);
        check(
            unsafe { release(self.capture.0, frames) },
            "IAudioCaptureClient::ReleaseBuffer",
        )?;
        let end = if qpc == 0 || flags & AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR as u32 != 0 {
            self.clock.now()
        } else {
            qpc as f64 / 10_000_000.0 + f64::from(frames) / f64::from(self.rate)
        };
        Ok(Some(Packet {
            end,
            discontinuity: flags & AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY as u32 != 0,
            views,
            rate: self.rate,
        }))
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        let stop: unsafe extern "system" fn(Raw) -> HRESULT = unsafe { self.client.method(11) };
        unsafe { stop(self.client.0) };
    }
}
