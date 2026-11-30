# Voice input

Optional English dictation for Home and the native omp prompt composer. It runs locally using
`transcribe-cpp` 0.5.2 and Moonshine Streaming Tiny Q8 on the CPU.

## Use

Install through **⌘K → Set up voice input**. Click the mic or press **⌘⇧M** in the composer,
speak, then click **Stop**. Review the inserted draft before sending. **Remove voice input**
in the palette deletes the helper and model.

- One recording per app, using the default microphone, capped at 30 seconds.
- Live text is a dimmed preview. Stop inserts the final transcript at the caret or replaces the selection,
  preserving surrounding text and attachments. Send is disabled until dictation finishes.
- Escape, editing, moving the selection, losing focus, deactivating the app, or quitting cancels the recording.
  Cancel and errors discard the preview without changing the draft; late results are ignored.
- The idle mic says “Speak to type” on hover. While recording, the mic's place in the composer's
  control row becomes a pill with a live microphone waveform, the phase, Stop to keep the text and
  Cancel to discard it. Preparation and finalization show a spinner; the live preview stays in the draft.
- Both controls preserve composer focus, so clicking Stop does not cancel the recording.
- Dictation is available for normal omp prompts, not shell/Python modes or raw terminals.
- Audio and transcription stay on the device. Sending the draft uses the normal agent path.

## Implementation

| Component | Responsibility |
| --- | --- |
| `xctx-ui/src/dictation.rs` | Install state, recording ownership, mic control, cancellation and event handling. |
| `xctx-ui/src/prompt.rs` | Preview rendering, selection-aware insertion and keyboard handling. |
| `xctx-speech` | Verified downloads, microphone permission/capture, 16 kHz mono conversion and worker supervision. |
| `xctx-speech-worker` | Model loading and streaming inference, receiving PCM on stdin and returning JSON lines on stdout. |

Capture, asset verification and inference run off the UI thread. Audio buffers, recording length and worker
startup/finalization times are bounded. Dropping a recording cancels it and terminates the worker. Audio and
transcripts are not written to disk or logs. Debug builds optimize SHA-256 to avoid seconds of startup delay.

## Distribution and development

Published macOS arm64 releases pin the signed helper's URL and SHA-256 at build time. Installation downloads
that helper and the pinned ~50 MB model into the app data directory, verifies their sizes and hashes, and
stages each asset before renaming it into place. Assets are verified again before recording. The base DMG
contains neither the helper nor the model; no network is needed after setup.

Run `mise run dev-dictation` for a debug app bundle with microphone permissions and a local helper. It defaults
to `target/dictation-dev-data`; installation still downloads the model. Plain `mise run dev` does not offer
installation. See [release packaging](release.md) for signing and notarization.

Run `mise run ci` for automated checks. Manual checks: Stop keeps the transcript; Escape discards it; selection
replacement preserves surrounding Unicode text; switching panes cancels; silence and denied/disconnected
microphones leave the draft intact. Verify startup latency and that finishing never submits the draft.
