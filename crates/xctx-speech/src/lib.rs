mod capture;
mod install;

pub use install::Addon;

use futures::channel::mpsc::{self, UnboundedReceiver, UnboundedSender};
use rtrb::{Consumer, RingBuffer};
use serde::Deserialize;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering};
use std::sync::mpsc::{RecvTimeoutError, SyncSender, sync_channel};
use std::thread;
use std::time::{Duration, Instant};

const FRAME: usize = 1_280;
/// Samples per level update: 10 ms at the 16 kHz capture rate.
const LEVEL_SAMPLES: usize = 160;
const POLL: Duration = Duration::from_millis(10);
const START_TIMEOUT: Duration = Duration::from_secs(60);
const FINISH_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_EVENT_BYTES: u64 = 64 * 1024;
const ACTIVE: u8 = 0;
const FINISH: u8 = 1;
const CANCEL: u8 = 2;

/// Progress from the local capture and inference session.
#[derive(Debug, Deserialize)]
pub enum Event {
    /// Model is loaded and microphone capture has started.
    Ready,
    /// Replaceable rendered transcript, not a committed edit.
    Preview(String),
    /// Capture ended and the worker is flushing remaining audio.
    #[serde(skip)]
    Finishing,
    /// Complete transcript after recording stopped.
    Final(String),
    /// The worker found no speech.
    NoSpeech,
    /// Capture or inference ended without producing a draft.
    Error(String),
}

/// Dropping the handle requests cancellation without waiting for the worker.
#[must_use]
pub struct Recording {
    control: Arc<AtomicU8>,
    level: Arc<AtomicU32>,
}

impl Recording {
    /// Stop capture and request the final transcript.
    pub fn finish(&self) {
        request_finish(&self.control);
    }

    /// The most recent microphone RMS level, from `0.0` (silence) to `1.0` (full scale), for meters and
    /// waveforms. It starts at zero and stops updating when capture closes.
    pub fn level(&self) -> f32 {
        f32::from_bits(self.level.load(Ordering::Relaxed))
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        self.control.store(CANCEL, Ordering::Release);
    }
}

fn request_finish(control: &AtomicU8) {
    let _ = control.compare_exchange(ACTIVE, FINISH, Ordering::AcqRel, Ordering::Acquire);
}

fn control_state(control: &AtomicU8) -> u8 {
    control.load(Ordering::Acquire)
}

impl Addon {
    /// Start preparing a local recording without blocking the caller on I/O.
    pub fn record(&self) -> Result<(Recording, UnboundedReceiver<Event>), String> {
        let addon = self.clone();
        let control = Arc::new(AtomicU8::new(ACTIVE));
        let level = Arc::new(AtomicU32::new(0.0_f32.to_bits()));
        let handle = Recording {
            control: control.clone(),
            level: level.clone(),
        };
        let (events, receiver) = mpsc::unbounded();
        spawn("dictation supervisor", move || {
            if let Err(error) = supervise(&addon, &control, &level, &events)
                && control_state(&control) != CANCEL
            {
                let _ = events.unbounded_send(Event::Error(error));
            }
        })?;
        Ok((handle, receiver))
    }
}

enum Signal {
    Worker(Result<Event, String>),
    CaptureReady,
    CaptureClosed(Result<(), String>),
    WriteFailed(io::Error),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Loading,
    Opening,
    Listening,
    Closing,
    Finishing,
}

// The supervisor never performs blocking pipe operations or owns a CPAL
// stream. It can kill/reap the worker while an OS audio call or write blocks.
struct Worker {
    child: Child,
    control: Arc<AtomicU8>,
    stop_capture: Arc<AtomicBool>,
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.stop_capture.store(true, Ordering::Release);
        request_finish(&self.control);
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn supervise(
    addon: &Addon,
    control: &Arc<AtomicU8>,
    level: &Arc<AtomicU32>,
    events: &UnboundedSender<Event>,
) -> Result<(), String> {
    if control_state(control) == CANCEL {
        return Ok(());
    }
    let (binary, model) = addon.verified_paths()?;
    if control_state(control) == CANCEL {
        return Ok(());
    }
    let mut command = Command::new(&binary);
    command
        .arg(&model)
        .current_dir(
            binary
                .parent()
                .ok_or("Missing dictation worker directory")?,
        )
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        command.creation_flags(CREATE_NO_WINDOW);
        if let Some(root) = std::env::var_os("SystemRoot") {
            command.env("SystemRoot", root);
        }
    }
    let mut worker = Worker {
        child: command
            .spawn()
            .map_err(|error| format!("Could not launch voice input: {error}"))?,
        control: control.clone(),
        stop_capture: Arc::new(AtomicBool::new(false)),
    };
    let mut stdin = worker.child.stdin.take();
    let stdout = worker
        .child
        .stdout
        .take()
        .ok_or("Missing dictation worker output")?;
    let (signals, inbox) = sync_channel(8);
    let reader_signals = signals.clone();
    spawn("dictation reader", move || {
        read_events(BufReader::new(stdout), &reader_signals)
    })?;

    let mut phase = Phase::Loading;
    let mut deadline = Instant::now() + START_TIMEOUT;
    let mut preview_at = Instant::now();
    let mut preview = None;
    loop {
        let now = Instant::now();
        if phase == Phase::Listening && now >= deadline {
            request_finish(control);
        }
        let state = control_state(control);
        if state == CANCEL || events.is_closed() {
            return Ok(());
        }
        if matches!(phase, Phase::Opening | Phase::Listening) && state == FINISH {
            phase = Phase::Closing;
            deadline = now + FINISH_TIMEOUT;
        }
        if now >= deadline {
            return Err(match phase {
                Phase::Loading => "The speech engine could not load in time.",
                Phase::Opening => "The microphone did not start in time.",
                Phase::Closing => "The microphone did not close in time.",
                Phase::Finishing => "Voice input did not finish in time.",
                Phase::Listening => unreachable!("recording deadline requests finish"),
            }
            .into());
        }
        if phase == Phase::Listening
            && now >= preview_at
            && let Some(text) = preview.take()
        {
            if events.unbounded_send(Event::Preview(text)).is_err() {
                return Ok(());
            }
            preview_at = now + Duration::from_millis(100);
        }
        let signal = inbox.recv_timeout(POLL);
        if control_state(control) == CANCEL {
            return Ok(());
        }
        let event = match signal {
            Ok(Signal::Worker(Ok(Event::Ready))) if phase == Phase::Loading => {
                let input = stdin.take().expect("piped stdin");
                if control_state(control) == FINISH {
                    phase = Phase::Finishing;
                    deadline = Instant::now() + FINISH_TIMEOUT;
                    let _ = events.unbounded_send(Event::Finishing);
                    drop(input);
                } else {
                    start_capture(input, control, worker.stop_capture.clone(), &signals, level)?;
                    phase = Phase::Opening;
                    deadline = Instant::now() + START_TIMEOUT;
                }
                continue;
            }
            Ok(Signal::CaptureReady) if phase == Phase::Opening => {
                if control_state(control) != ACTIVE {
                    continue;
                }
                phase = Phase::Listening;
                deadline = Instant::now() + Duration::from_secs(capture::MAX_SECONDS);
                Event::Ready
            }
            Ok(Signal::CaptureReady) if phase == Phase::Closing => continue,
            Ok(Signal::CaptureClosed(result))
                if matches!(phase, Phase::Opening | Phase::Listening | Phase::Closing) =>
            {
                result?;
                phase = Phase::Finishing;
                deadline = Instant::now() + FINISH_TIMEOUT;
                Event::Finishing
            }
            Ok(Signal::Worker(Ok(Event::Preview(text))))
                if matches!(phase, Phase::Opening | Phase::Listening) =>
            {
                preview = Some(text);
                continue;
            }
            Ok(Signal::Worker(Ok(Event::Preview(_))))
                if matches!(phase, Phase::Closing | Phase::Finishing) =>
            {
                continue;
            }
            Ok(Signal::Worker(Ok(event @ (Event::Final(_) | Event::NoSpeech))))
                if phase == Phase::Finishing =>
            {
                let _ = events.unbounded_send(event);
                return Ok(());
            }
            Ok(Signal::Worker(Ok(Event::Error(error)) | Err(error))) => return Err(error),
            Ok(Signal::WriteFailed(error)) => {
                return Err(format!(
                    "Could not send microphone audio to the speech engine: {error}"
                ));
            }
            Ok(_) => return Err("The speech engine violated the recording protocol.".into()),
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => {
                return Err("Voice input stopped. Try again.".into());
            }
        };
        if events.unbounded_send(event).is_err() {
            return Ok(());
        }
    }
}

fn spawn(name: &str, task: impl FnOnce() + Send + 'static) -> Result<(), String> {
    thread::Builder::new()
        .name(name.into())
        .spawn(task)
        .map(|_| ())
        .map_err(|error| format!("Could not start {name}: {error}"))
}

fn start_capture(
    input: ChildStdin,
    control: &Arc<AtomicU8>,
    stop: Arc<AtomicBool>,
    signals: &SyncSender<Signal>,
    level: &Arc<AtomicU32>,
) -> Result<(), String> {
    let (producer, consumer) = RingBuffer::new(2 * capture::RATE as usize);
    let closed = Arc::new(AtomicBool::new(false));
    let writer_closed = closed.clone();
    let writer_signals = signals.clone();
    let writer_stop = stop.clone();
    let writer_level = level.clone();
    spawn("dictation writer", move || {
        if let Err(error) =
            write_audio(input, consumer, &writer_closed, &writer_stop, &writer_level)
        {
            let _ = writer_signals.send(Signal::WriteFailed(error));
        }
    })?;
    let control = control.clone();
    let signals = signals.clone();
    spawn("dictation microphone", move || {
        capture::run(producer, control, closed, signals)
    })
}

fn write_audio(
    mut input: impl Write,
    mut samples: Consumer<f32>,
    closed: &AtomicBool,
    stop: &AtomicBool,
    level: &AtomicU32,
) -> io::Result<()> {
    let mut frame = [0; FRAME * 4];
    let mut bytes = 0;
    let mut energy = 0.0;
    let mut measured = 0;
    while !stop.load(Ordering::Acquire) {
        match samples.pop() {
            Ok(sample) => {
                energy += sample * sample;
                measured += 1;
                if measured == LEVEL_SAMPLES {
                    let rms = (energy / LEVEL_SAMPLES as f32).sqrt();
                    level.store(rms.to_bits(), Ordering::Relaxed);
                    energy = 0.0;
                    measured = 0;
                }
                frame[bytes..bytes + 4].copy_from_slice(&sample.to_le_bytes());
                bytes += 4;
                if bytes == frame.len() {
                    input.write_all(&frame)?;
                    bytes = 0;
                }
            }
            Err(_) if closed.load(Ordering::Acquire) && samples.is_empty() => {
                if bytes != 0 {
                    input.write_all(&frame[..bytes])?;
                }
                return Ok(());
            }
            Err(_) => thread::sleep(POLL),
        }
    }
    Ok(())
}

fn read_events(mut output: impl BufRead, signals: &SyncSender<Signal>) {
    let mut line = Vec::new();
    loop {
        let event = read_event(&mut output, &mut line);
        let terminal = !matches!(event, Ok(Event::Ready | Event::Preview(_)));
        if signals.send(Signal::Worker(event)).is_err() || terminal {
            return;
        }
    }
}

fn read_event(output: &mut impl BufRead, line: &mut Vec<u8>) -> Result<Event, String> {
    line.clear();
    let bytes = output
        .take(MAX_EVENT_BYTES)
        .read_until(b'\n', line)
        .map_err(|error| format!("Could not read from the speech engine: {error}"))?;
    if bytes == 0 {
        return Err("The speech engine exited unexpectedly.".into());
    }
    if line.last() != Some(&b'\n') {
        return Err("The speech engine produced an incomplete or oversized event.".into());
    }
    serde_json::from_slice(line).map_err(|_| "The speech engine produced an invalid event.".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worker_events_are_bounded_and_newline_delimited() {
        let mut line = Vec::new();
        let mut valid = &b"\"Ready\"\n{\"Final\":\"hello\"}\n"[..];
        assert!(matches!(
            read_event(&mut valid, &mut line),
            Ok(Event::Ready)
        ));
        assert!(
            matches!(read_event(&mut valid, &mut line), Ok(Event::Final(text)) if text == "hello")
        );
        for invalid in [b"\"Ready\"".as_slice(), b"\"Finishing\"\n", b""] {
            assert!(read_event(&mut &*invalid, &mut line).is_err());
        }
        let long_line = vec![b'x'; MAX_EVENT_BYTES as usize + 1];
        assert!(read_event(&mut long_line.as_slice(), &mut line).is_err());
        assert_eq!(line.len(), MAX_EVENT_BYTES as usize);
    }

    #[test]
    fn writer_preserves_pcm_and_eof_tail() {
        let (mut producer, consumer) = RingBuffer::new(FRAME + 1);
        for _ in 0..FRAME {
            producer.push(-0.5).unwrap();
        }
        producer.push(0.75).unwrap();
        let mut output = Vec::new();
        let level = AtomicU32::new(0.0_f32.to_bits());
        write_audio(
            &mut output,
            consumer,
            &AtomicBool::new(true),
            &AtomicBool::new(false),
            &level,
        )
        .unwrap();
        let mut expected = (-0.5_f32).to_le_bytes().repeat(FRAME);
        expected.extend_from_slice(&0.75_f32.to_le_bytes());
        assert_eq!(output, expected);
        assert!(f32::from_bits(level.load(Ordering::Relaxed)) > 0.0);
    }
}
