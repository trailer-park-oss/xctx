use crate::{ACTIVE, POLL, Signal, control_state, request_finish};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, Sample, SampleFormat, SizedSample, Stream};
use rtrb::Producer;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::mpsc::SyncSender;
use std::thread;

pub(crate) const RATE: u32 = 16_000;
pub(crate) const MAX_SECONDS: u64 = 30;
const MAX_SAMPLES: usize = RATE as usize * MAX_SECONDS as usize;
const CAPTURE_OK: u8 = 0;
const DEVICE_LOST: u8 = 1;
const AUDIO_OVERRUN: u8 = 2;

#[cfg(target_os = "macos")]
fn authorize(control: &AtomicU8) -> Result<bool, String> {
    use std::sync::mpsc::{RecvTimeoutError, sync_channel};

    use block2::RcBlock;
    use objc2::runtime::Bool;
    use objc2_av_foundation::{AVAuthorizationStatus, AVCaptureDevice, AVMediaTypeAudio};

    const DENIED: &str = "Microphone access is denied. Allow xctx in System Settings → Privacy & Security → Microphone.";
    // SAFETY: AVMediaTypeAudio is the framework's static audio authorization key.
    let audio = unsafe { AVMediaTypeAudio }.ok_or("Microphone authorization is unavailable.")?;
    // SAFETY: Audio is one of the two supported media types.
    match unsafe { AVCaptureDevice::authorizationStatusForMediaType(audio) } {
        AVAuthorizationStatus::Authorized => Ok(true),
        AVAuthorizationStatus::NotDetermined => {
            let (tx, rx) = sync_channel(1);
            let reply = RcBlock::new(move |allowed: Bool| {
                let _ = tx.try_send(allowed.as_bool());
            });
            // SAFETY: The framework copies the block; its only capture is a thread-safe sender.
            unsafe { AVCaptureDevice::requestAccessForMediaType_completionHandler(audio, &reply) };
            while control_state(control) == ACTIVE {
                match rx.recv_timeout(POLL) {
                    Ok(true) => return Ok(true),
                    Ok(false) => return Err(DENIED.into()),
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => break,
                }
            }
            Ok(false)
        }
        _ => Err(DENIED.into()),
    }
}

pub(crate) fn run(
    producer: Producer<f32>,
    control: Arc<AtomicU8>,
    closed: Arc<AtomicBool>,
    signals: SyncSender<Signal>,
) {
    let fault = Arc::new(AtomicU8::new(CAPTURE_OK));
    let result = (|| {
        let Some(stream) = open(producer, &control, &fault)? else {
            return Ok(());
        };
        if control_state(&control) != ACTIVE {
            return Ok(());
        }
        stream
            .play()
            .map_err(|error| format!("Could not start the microphone: {error}"))?;
        if control_state(&control) == ACTIVE && signals.send(Signal::CaptureReady).is_err() {
            return Ok(());
        }
        while control_state(&control) == ACTIVE && fault.load(Ordering::Acquire) == CAPTURE_OK {
            thread::sleep(POLL);
        }
        drop(stream);
        match fault.load(Ordering::Acquire) {
            DEVICE_LOST => Err("The microphone was disconnected or stopped working.".into()),
            AUDIO_OVERRUN => Err("Voice input could not keep up. Try again.".into()),
            _ => Ok(()),
        }
    })();
    let _ = signals.send(Signal::CaptureClosed(result));
    closed.store(true, Ordering::Release);
}

fn open(
    producer: Producer<f32>,
    control: &Arc<AtomicU8>,
    fault: &Arc<AtomicU8>,
) -> Result<Option<Stream>, String> {
    if control_state(control) != ACTIVE {
        return Ok(None);
    }
    #[cfg(target_os = "macos")]
    if !authorize(control)? || control_state(control) != ACTIVE {
        return Ok(None);
    }
    let device = cpal::default_host()
        .default_input_device()
        .ok_or("No default microphone was found.")?;
    if control_state(control) != ACTIVE {
        return Ok(None);
    }
    let config = device
        .default_input_config()
        .map_err(|error| format!("Could not configure the microphone: {error}"))?;
    let channels = usize::from(config.channels());
    let rate = config.sample_rate();
    if channels == 0 || rate == 0 {
        return Err("The microphone reported an invalid audio configuration.".into());
    }
    macro_rules! input {
        ($sample:ty) => {
            build::<$sample>(
                &device,
                config.into(),
                channels,
                rate,
                producer,
                control.clone(),
                fault.clone(),
            )
        };
    }
    if control_state(control) != ACTIVE {
        return Ok(None);
    }
    let stream = match config.sample_format() {
        SampleFormat::I8 => input!(i8),
        SampleFormat::I16 => input!(i16),
        SampleFormat::I24 => input!(cpal::I24),
        SampleFormat::I32 => input!(i32),
        SampleFormat::I64 => input!(i64),
        SampleFormat::U8 => input!(u8),
        SampleFormat::U16 => input!(u16),
        SampleFormat::U24 => input!(cpal::U24),
        SampleFormat::U32 => input!(u32),
        SampleFormat::U64 => input!(u64),
        SampleFormat::F32 => input!(f32),
        SampleFormat::F64 => input!(f64),
        format => return Err(format!("Unsupported microphone sample format: {format}.")),
    };
    stream
        .map(Some)
        .map_err(|error| format!("Could not open the microphone: {error}"))
}

fn build<T>(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    channels: usize,
    rate: u32,
    mut producer: Producer<f32>,
    control: Arc<AtomicU8>,
    fault: Arc<AtomicU8>,
) -> Result<Stream, cpal::Error>
where
    T: SizedSample,
    f32: FromSample<T>,
{
    let device_fault = fault.clone();
    let mut converter = RateConverter::new(rate);
    let mut samples = 0;
    let channel_gain = (channels as f32).recip();
    device.build_input_stream(
        config,
        move |data: &[T], _| {
            if control_state(&control) != ACTIVE || fault.load(Ordering::Relaxed) != CAPTURE_OK {
                return;
            }
            for frame in data.chunks_exact(channels) {
                let mono = frame.iter().fold(0.0, |sum, &sample| {
                    let sample = f32::from_sample(sample);
                    sum + if sample.is_finite() {
                        sample.clamp(-1.0, 1.0)
                    } else {
                        0.0
                    }
                }) * channel_gain;
                if !converter.push(mono.clamp(-1.0, 1.0), |sample| {
                    if producer.push(sample).is_err() {
                        fault.store(AUDIO_OVERRUN, Ordering::Release);
                        return false;
                    }
                    samples += 1;
                    if samples == MAX_SAMPLES {
                        request_finish(&control);
                        return false;
                    }
                    true
                }) {
                    break;
                }
            }
        },
        move |error| match error.kind() {
            cpal::ErrorKind::DeviceChanged
            | cpal::ErrorKind::Xrun
            | cpal::ErrorKind::RealtimeDenied => {}
            _ => device_fault.store(DEVICE_LOST, Ordering::Release),
        },
        None,
    )
}

// Integrate each input sample over its overlap with the output interval. This
// box filter averages before decimation, preserves DC, and maintains exact
// rational phase across arbitrary callback boundaries without buffering audio.
struct RateConverter {
    interval: u32,
    remaining: u32,
    gain: f32,
    sum: f32,
}

impl RateConverter {
    fn new(rate: u32) -> Self {
        Self {
            interval: rate,
            remaining: rate,
            gain: (rate as f32).recip(),
            sum: 0.0,
        }
    }

    fn push(&mut self, input: f32, mut emit: impl FnMut(f32) -> bool) -> bool {
        if self.interval == RATE {
            return emit(input);
        }
        let mut width = RATE;
        while width >= self.remaining {
            self.sum += input * self.remaining as f32;
            width -= self.remaining;
            let output = self.sum * self.gain;
            self.sum = 0.0;
            self.remaining = self.interval;
            if !emit(output) {
                return false;
            }
        }
        self.sum += input * width as f32;
        self.remaining -= width;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resampling_preserves_rate_and_dc_at_fractional_ratios() {
        for rate in [8_000, 11_025, 16_000, 44_100, 48_000, 96_000] {
            let mut converter = RateConverter::new(rate);
            let mut count = 0;
            for _ in 0..rate {
                converter.push(0.5, |output| {
                    assert!((output - 0.5).abs() < 1e-6);
                    count += 1;
                    true
                });
            }
            assert_eq!(count, RATE);
        }
    }

    #[test]
    fn decimation_averages_input_instead_of_skipping_samples() {
        let mut converter = RateConverter::new(48_000);
        let mut output = Vec::new();
        for value in [1.0, -1.0, 0.0, 1.0, 0.0, 0.5] {
            converter.push(value, |value| {
                output.push(value);
                true
            });
        }
        assert_eq!(output.len(), 2);
        assert!(output[0].abs() < 1e-6);
        assert!((output[1] - 0.5).abs() < 1e-6);
    }

    #[test]
    fn cancelled_capture_never_needs_an_input_device() {
        let (producer, _consumer) = rtrb::RingBuffer::new(1);
        let control = Arc::new(AtomicU8::new(crate::CANCEL));
        let closed = Arc::new(AtomicBool::new(false));
        let (signals, inbox) = std::sync::mpsc::sync_channel(1);
        run(producer, control, closed.clone(), signals);
        assert!(matches!(
            inbox.recv().unwrap(),
            Signal::CaptureClosed(Ok(()))
        ));
        assert!(closed.load(Ordering::Acquire));
    }
}
