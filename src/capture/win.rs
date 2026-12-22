//! WASAPI capture: a mic, or the loopback of an output device or of one process.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;

use anyhow::{Context, Result};
use log::{info, warn};
use wasapi::{
    AudioClient, AudioClientProperties, DeviceEnumerator, Direction, Role, SampleType,
    StreamCategory, StreamMode, WaveFormat, initialize_mta,
};

use super::{Packet, SAMPLE_RATE, Source};

/// The endpoint id of the output device a loopback source records, for the echo canceller.
pub(super) fn aec_reference(source: &Source) -> Option<String> {
    initialize_mta().ok().ok()?;
    let device = match source {
        Source::DeviceId(id) => DeviceEnumerator::new().ok()?.get_device(id).ok()?,
        Source::DeviceLoopback(part) => device_named(Direction::Render, part).ok()?,
        _ => DeviceEnumerator::new()
            .ok()?
            .get_default_device_for_role(Direction::Render, Role::Console)
            .ok()?,
    };
    (device.get_direction() == Direction::Render)
        .then(|| device.get_id().ok())
        .flatten()
}

fn enable_echo_cancellation(client: &AudioClient, reference: Option<String>) {
    match client.is_aec_supported() {
        Ok(true) => {}
        Ok(false) => {
            info!("mic: this device has no echo cancellation; use a headset to avoid echo");
            return;
        }
        Err(e) => {
            warn!("mic: cannot check echo cancellation: {e}");
            return;
        }
    }
    let result = client
        .get_aec_control()
        .and_then(|control| control.set_echo_cancellation_render_endpoint(reference));
    match result {
        Ok(()) => info!("mic: echo cancellation on"),
        Err(e) => warn!("mic: cannot turn on echo cancellation: {e}"),
    }
}

fn device_named(direction: Direction, part: &str) -> Result<wasapi::Device> {
    let needle = part.to_lowercase();
    for device in &DeviceEnumerator::new()?.get_device_collection(direction)? {
        let device = device?;
        if device.get_friendlyname()?.to_lowercase().contains(&needle) {
            return Ok(device);
        }
    }
    anyhow::bail!("no active {direction:?} device with \"{part}\" in its name")
}

pub(super) fn capture_loop(
    source: Source,
    channel: usize,
    aec_reference: Option<String>,
    tx: Sender<Packet>,
    stop: Arc<AtomicBool>,
) -> Result<()> {
    initialize_mta().ok()?;
    let format = WaveFormat::new(32, 32, SampleType::Float, SAMPLE_RATE as usize, 1, None);
    // Initialising a render device for capture gives a loopback stream.
    let (mut client, is_mic) = match &source {
        Source::Mic => (
            DeviceEnumerator::new()?
                .get_default_device_for_role(Direction::Capture, Role::Communications)?
                .get_iaudioclient()?,
            true,
        ),
        Source::MicNamed(part) => (device_named(Direction::Capture, part)?.get_iaudioclient()?, true),
        Source::SystemLoopback => (
            DeviceEnumerator::new()?
                .get_default_device_for_role(Direction::Render, Role::Console)?
                .get_iaudioclient()?,
            false,
        ),
        Source::DeviceLoopback(part) => {
            (device_named(Direction::Render, part)?.get_iaudioclient()?, false)
        }
        Source::DeviceId(id) => {
            let device = DeviceEnumerator::new()?.get_device(id)?;
            let is_mic = device.get_direction() == Direction::Capture;
            (device.get_iaudioclient()?, is_mic)
        }
        Source::ProcessLoopback { pid, tree } => {
            (AudioClient::new_application_loopback_client(*pid, *tree)?, false)
        }
    };
    if is_mic {
        // The communications category turns on the device's voice effects, echo cancellation included.
        let properties = AudioClientProperties::new().set_category(StreamCategory::Communications);
        if let Err(e) = client.set_properties(properties) {
            warn!("mic: cannot set the communications category: {e}");
        }
    }
    let mode = StreamMode::EventsShared {
        autoconvert: true,
        buffer_duration_hns: 2_000_000,
    };
    client
        .initialize_client(&format, Direction::Capture, mode, None)
        .with_context(|| format!("cannot open {source:?}"))?;
    if is_mic {
        enable_echo_cancellation(&client, aec_reference);
    }
    let event = client.set_get_eventhandle()?;
    let capture = client.get_audiocaptureclient()?;
    client.start_stream()?;

    let mut buffer = Vec::new();
    while !stop.load(Ordering::Relaxed) {
        // Loopback signals nothing while silent, so a timeout is normal here.
        let _ = event.wait_for_event(200);
        loop {
            let frames = capture.get_next_packet_size()?.unwrap_or(0) as usize;
            if frames == 0 {
                break;
            }
            buffer.resize(frames * 4, 0);
            let (read, info) = capture.read_from_device(&mut buffer)?;
            if read == 0 {
                break;
            }
            let samples = buffer[..read as usize * 4]
                .chunks_exact(4)
                .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
                .collect();
            let timestamp = (!info.flags.timestamp_error && info.timestamp != 0)
                .then_some(info.timestamp);
            if tx
                .send(Packet {
                    channel,
                    timestamp,
                    samples,
                })
                .is_err()
            {
                break;
            }
        }
    }
    client.stop_stream()?;
    Ok(())
}

/// The name of a device by its endpoint id, for call.json.
pub fn device_name(id: Option<&str>, fallback: &str) -> String {
    let Some(id) = id else {
        return fallback.to_string();
    };
    DeviceEnumerator::new()
        .and_then(|e| e.get_device(id))
        .and_then(|d| d.get_friendlyname())
        .unwrap_or_else(|_| fallback.to_string())
}
