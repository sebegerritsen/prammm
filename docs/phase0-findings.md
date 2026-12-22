# Phase 0 findings (11 Dec 2026)

Measured on a Dell Pro Max 16 (Core Ultra 7 255H, 32 GB RAM), new Teams (MSIX) 26304.

## Transcription
- The official `sherpa-onnx` crate (2.0.4) loads Parakeet TDT 0.6B v3 int8 with `model_type = "nemo_transducer"`. No subprocess fallback is needed.
- Speed on CPU with 4 threads is a real-time factor (RTF) of 0.02–0.05. 6 minutes of audio takes 19 s, so one hour takes about 3 minutes. Memory is about 0.8 GB.
- English and German are correct on the model's sample clips. Dutch is readable through the webcam mic from a distance. Short Dutch words like "test" can come out wrong.

## Call detection
- ms-teams.exe (the `--process_type=native_module` child) opens a **capture** session on the mic Teams uses and a **render** session on its output device.
  - Both appear within 2 s of joining a call and disappear within 2 s of leaving.
- Muting doesn't end the capture session.
- Teams' msedgewebview2 children open short render sessions for UI sounds (ring, join/leave), so they must not count as a call.
- Teams uses its own device choice, not the Windows default. Here the call used the laptop mic array while Windows' default mic was the webcam.
- The CapabilityAccessManager mic registry is not updated on this machine, so it's useless as a signal.

## Recording the other side
| Method | Result |
|---|---|
| Process loopback, Teams root pid + tree | digital silence |
| Process loopback, native_module pid only | sound, but not usable speech |
| **Device loopback of Teams' output device** | **clean call audio** |

Decision: record the loopback of the device Teams' render session is on. Other apps playing on that device during a call are recorded too.

## My channel
- Record the mic Teams' capture session is on.
- On speakers, that mic hears the call (echo). Next steps:
  - Try Windows AEC on the capture stream (`wasapi` `aec` example).
  - Fall back to the text-overlap filter.

## Sync
- Aligning on WASAPI QPC timestamps keeps both channels in step. In the tests, the same sentence started at the same second on both channels.
- Loopback delivers no packets while silent, so the writer pads it.
