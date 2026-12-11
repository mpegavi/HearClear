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
                CoInitializeEx, CoUninitialize, StructuredStorage::PROPVARIANT, BLOB,
                COINIT_MULTITHREADED,
            },
            Performance::{QueryPerformanceCounter, QueryPerformanceFrequency},
            Threading::{CreateEventW, WaitForSingleObject},
            Variant::VT_BLOB,
        },
    },
};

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

pub struct Capture {
    capture: Interface,
    client: Interface,
    event: PacketEvent,
    _com: Com,
    clock: Clock,
}

pub struct Packet {
    pub end: f64,
    pub discontinuity: bool,
    pub left: Vec<f32>,
    pub right: Vec<f32>,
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

        // 32 bit 浮点（WAVE_FORMAT_IEEE_FLOAT）而不是 16 bit 整数。指纹的 whitening
        // 对电平的细微差异敏感，16 bit 量化会把微弱的警频/远处路人抹掉；浮点省掉
        // 这一层量化，也让「只在一侧」的语音保留完整动态范围。AUTOCONVERTPCM 由
        // Windows 负责把游戏的混音格式转成 2ch/float32/44.1k。
        let format = WAVEFORMATEX {
            wFormatTag: 3,
            nChannels: 2,
            nSamplesPerSec: RATE,
            nAvgBytesPerSec: RATE * 8,
            nBlockAlign: 8,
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
        })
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
        let mut left_channel = Vec::with_capacity(frames as usize);
        let mut right_channel = Vec::with_capacity(frames as usize);
        if flags & AUDCLNT_BUFFERFLAGS_SILENT as u32 != 0 || data.is_null() {
            samples.resize(frames as usize, 0.0);
            left_channel.resize(frames as usize, 0.0);
            right_channel.resize(frames as usize, 0.0);
        } else {
            // WASAPI owns this buffer until ReleaseBuffer on this same thread.
            // 32 bit float × 2 channels → 8 bytes per frame.
            let bytes = unsafe { std::slice::from_raw_parts(data, frames as usize * 8) };
            for frame in bytes.as_chunks::<8>().0 {
                let left = f32::from_le_bytes([frame[0], frame[1], frame[2], frame[3]]);
                let right = f32::from_le_bytes([frame[4], frame[5], frame[6], frame[7]]);
                // A voice on one side stays intact. Similar sides stay averaged.
                //
                // The dominant side keeps its **sign**: an earlier version took
                // the absolute value here and flattened the waveform to a
                // half-wave, which no longer lines up with the signed
                // reference fingerprints and cost us most of the hits.
                let mixed = crate::downmix::mix_stereo_f32(left, right);
                samples.push(mixed);
                left_channel.push(left);
                right_channel.push(right);
            }
        }
        check(
            unsafe { release(self.capture.0, frames) },
            "IAudioCaptureClient::ReleaseBuffer",
        )?;
        let end = if qpc == 0 || flags & AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR as u32 != 0 {
            self.clock.now()
        } else {
            qpc as f64 / 10_000_000.0 + f64::from(frames) / f64::from(RATE)
        };
        Ok(Some(Packet {
            end,
            discontinuity: flags & AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY as u32 != 0,
            left: left_channel,
            right: right_channel,
        }))
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        let stop: unsafe extern "system" fn(Raw) -> HRESULT = unsafe { self.client.method(11) };
        unsafe { stop(self.client.0) };
    }
}
