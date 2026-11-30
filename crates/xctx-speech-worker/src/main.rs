use std::{
    env,
    error::Error,
    io::{self, Read, Write},
    process::ExitCode,
};

use serde::Serialize;
use transcribe_cpp::{Backend, Model, ModelOptions, RunOptions, StreamOptions};

const FRAME_SAMPLES: usize = 1280;
const FRAME_BYTES: usize = FRAME_SAMPLES * size_of::<f32>();
const MAX_FRAMES: usize = 60 * 16_000 / FRAME_SAMPLES;

#[derive(Serialize)]
enum Event<'a> {
    Ready,
    Preview(&'a str),
    Final(&'a str),
    NoSpeech,
    Error(&'a str),
}

fn send(output: &mut impl Write, event: Event<'_>) -> io::Result<()> {
    serde_json::to_writer(&mut *output, &event).map_err(io::Error::other)?;
    output.write_all(b"\n")?;
    output.flush()
}

fn read_frame(
    input: &mut impl Read,
    bytes: &mut [u8; FRAME_BYTES],
    frame: &mut [f32; FRAME_SAMPLES],
) -> io::Result<usize> {
    let mut filled = 0;
    while filled < bytes.len() {
        match input.read(&mut bytes[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
    let (chunks, tail) = bytes[..filled].as_chunks::<{ size_of::<f32>() }>();
    if !tail.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Incomplete dictation audio sample",
        ));
    }
    for (sample, &chunk) in frame.iter_mut().zip(chunks) {
        let value = f32::from_le_bytes(chunk);
        if !value.is_finite() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Non-finite dictation audio sample",
            ));
        }
        *sample = value.clamp(-1.0, 1.0);
    }
    Ok(filled / size_of::<f32>())
}

// Moonshine can hallucinate on silence. This is a near-silence gate, not a
// voice activity detector. Center the RMS so a constant device offset isn't speech.
fn has_signal(frame: &[f32]) -> bool {
    const MIN_RMS: f64 = 0.003;
    let (sum, squares) = frame.iter().fold((0.0, 0.0), |(sum, squares), &sample| {
        let sample = f64::from(sample);
        (sum + sample, squares + sample * sample)
    });
    let len = frame.len() as f64;
    let mean = sum / len;
    squares / len - mean * mean >= MIN_RMS * MIN_RMS
}

fn dictate(input: &mut impl Read, output: &mut impl Write) -> Result<(), Box<dyn Error>> {
    let mut args = env::args_os().skip(1);
    let (Some(path), None) = (args.next(), args.next()) else {
        return Err("Expected one Moonshine Streaming Tiny GGUF model path".into());
    };
    transcribe_cpp::disable_logging();
    let model = Model::load_with(
        path,
        &ModelOptions {
            backend: Backend::Cpu,
            ..Default::default()
        },
    )?;
    if model.arch() != "moonshine_streaming" || model.variant() != "moonshine-streaming-tiny" {
        return Err("Expected a Moonshine Streaming Tiny GGUF model".into());
    }
    let mut session = model.session()?;
    let mut stream = session.stream(&RunOptions::default(), &StreamOptions::default())?;
    send(output, Event::Ready)?;

    let mut bytes = [0; FRAME_BYTES];
    let mut frame = &mut [0.0; FRAME_SAMPLES];
    let mut preroll = &mut [0.0; FRAME_SAMPLES];
    let mut have_preroll = false;
    let mut heard_signal = false;
    let mut last_preview = String::new();
    for index in 1..=MAX_FRAMES {
        let len = read_frame(input, &mut bytes, frame)?;
        if len == 0 {
            break;
        }
        let pcm = &frame[..len];
        if heard_signal || has_signal(pcm) {
            if !heard_signal && have_preroll {
                stream.feed(preroll)?;
            }
            heard_signal = true;
            let update = stream.feed(pcm)?;
            if len == FRAME_SAMPLES && update.result_changed {
                let text = stream.text().full;
                let preview = text.trim();
                if preview != last_preview.trim() {
                    send(output, Event::Preview(preview))?;
                    last_preview = text;
                }
            }
        } else if len == FRAME_SAMPLES {
            // Keep the last quiet frame so we don't cut off a soft word onset.
            std::mem::swap(&mut frame, &mut preroll);
            have_preroll = true;
        }
        if len < FRAME_SAMPLES {
            // A short frame is only delivered after read_frame has seen EOF.
            break;
        }
        if index == MAX_FRAMES {
            match input.read_exact(&mut [0]) {
                Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => break,
                Err(error) => return Err(error.into()),
                Ok(()) => return Err("Dictation audio exceeds the one-minute limit".into()),
            }
        }
    }

    if !heard_signal {
        return Ok(send(output, Event::NoSpeech)?);
    }
    stream.finalize()?;
    let text = stream.text().full;
    let text = text.trim();
    if text.is_empty() {
        send(output, Event::NoSpeech)?;
    } else {
        send(output, Event::Final(text))?;
    }
    Ok(())
}

fn main() -> ExitCode {
    let mut output = io::stdout().lock();
    if env::args_os().len() == 2 && env::args_os().nth(1).is_some_and(|arg| arg == "--licenses") {
        return match output.write_all(include_bytes!("../LICENSES.txt")) {
            Ok(()) => ExitCode::SUCCESS,
            Err(_) => ExitCode::FAILURE,
        };
    }
    match dictate(&mut io::stdin().lock(), &mut output) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            let _ = send(&mut output, Event::Error(&error.to_string()));
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fragmented_pcm_can_end_on_a_short_frame() {
        let first = (-0.25_f32).to_le_bytes();
        let second = 0.5_f32.to_le_bytes();
        let mut input = (&first[..1]).chain(&first[1..]).chain(&second[..]);
        let mut frame = [0.0; FRAME_SAMPLES];
        let mut bytes = [0; FRAME_BYTES];
        assert_eq!(read_frame(&mut input, &mut bytes, &mut frame).unwrap(), 2);
        assert_eq!(frame[..2], [-0.25, 0.5]);
        assert_eq!(read_frame(&mut input, &mut bytes, &mut frame).unwrap(), 0);
    }

    #[test]
    fn rejects_incomplete_and_non_finite_samples() {
        let mut frame = [0.0; FRAME_SAMPLES];
        let mut bytes = [0; FRAME_BYTES];
        for mut invalid in [&[0_u8][..], &f32::NAN.to_le_bytes()[..]] {
            let error = read_frame(&mut invalid, &mut bytes, &mut frame).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        }
    }

    #[test]
    fn silence_and_constant_offset_do_not_open_gate() {
        assert!(!has_signal(&[0.0; FRAME_SAMPLES]));
        assert!(!has_signal(&[0.25; FRAME_SAMPLES]));
        assert!(!has_signal(&[0.001, -0.001]));
        assert!(has_signal(&[0.01, -0.01]));
    }
}
