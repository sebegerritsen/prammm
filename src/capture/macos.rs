//! Core Audio capture (macOS 14.4 and later): a mic, or the audio that apps play, through a
//! process tap. A tap is read through a private aggregate device that only Prammm sees.
//!
//! Core Audio calls `io_proc` on its own real-time thread with the device's rate and channels;
//! the capture thread mixes to mono, resamples to 16 kHz and timestamps the packets.

use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use log::info;
use objc2::AnyThread;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_core_audio::{
    AudioDeviceCreateIOProcID, AudioDeviceDestroyIOProcID, AudioDeviceIOProcID, AudioDeviceStart,
    AudioDeviceStop, AudioHardwareCreateAggregateDevice, AudioHardwareCreateProcessTap,
    AudioHardwareDestroyAggregateDevice, AudioHardwareDestroyProcessTap, AudioObjectID,
    CATapDescription, CATapMuteBehavior, kAudioAggregateDeviceIsPrivateKey,
    kAudioAggregateDeviceIsStackedKey, kAudioAggregateDeviceMainSubDeviceKey,
    kAudioAggregateDeviceNameKey, kAudioAggregateDeviceSubDeviceListKey,
    kAudioAggregateDeviceTapAutoStartKey, kAudioAggregateDeviceTapListKey,
    kAudioAggregateDeviceUIDKey, kAudioSubDeviceUIDKey, kAudioSubTapDriftCompensationKey,
    kAudioSubTapUIDKey,
};
use objc2_core_audio_types::{AudioBuffer, AudioBufferList, AudioTimeStamp, AudioTimeStampFlags};
use objc2_core_foundation::CFDictionary;
use objc2_foundation::{NSArray, NSDictionary, NSNumber, NSString, NSUUID};

use super::resample::{Resampler, downmix};
use super::{Packet, SAMPLE_RATE, Source, TICKS_PER_SECOND};
use crate::coreaudio as ca;

/// A source that sends nothing for this long is gone (device unplugged, tap removed).
const SILENT_DEVICE: Duration = Duration::from_secs(3);
/// A jump in the input clock larger than this starts a new timestamp anchor.
const CLOCK_GAP_NS: u64 = 50_000_000;

/// No echo canceller is set up on macOS: use a headset to keep the others out of "Me".
pub(super) fn aec_reference(_source: &Source) -> Option<String> {
    None
}

/// The name of an input device by its UID, for call.json.
pub fn device_name(id: Option<&str>, fallback: &str) -> String {
    id.and_then(|uid| ca::device_by_uid(uid).ok())
        .and_then(|device| ca::name(device).ok())
        .unwrap_or_else(|| fallback.to_string())
}

/// Audio as Core Audio delivered it, mixed to mono.
struct Raw {
    host_ns: Option<u64>,
    samples: Vec<f32>,
}

#[derive(Clone, Copy)]
enum Buffers {
    /// Every channel of every buffer (a mic).
    All,
    /// Only the last buffer: an aggregate device lists its tap after its devices' inputs.
    Last,
}

struct Callback {
    tx: Sender<Raw>,
    buffers: Buffers,
}

/// Runs on Core Audio's IO thread: copy, mix to mono and hand over. Nothing that can block.
unsafe extern "C-unwind" fn io_proc(
    _device: AudioObjectID,
    _now: NonNull<AudioTimeStamp>,
    input: NonNull<AudioBufferList>,
    input_time: NonNull<AudioTimeStamp>,
    _output: NonNull<AudioBufferList>,
    _output_time: NonNull<AudioTimeStamp>,
    client: *mut c_void,
) -> i32 {
    // SAFETY: `client` is the Box<Callback> that `IoProc` owns and frees only after
    // AudioDeviceDestroyIOProcID, so it outlives every call.
    let state = unsafe { &*(client as *const Callback) };
    // SAFETY: Core Audio passes a valid buffer list with mNumberBuffers entries.
    let list = unsafe { input.as_ref() };
    let all = unsafe { std::slice::from_raw_parts(list.mBuffers.as_ptr(), list.mNumberBuffers as usize) };
    let chosen: &[AudioBuffer] = match state.buffers {
        Buffers::All => all,
        Buffers::Last => all.last().map(std::slice::from_ref).unwrap_or(&[]),
    };
    let mut mono: Vec<f32> = Vec::new();
    let mut mixed = 0usize;
    for buffer in chosen {
        if buffer.mData.is_null() || buffer.mNumberChannels == 0 {
            continue;
        }
        // SAFETY: the device's format is 32-bit float (checked before starting).
        let data = unsafe {
            std::slice::from_raw_parts(buffer.mData as *const f32, buffer.mDataByteSize as usize / 4)
        };
        let one = downmix(data, buffer.mNumberChannels as usize);
        if mono.is_empty() {
            mono = one;
        } else {
            mono.iter_mut().zip(one).for_each(|(a, b)| *a += b);
        }
        mixed += 1;
    }
    if mixed == 0 {
        return 0;
    }
    if mixed > 1 {
        mono.iter_mut().for_each(|s| *s /= mixed as f32);
    }
    // SAFETY: valid for the duration of the call.
    let time = unsafe { input_time.as_ref() };
    let host_ns = time
        .mFlags
        .contains(AudioTimeStampFlags::HostTimeValid)
        .then(|| unsafe { objc2_core_audio::AudioConvertHostTimeToNanos(time.mHostTime) });
    let _ = state.tx.send(Raw { host_ns, samples: mono });
    0
}

/// An IO proc running on a device; stopped and removed on drop.
struct IoProc {
    device: AudioObjectID,
    id: AudioDeviceIOProcID,
    state: *mut Callback,
}

impl IoProc {
    fn start(device: AudioObjectID, buffers: Buffers, tx: Sender<Raw>) -> Result<Self> {
        let state = Box::into_raw(Box::new(Callback { tx, buffers }));
        let mut id: AudioDeviceIOProcID = None;
        // SAFETY: `state` stays valid until Drop destroys the IO proc.
        let status = unsafe {
            AudioDeviceCreateIOProcID(device, Some(io_proc), state as *mut c_void, NonNull::from(&mut id))
        };
        if let Err(e) = ca::check(status, "adding a recorder to the audio device") {
            // SAFETY: Core Audio did not take it.
            drop(unsafe { Box::from_raw(state) });
            return Err(e);
        }
        let running = Self { device, id, state };
        // SAFETY: the IO proc was just created on this device.
        let status = unsafe { AudioDeviceStart(device, id) };
        ca::check(status, "starting the audio device")?;
        Ok(running)
    }
}

impl Drop for IoProc {
    fn drop(&mut self) {
        // SAFETY: created in `start`; after destroy Core Audio no longer calls io_proc.
        unsafe {
            AudioDeviceStop(self.device, self.id);
            AudioDeviceDestroyIOProcID(self.device, self.id);
            drop(Box::from_raw(self.state));
        }
    }
}

/// A process tap and the private aggregate device it is read through.
struct Tap {
    tap: AudioObjectID,
    aggregate: AudioObjectID,
}

impl Tap {
    /// `processes`: the audio objects to record; None records everything but Prammm itself.
    fn create(processes: Option<&[AudioObjectID]>) -> Result<Self> {
        let numbers = |ids: &[AudioObjectID]| {
            let numbers: Vec<Retained<NSNumber>> = ids.iter().map(|&id| NSNumber::new_u32(id)).collect();
            NSArray::from_retained_slice(&numbers)
        };
        // SAFETY: plain Objective-C object setup.
        let description = unsafe {
            match processes {
                Some(ids) => CATapDescription::initMonoMixdownOfProcesses(CATapDescription::alloc(), &numbers(ids)),
                None => {
                    let own: Vec<AudioObjectID> = ca::process_object(std::process::id() as i32).into_iter().collect();
                    CATapDescription::initMonoGlobalTapButExcludeProcesses(CATapDescription::alloc(), &numbers(&own))
                }
            }
        };
        // SAFETY: setters on an object we own.
        let tap_uid = unsafe {
            description.setName(&NSString::from_str("Prammm"));
            description.setPrivate(true);
            description.setMuteBehavior(CATapMuteBehavior::Unmuted);
            description.UUID().UUIDString().to_string()
        };
        let mut tap: AudioObjectID = 0;
        // SAFETY: valid description and out-parameter.
        let status = unsafe { AudioHardwareCreateProcessTap(Some(&description), &mut tap) };
        ca::check(status, "creating the audio tap (macOS 14.4 or later is needed)")?;

        match Self::aggregate(&tap_uid) {
            Ok(aggregate) => Ok(Self { tap, aggregate }),
            Err(e) => {
                // SAFETY: created above.
                unsafe { AudioHardwareDestroyProcessTap(tap) };
                Err(e)
            }
        }
    }

    /// A private aggregate device around the default output and the tap, as Apple's sample does.
    fn aggregate(tap_uid: &str) -> Result<AudioObjectID> {
        let output_uid = ca::uid(ca::default_output()?)?;
        let key = |k: &std::ffi::CStr| NSString::from_str(k.to_str().expect("ASCII key"));
        let string = |s: &str| -> Retained<AnyObject> { NSString::from_str(s).into() };
        let yes = || -> Retained<AnyObject> { NSNumber::new_bool(true).into() };
        let no = || -> Retained<AnyObject> { NSNumber::new_bool(false).into() };
        let dict = |pairs: Vec<(Retained<NSString>, Retained<AnyObject>)>| {
            let keys: Vec<&NSString> = pairs.iter().map(|(k, _)| &**k).collect();
            let values: Vec<&AnyObject> = pairs.iter().map(|(_, v)| &**v).collect();
            NSDictionary::<NSString, AnyObject>::from_slices(&keys, &values)
        };
        let sub_device = dict(vec![(key(kAudioSubDeviceUIDKey), string(&output_uid))]);
        let sub_tap = dict(vec![
            (key(kAudioSubTapUIDKey), string(tap_uid)),
            (key(kAudioSubTapDriftCompensationKey), yes()),
        ]);
        let description = dict(vec![
            (key(kAudioAggregateDeviceNameKey), string("Prammm call audio")),
            (key(kAudioAggregateDeviceUIDKey), string(&NSUUID::new().UUIDString().to_string())),
            (key(kAudioAggregateDeviceMainSubDeviceKey), string(&output_uid)),
            (key(kAudioAggregateDeviceIsPrivateKey), yes()),
            (key(kAudioAggregateDeviceIsStackedKey), no()),
            (key(kAudioAggregateDeviceTapAutoStartKey), yes()),
            (
                key(kAudioAggregateDeviceSubDeviceListKey),
                NSArray::from_retained_slice(&[sub_device]).into(),
            ),
            (
                key(kAudioAggregateDeviceTapListKey),
                NSArray::from_retained_slice(&[sub_tap]).into(),
            ),
        ]);
        // SAFETY: NSDictionary and CFDictionary are toll-free bridged.
        let cf: &CFDictionary = unsafe { &*(Retained::as_ptr(&description) as *const CFDictionary) };
        let mut aggregate: AudioObjectID = 0;
        // SAFETY: valid description and out-parameter.
        let status = unsafe { AudioHardwareCreateAggregateDevice(cf, NonNull::from(&mut aggregate)) };
        ca::check(status, "creating the private recording device")?;
        Ok(aggregate)
    }
}

impl Drop for Tap {
    fn drop(&mut self) {
        // SAFETY: created in `create`; the IO proc on the aggregate is already gone.
        unsafe {
            AudioHardwareDestroyAggregateDevice(self.aggregate);
            AudioHardwareDestroyProcessTap(self.tap);
        }
    }
}

/// What keeps a source running. Field order matters: the IO proc stops before the tap goes.
struct Running {
    _io: IoProc,
    _tap: Option<Tap>,
    rate: f64,
}

fn open(source: &Source, tx: Sender<Raw>) -> Result<Running> {
    let mic = |device: AudioObjectID| -> Result<Running> {
        ca::input_format(device)?;
        let rate = ca::nominal_rate(device)?;
        info!("mic: {} at {rate} Hz", ca::name(device).unwrap_or_default());
        Ok(Running { _io: IoProc::start(device, Buffers::All, tx.clone())?, _tap: None, rate })
    };
    let tap = |processes: Option<&[AudioObjectID]>| -> Result<Running> {
        let tap = Tap::create(processes)?;
        ca::input_format(tap.aggregate)?;
        let rate = ca::nominal_rate(tap.aggregate)?;
        info!("call audio: tap at {rate} Hz");
        let io = IoProc::start(tap.aggregate, Buffers::Last, tx.clone())?;
        Ok(Running { _io: io, _tap: Some(tap), rate })
    };
    match source {
        Source::Mic => mic(ca::default_input()?),
        Source::MicNamed(part) => mic(ca::input_named(part)?),
        Source::DeviceId(uid) => {
            let device = ca::device_by_uid(uid)?;
            if ca::has_input(device) {
                mic(device)
            } else {
                // An output device: what is played anywhere, as on Windows' loopback.
                tap(None)
            }
        }
        Source::SystemLoopback => tap(None),
        Source::DeviceLoopback(_) => bail!("recording one output device is not available on macOS; use the system audio"),
        Source::ProcessLoopback { pid, tree } => {
            let objects = process_objects(*pid, *tree)?;
            tap(Some(&objects))
        }
    }
}

/// The audio objects of a process, and of its child processes when `tree`.
fn process_objects(pid: u32, tree: bool) -> Result<Vec<AudioObjectID>> {
    use sysinfo::{Pid, ProcessesToUpdate, System};
    let mut sys = System::new();
    sys.refresh_processes(ProcessesToUpdate::All, true);
    let descends = |mut current: Pid| {
        for _ in 0..8 {
            if current.as_u32() == pid {
                return true;
            }
            match sys.process(current).and_then(|p| p.parent()) {
                Some(parent) => current = parent,
                None => return false,
            }
        }
        false
    };
    let objects: Vec<AudioObjectID> = ca::processes()?
        .into_iter()
        .filter(|p| p.pid as u32 == pid || (tree && descends(Pid::from_u32(p.pid as u32))))
        .map(|p| p.object)
        .collect();
    if objects.is_empty() {
        bail!("process {pid} has not played any audio");
    }
    Ok(objects)
}

pub(super) fn capture_loop(
    source: Source,
    channel: usize,
    _aec_reference: Option<String>,
    tx: Sender<Packet>,
    stop: Arc<AtomicBool>,
) -> Result<()> {
    let (raw_tx, raw_rx) = mpsc::channel::<Raw>();
    let running = open(&source, raw_tx).with_context(|| format!("cannot open {source:?}"))?;
    let mut resampler = Resampler::new(running.rate, SAMPLE_RATE as f64);
    // Output samples are timed from an anchor: a host time and the samples sent before it.
    let mut anchor: Option<(u64, u64)> = None;
    let mut expected_ns: Option<u64> = None;
    let mut sent: u64 = 0;
    let mut last_data = Instant::now();

    while !stop.load(Ordering::Relaxed) {
        let raw = match raw_rx.recv_timeout(Duration::from_millis(200)) {
            Ok(raw) => raw,
            Err(RecvTimeoutError::Timeout) => {
                if last_data.elapsed() >= SILENT_DEVICE {
                    bail!("no audio from {source:?} for {} s", SILENT_DEVICE.as_secs());
                }
                continue;
            }
            Err(RecvTimeoutError::Disconnected) => break,
        };
        last_data = Instant::now();
        if let Some(ns) = raw.host_ns {
            if expected_ns.is_none_or(|e| ns.abs_diff(e) > CLOCK_GAP_NS) {
                anchor = Some((ns / 100, sent));
            }
            let duration_ns = raw.samples.len() as f64 / running.rate * 1e9;
            expected_ns = Some(ns + duration_ns as u64);
        }
        let samples = resampler.process(&raw.samples);
        if samples.is_empty() {
            continue;
        }
        let timestamp = anchor.map(|(ticks, at)| ticks + (sent - at) * TICKS_PER_SECOND / SAMPLE_RATE as u64);
        sent += samples.len() as u64;
        if tx.send(Packet { channel, timestamp, samples }).is_err() {
            break;
        }
    }
    drop(running);
    Ok(())
}
