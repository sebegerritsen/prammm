//! Small safe wrappers around Core Audio's property calls (macOS): devices, their names and
//! formats, and the processes that use audio (macOS 14 and later).

use std::ffi::c_void;
use std::mem::{MaybeUninit, size_of};
use std::ptr::{NonNull, null};

use anyhow::{Result, bail};
use objc2_core_audio::{
    AudioObjectGetPropertyData, AudioObjectGetPropertyDataSize, AudioObjectID,
    AudioObjectPropertyAddress, AudioObjectPropertyScope, AudioObjectPropertySelector,
    kAudioDevicePropertyDeviceUID, kAudioDevicePropertyNominalSampleRate,
    kAudioDevicePropertyStreams, kAudioStreamPropertyVirtualFormat,
    kAudioHardwarePropertyDefaultInputDevice, kAudioHardwarePropertyDefaultOutputDevice,
    kAudioHardwarePropertyDevices, kAudioHardwarePropertyProcessObjectList,
    kAudioHardwarePropertyTranslatePIDToProcessObject, kAudioObjectPropertyElementMain,
    kAudioObjectPropertyName, kAudioObjectPropertyScopeGlobal, kAudioObjectPropertyScopeInput,
    kAudioObjectSystemObject, kAudioProcessPropertyBundleID, kAudioProcessPropertyDevices,
    kAudioProcessPropertyIsRunningInput, kAudioProcessPropertyIsRunningOutput,
    kAudioProcessPropertyPID,
};
use objc2_core_audio_types::{AudioStreamBasicDescription, kAudioFormatFlagIsFloat, kAudioFormatLinearPCM};
use objc2_core_foundation::{CFRetained, CFString};

pub const SYSTEM: AudioObjectID = kAudioObjectSystemObject as AudioObjectID;
pub const GLOBAL: AudioObjectPropertyScope = kAudioObjectPropertyScopeGlobal;
pub const INPUT: AudioObjectPropertyScope = kAudioObjectPropertyScopeInput;

fn address(selector: AudioObjectPropertySelector, scope: AudioObjectPropertyScope) -> AudioObjectPropertyAddress {
    AudioObjectPropertyAddress {
        mSelector: selector,
        mScope: scope,
        mElement: kAudioObjectPropertyElementMain,
    }
}

/// Turns an OSStatus into an error, with its four-letter code when it has one.
pub fn check(status: i32, what: &str) -> Result<()> {
    if status == 0 {
        return Ok(());
    }
    let bytes = status.to_be_bytes();
    if bytes.iter().all(|b| b.is_ascii_graphic() || *b == b' ') {
        bail!("{what} failed ('{}')", String::from_utf8_lossy(&bytes));
    }
    bail!("{what} failed (OSStatus {status})")
}

/// A fixed-size property, with an optional qualifier.
fn get_with<T: Copy, Q>(
    object: AudioObjectID,
    selector: AudioObjectPropertySelector,
    scope: AudioObjectPropertyScope,
    qualifier: Option<&Q>,
) -> Result<T> {
    let address = address(selector, scope);
    let mut value = MaybeUninit::<T>::zeroed();
    let mut size = size_of::<T>() as u32;
    let (q_size, q_ptr) = match qualifier {
        Some(q) => (size_of::<Q>() as u32, q as *const Q as *const c_void),
        None => (0, null()),
    };
    // SAFETY: `value` has room for `size` bytes, and T is plain data (ids, numbers, structs).
    let status = unsafe {
        AudioObjectGetPropertyData(
            object,
            NonNull::from(&address),
            q_size,
            q_ptr,
            NonNull::from(&mut size),
            NonNull::new_unchecked(value.as_mut_ptr() as *mut c_void),
        )
    };
    check(status, "reading an audio property")?;
    // SAFETY: zeroed is a valid value for these plain-data types, and Core Audio filled it.
    Ok(unsafe { value.assume_init() })
}

pub fn get<T: Copy>(object: AudioObjectID, selector: AudioObjectPropertySelector, scope: AudioObjectPropertyScope) -> Result<T> {
    get_with::<T, ()>(object, selector, scope, None)
}

/// A property that is an array of `T`.
pub fn get_list<T: Copy>(object: AudioObjectID, selector: AudioObjectPropertySelector, scope: AudioObjectPropertyScope) -> Result<Vec<T>> {
    let address = address(selector, scope);
    let mut size = 0u32;
    // SAFETY: plain out-parameter.
    let status = unsafe {
        AudioObjectGetPropertyDataSize(object, NonNull::from(&address), 0, null(), NonNull::from(&mut size))
    };
    check(status, "reading an audio property size")?;
    let count = size as usize / size_of::<T>();
    if count == 0 {
        return Ok(Vec::new());
    }
    let mut items: Vec<MaybeUninit<T>> = (0..count).map(|_| MaybeUninit::zeroed()).collect();
    let mut size = (count * size_of::<T>()) as u32;
    // SAFETY: `items` has room for `size` bytes.
    let status = unsafe {
        AudioObjectGetPropertyData(
            object,
            NonNull::from(&address),
            0,
            null(),
            NonNull::from(&mut size),
            NonNull::new_unchecked(items.as_mut_ptr() as *mut c_void),
        )
    };
    check(status, "reading an audio property")?;
    items.truncate(size as usize / size_of::<T>());
    // SAFETY: zeroed or filled by Core Audio; T is plain data.
    Ok(items.into_iter().map(|i| unsafe { i.assume_init() }).collect())
}

/// A string property (a CFString the caller owns).
pub fn get_string(object: AudioObjectID, selector: AudioObjectPropertySelector, scope: AudioObjectPropertyScope) -> Result<String> {
    let raw: *const CFString = get(object, selector, scope)?;
    let Some(raw) = NonNull::new(raw as *mut CFString) else {
        bail!("an audio property has no text");
    };
    // SAFETY: Core Audio returns this string retained ("copy" rule); we release it.
    let string = unsafe { CFRetained::from_raw(raw) };
    Ok(string.to_string())
}

pub fn default_input() -> Result<AudioObjectID> {
    let id: AudioObjectID = get(SYSTEM, kAudioHardwarePropertyDefaultInputDevice, GLOBAL)?;
    if id == 0 {
        bail!("this Mac has no microphone");
    }
    Ok(id)
}

pub fn default_output() -> Result<AudioObjectID> {
    let id: AudioObjectID = get(SYSTEM, kAudioHardwarePropertyDefaultOutputDevice, GLOBAL)?;
    if id == 0 {
        bail!("this Mac has no audio output");
    }
    Ok(id)
}

pub fn devices() -> Result<Vec<AudioObjectID>> {
    get_list(SYSTEM, kAudioHardwarePropertyDevices, GLOBAL)
}

pub fn name(device: AudioObjectID) -> Result<String> {
    get_string(device, kAudioObjectPropertyName, GLOBAL)
}

pub fn uid(device: AudioObjectID) -> Result<String> {
    get_string(device, kAudioDevicePropertyDeviceUID, GLOBAL)
}

pub fn has_input(device: AudioObjectID) -> bool {
    get_list::<AudioObjectID>(device, kAudioDevicePropertyStreams, INPUT).is_ok_and(|s| !s.is_empty())
}

pub fn device_by_uid(wanted: &str) -> Result<AudioObjectID> {
    for device in devices()? {
        if uid(device).is_ok_and(|u| u == wanted) {
            return Ok(device);
        }
    }
    bail!("the audio device {wanted} is gone")
}

/// The first input device whose name contains `part` (any case).
pub fn input_named(part: &str) -> Result<AudioObjectID> {
    let needle = part.to_lowercase();
    for device in devices()? {
        if has_input(device) && name(device).is_ok_and(|n| n.to_lowercase().contains(&needle)) {
            return Ok(device);
        }
    }
    bail!("no microphone with \"{part}\" in its name")
}

pub fn nominal_rate(device: AudioObjectID) -> Result<f64> {
    get(device, kAudioDevicePropertyNominalSampleRate, GLOBAL)
}

/// The input format of a device, checked to be 32-bit float (what Core Audio uses by default).
pub fn input_format(device: AudioObjectID) -> Result<AudioStreamBasicDescription> {
    // Same selector as the deprecated kAudioDevicePropertyStreamFormat: the first input stream's format.
    let format: AudioStreamBasicDescription = get(device, kAudioStreamPropertyVirtualFormat, INPUT)?;
    if format.mFormatID != kAudioFormatLinearPCM
        || format.mFormatFlags & kAudioFormatFlagIsFloat == 0
        || format.mBitsPerChannel != 32
    {
        bail!(
            "the device delivers {} bit audio that is not float; Prammm needs 32-bit float",
            format.mBitsPerChannel
        );
    }
    Ok(format)
}

/// A process that has used audio since it started.
#[derive(Debug, Clone)]
pub struct AudioProcess {
    pub object: AudioObjectID,
    pub pid: i32,
    pub bundle_id: String,
    pub running_input: bool,
    pub running_output: bool,
}

impl AudioProcess {
    /// The input devices it records from right now.
    pub fn input_devices(&self) -> Vec<AudioObjectID> {
        get_list(self.object, kAudioProcessPropertyDevices, INPUT).unwrap_or_default()
    }
}

/// The processes Core Audio knows (macOS 14 and later).
pub fn processes() -> Result<Vec<AudioProcess>> {
    let objects: Vec<AudioObjectID> = get_list(SYSTEM, kAudioHardwarePropertyProcessObjectList, GLOBAL)?;
    Ok(objects
        .into_iter()
        .filter_map(|object| {
            Some(AudioProcess {
                object,
                pid: get(object, kAudioProcessPropertyPID, GLOBAL).ok()?,
                bundle_id: get_string(object, kAudioProcessPropertyBundleID, GLOBAL).unwrap_or_default(),
                running_input: get::<u32>(object, kAudioProcessPropertyIsRunningInput, GLOBAL).is_ok_and(|v| v != 0),
                running_output: get::<u32>(object, kAudioProcessPropertyIsRunningOutput, GLOBAL).is_ok_and(|v| v != 0),
            })
        })
        .collect())
}

/// The audio object of a process, or None when it has not used audio.
pub fn process_object(pid: i32) -> Option<AudioObjectID> {
    get_with::<AudioObjectID, i32>(SYSTEM, kAudioHardwarePropertyTranslatePIDToProcessObject, GLOBAL, Some(&pid))
        .ok()
        .filter(|&id| id != 0)
}
