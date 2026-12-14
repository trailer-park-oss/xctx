//! Completion lists a shell sends to the terminal, so the app can show them in its own popup.
//!
//! The shell writes a private escape sequence, `ESC ] 7770 ; <payload> BEL` (or ending in `ESC \`), when Tab has
//! several matches. [`PrivateOscFilter`] takes these out of the output before the emulator sees them, and
//! [`Completion::parse`] reads the payload. Nothing else in the output is touched.

/// Separates the word from the items, and the items from each other, in a payload.
const ITEM_SEPARATOR: u8 = 0x1e;
/// Separates the fields of one item.
const FIELD_SEPARATOR: u8 = 0x1f;

/// What the shell offers for the word under the cursor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Completion {
    /// The word being completed, as typed. Accepting an item replaces exactly these characters.
    pub word: String,
    /// The matches, in the order to show them.
    pub items: Vec<CompletionItem>,
}

/// One match.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletionItem {
    /// Whether it is a folder.
    pub folder: bool,
    /// What the popup shows.
    pub label: String,
    /// What replaces the word, already quoted for the shell.
    pub insert: String,
}

impl Completion {
    /// Reads a payload: the word, then each item as `f` or `d`, the label and the text to insert, with the
    /// separators above. `None` when it is malformed or has no items.
    pub fn parse(payload: &[u8]) -> Option<Self> {
        let mut parts = payload.split(|&byte| byte == ITEM_SEPARATOR);
        let word = String::from_utf8_lossy(parts.next()?).into_owned();
        let items: Vec<CompletionItem> = parts
            .filter_map(|item| {
                let mut fields = item.split(|&byte| byte == FIELD_SEPARATOR);
                let kind = fields.next()?;
                let label = String::from_utf8_lossy(fields.next()?).into_owned();
                let insert = String::from_utf8_lossy(fields.next()?).into_owned();
                (!label.is_empty() && !insert.is_empty()).then_some(CompletionItem {
                    folder: kind == b"d",
                    label,
                    insert,
                })
            })
            .collect();
        (!items.is_empty()).then_some(Self { word, items })
    }
}

/// The start of the private completion sequence.
const PREFIX: &[u8] = b"\x1b]7770;";
/// The most payload kept; a longer sequence is dropped whole.
const MAX_PAYLOAD: usize = 256 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    /// Ordinary output.
    Text,
    /// Part of [`PREFIX`] has been seen; the bytes are held back until it is clear whether it is the prefix.
    Prefix(usize),
    /// Inside the payload.
    Payload,
    /// An `ESC` inside the payload, which ends it if a `\` follows.
    PayloadEscape,
}

/// Removes the private completion sequence from terminal output and returns its payloads. It keeps its state
/// between calls, because a sequence can arrive split across reads.
#[derive(Debug)]
pub struct PrivateOscFilter {
    prefix: &'static [u8],
    state: State,
    payload: Vec<u8>,
    too_long: bool,
}

impl Default for PrivateOscFilter {
    fn default() -> Self {
        Self::new()
    }
}

impl PrivateOscFilter {
    /// A filter for the completion sequence (`OSC 7770`).
    pub fn new() -> Self {
        Self::for_prefix(PREFIX)
    }

    /// A filter for a custom private OSC prefix, for example `b"\x1b]7772;"`.
    pub fn for_prefix(prefix: &'static [u8]) -> Self {
        Self {
            prefix,
            state: State::Text,
            payload: Vec::new(),
            too_long: false,
        }
    }

    /// Appends `bytes` to `out` without any private sequence, and returns the payloads of the sequences that
    /// finished. A sequence that only looks like the start of one, such as an ordinary title change, is passed
    /// through unchanged.
    pub fn feed(&mut self, bytes: &[u8], out: &mut Vec<u8>) -> Vec<Vec<u8>> {
        let mut finished = Vec::new();
        for &byte in bytes {
            match self.state {
                State::Text => self.text(byte, out),
                State::Prefix(matched) => {
                    if byte == self.prefix[matched] {
                        self.state = if matched + 1 == self.prefix.len() {
                            self.payload.clear();
                            self.too_long = false;
                            State::Payload
                        } else {
                            State::Prefix(matched + 1)
                        };
                    } else {
                        // Not ours after all: give back what was held, then treat this byte normally.
                        out.extend_from_slice(&self.prefix[..matched]);
                        self.state = State::Text;
                        self.text(byte, out);
                    }
                }
                State::Payload => match byte {
                    0x07 => self.finish(&mut finished),
                    0x1b => self.state = State::PayloadEscape,
                    _ => self.push(byte),
                },
                State::PayloadEscape => {
                    if byte == b'\\' {
                        self.finish(&mut finished);
                    } else {
                        self.push(0x1b);
                        self.push(byte);
                        self.state = State::Payload;
                    }
                }
            }
        }
        finished
    }

    fn text(&mut self, byte: u8, out: &mut Vec<u8>) {
        if byte == self.prefix[0] {
            self.state = State::Prefix(1);
        } else {
            out.push(byte);
        }
    }

    fn push(&mut self, byte: u8) {
        if self.payload.len() < MAX_PAYLOAD {
            self.payload.push(byte);
        } else {
            self.too_long = true;
        }
    }

    fn finish(&mut self, finished: &mut Vec<Vec<u8>>) {
        self.state = State::Text;
        if !self.too_long {
            finished.push(std::mem::take(&mut self.payload));
        }
        self.payload.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(chunks: &[&[u8]]) -> (Vec<u8>, Vec<Vec<u8>>) {
        let mut filter = PrivateOscFilter::new();
        let mut out = Vec::new();
        let mut payloads = Vec::new();
        for chunk in chunks {
            payloads.extend(filter.feed(chunk, &mut out));
        }
        (out, payloads)
    }

    #[test]
    fn plain_output_is_untouched() {
        let (out, payloads) = run(&[b"hello \x1b[31mred\x1b[0m\r\n"]);
        assert_eq!(out, b"hello \x1b[31mred\x1b[0m\r\n");
        assert!(payloads.is_empty());
    }

    #[test]
    fn a_sequence_ending_in_bel_or_st_is_removed_and_its_payload_returned() {
        let (out, payloads) = run(&[b"a\x1b]7770;one\x07b\x1b]7770;two\x1b\\c"]);
        assert_eq!(out, b"abc");
        assert_eq!(payloads, vec![b"one".to_vec(), b"two".to_vec()]);
    }

    #[test]
    fn a_sequence_split_across_reads_is_still_found() {
        let (out, payloads) = run(&[b"x\x1b", b"]77", b"70;pay", b"load\x1b", b"\\y"]);
        assert_eq!(out, b"xy");
        assert_eq!(payloads, vec![b"payload".to_vec()]);
    }

    #[test]
    fn other_escape_sequences_pass_through_even_when_they_start_alike() {
        // A title change and an OSC with a similar number, and a lone ESC followed by text.
        let input: &[u8] = b"\x1b]0;title\x07\x1b]7771;x\x07\x1b]777;y\x07\x1bq";
        let (out, payloads) = run(&[input]);
        assert_eq!(out, input);
        assert!(payloads.is_empty());
        // The same, with every byte arriving on its own.
        let singles: Vec<&[u8]> = input.chunks(1).collect();
        let (out, payloads) = run(&singles);
        assert_eq!(out, input);
        assert!(payloads.is_empty());
    }

    #[test]
    fn an_oversized_payload_is_dropped_and_the_filter_recovers() {
        let mut big = b"\x1b]7770;".to_vec();
        big.extend(std::iter::repeat_n(b'a', MAX_PAYLOAD + 10));
        big.push(0x07);
        big.extend_from_slice(b"after");
        let (out, payloads) = run(&[&big]);
        assert_eq!(out, b"after");
        assert!(payloads.is_empty());
    }

    #[test]
    fn a_payload_parses_into_a_word_and_items() {
        let payload = b"Doc\x1ed\x1fDocuments/\x1fDocuments/\x1ef\x1fnotes.txt\x1fnotes\\ v2.txt";
        let completion = Completion::parse(payload).unwrap();
        assert_eq!(completion.word, "Doc");
        assert_eq!(
            completion.items,
            vec![
                CompletionItem {
                    folder: true,
                    label: "Documents/".into(),
                    insert: "Documents/".into()
                },
                CompletionItem {
                    folder: false,
                    label: "notes.txt".into(),
                    insert: "notes\\ v2.txt".into()
                },
            ]
        );
    }

    #[test]
    fn a_payload_without_usable_items_is_not_a_completion() {
        assert_eq!(Completion::parse(b""), None);
        assert_eq!(Completion::parse(b"word"), None);
        assert_eq!(Completion::parse(b"word\x1ed\x1f\x1f"), None);
        assert_eq!(Completion::parse(b"word\x1ebroken"), None);
        // An empty word is fine: `cd ` then Tab.
        assert!(Completion::parse(b"\x1ed\x1fa/\x1fa/").is_some());
    }
}
