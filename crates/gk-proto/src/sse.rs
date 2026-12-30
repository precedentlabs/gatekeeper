//! Splits a server-sent event stream into events, however it is cut into chunks.

use std::{borrow::Cow, mem, ops::Range};

use bytes::Bytes;

/// Larger events are passed on but not examined.
const MAX_EVENT: usize = 1 << 20;

/// Finds the events of one stream. Keeps at most [`MAX_EVENT`] bytes: those of the unfinished event.
///
/// Lines end with LF or CRLF; a lone CR and a leading byte order mark, which the format also allows,
/// are not recognised.
#[derive(Default)]
pub struct Framer {
    /// The unfinished event, unless it is too large.
    held: Vec<u8>,
    too_large: bool,
    line: Line,
}

/// What the unfinished line holds so far.
#[derive(Clone, Copy, Default)]
enum Line {
    #[default]
    Nothing,
    /// A carriage return, which is part of the line end if the line feed follows.
    Return,
    Text,
}

/// What becomes of an event.
pub enum Edit {
    Keep,
    Hide,
    /// Its data becomes this.
    Replace(Vec<u8>),
}

impl Framer {
    /// Calls `event` with the data of each event that `chunk` completes.
    pub fn read(&mut self, chunk: &[u8], mut event: impl FnMut(&[u8])) {
        self.split(chunk, |_, _, data| {
            if let Some(data) = data {
                event(data);
            }
        });
    }

    /// Like [`Self::read`], but forwards the stream with each event as `edit` decides.
    /// An event is forwarded when it is complete, or in pieces once it is too large.
    pub fn filter(
        &mut self,
        chunk: &Bytes,
        mut edit: impl FnMut(&[u8]) -> Edit,
        mut forward: impl FnMut(Bytes),
    ) {
        let mut run = 0..0; // the part of the chunk to forward next
        self.split(chunk, |held, part, data| {
            let edit = data.map_or(Edit::Keep, &mut edit);
            let is_kept = matches!(edit, Edit::Keep);
            if !is_kept && !run.is_empty() {
                forward(chunk.slice(run.clone()));
            }
            if !is_kept {
                run = part.end..part.end;
            }
            match edit {
                Edit::Keep => {}
                Edit::Hide => return,
                Edit::Replace(data) => {
                    return forward(with_data(&[held, &chunk[part]].concat(), &data));
                }
            }
            if !held.is_empty() {
                // Only the first event can have begun in an earlier chunk, so `run` is empty here.
                forward(Bytes::copy_from_slice(held));
            }
            run.end = part.end;
        });
        if !run.is_empty() {
            forward(chunk.slice(run));
        }
    }

    /// The end of the stream. Some servers leave out the blank line after the last event, so `edit`
    /// sees what is left. For a stream that went through [`Self::filter`], returns the rest to
    /// forward.
    pub fn finish(&mut self, edit: impl FnOnce(&[u8]) -> Edit) -> Option<Bytes> {
        let rest = mem::take(self).held;
        match data(&rest).map_or(Edit::Keep, |data| edit(&data)) {
            Edit::Keep => (!rest.is_empty()).then(|| rest.into()),
            Edit::Hide => None,
            Edit::Replace(data) => Some(with_data(&rest, &data)),
        }
    }

    /// Calls `piece` for every piece of the stream that need not be held any longer: the part held
    /// from earlier chunks, the range of `chunk` that follows it, and the data if both together are
    /// one event of permitted size.
    fn split(&mut self, chunk: &[u8], mut piece: impl FnMut(&[u8], Range<usize>, Option<&[u8]>)) {
        let mut event = 0;
        let mut line = 0;
        while let Some(length) = memchr::memchr(b'\n', &chunk[line..]) {
            let text = &chunk[line..line + length];
            line += length + 1;
            let blank = matches!(
                (mem::take(&mut self.line), text),
                (Line::Nothing, b"" | b"\r") | (Line::Return, b"")
            );
            if !blank {
                continue;
            }
            let part = event..line;
            event = line;
            let held = self.held.len();
            if mem::take(&mut self.too_large) || held + part.len() > MAX_EVENT {
                piece(&self.held, part, None);
            } else if held == 0 {
                let data = data(&chunk[part.clone()]);
                piece(&[], part, data.as_deref());
            } else {
                self.held.extend_from_slice(&chunk[part.clone()]);
                let data = data(&self.held);
                piece(&self.held[..held], part, data.as_deref());
            }
            self.held.clear();
        }

        self.line = match (self.line, &chunk[line..]) {
            (line, b"") => line,
            (Line::Nothing, b"\r") => Line::Return,
            _ => Line::Text,
        };
        let rest = event..chunk.len();
        if self.too_large || self.held.len() + rest.len() > MAX_EVENT {
            self.too_large = true;
            piece(&mem::take(&mut self.held), rest, None);
        } else {
            self.held.extend_from_slice(&chunk[rest]);
        }
    }
}

/// The event with other data. An unfinished last line is left out.
fn with_data(event: &[u8], data: &[u8]) -> Bytes {
    let mut new = Vec::with_capacity(event.len() + data.len());
    for line in event.split_inclusive(|&byte| byte == b'\n') {
        let is_kept = !line.starts_with(b"data:") && !line.trim_ascii().is_empty();
        if is_kept && line.ends_with(b"\n") {
            new.extend_from_slice(line);
        }
    }
    for line in data.split(|&byte| byte == b'\n') {
        new.extend_from_slice(b"data: ");
        new.extend_from_slice(line);
        new.push(b'\n');
    }
    new.push(b'\n');
    new.into()
}

/// The `data` lines of an event, joined with line feeds; `None` if it has none, like a comment.
fn data(event: &[u8]) -> Option<Cow<'_, [u8]>> {
    let mut rest = event;
    let mut data: Option<Cow<'_, [u8]>> = None;
    loop {
        let (line, more) = memchr::memchr(b'\n', rest).map_or((rest, None), |end| {
            (rest.get(..end).unwrap_or(rest), rest.get(end + 1..))
        });
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if let Some(value) = line.strip_prefix(b"data:") {
            let value = value.strip_prefix(b" ").unwrap_or(value);
            match &mut data {
                None => data = Some(Cow::Borrowed(value)),
                Some(existing) => {
                    let existing = existing.to_mut();
                    existing.push(b'\n');
                    existing.extend_from_slice(value);
                }
            }
        }
        let Some(next) = more else {
            return data;
        };
        rest = next;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STREAM: &str = concat!(
        "event: a\ndata: {\"a\":1}\n\n",
        ": ping\n\n",
        "data:one\r\ndata: two\r\n\r\n",
        "data: hide\n\n",
        "\n",
        "data: \rx\n\n",
        "data: hide\r\n\r\n",
        "event: e\r\ndata: change\r\n\r\n",
        "data: [DONE]\n\n",
        "data: unfinished",
    );
    const EVENTS: [&str; 8] = [
        "{\"a\":1}",
        "one\ntwo",
        "hide",
        "\rx",
        "hide",
        "change",
        "[DONE]",
        "unfinished",
    ];

    fn text(bytes: &[u8]) -> String {
        String::from_utf8(bytes.to_vec()).expect("UTF-8")
    }

    fn events(chunks: &[&[u8]]) -> Vec<String> {
        let mut framer = Framer::default();
        let mut events = Vec::new();
        for chunk in chunks {
            framer.read(chunk, |data| events.push(text(data)));
        }
        framer.finish(|data| {
            events.push(text(data));
            Edit::Keep
        });
        events
    }

    /// Without the events `hide`, and with other data in the events `change`.
    fn filtered(chunks: &[&[u8]]) -> String {
        let edit = |data: &[u8]| match data {
            b"hide" => Edit::Hide,
            b"change" => Edit::Replace(b"new\nlines".to_vec()),
            _ => Edit::Keep,
        };
        let mut framer = Framer::default();
        let mut forwarded = Vec::new();
        for chunk in chunks {
            framer.filter(&Bytes::copy_from_slice(chunk), edit, |bytes| {
                assert!(!bytes.is_empty());
                forwarded.extend_from_slice(&bytes);
            });
        }
        forwarded.extend(framer.finish(edit).unwrap_or_default());
        text(&forwarded)
    }

    #[test]
    fn events_are_found_however_the_stream_is_cut() {
        let kept = STREAM
            .replace("data: hide\n\n", "")
            .replace("data: hide\r\n\r\n", "")
            .replace("data: change\r\n\r\n", "data: new\ndata: lines\n\n");
        let stream = STREAM.as_bytes();
        for first in 0..=stream.len() {
            for second in first..=stream.len() {
                let chunks = [&stream[..first], &stream[first..second], &stream[second..]];
                assert_eq!(events(&chunks), EVENTS, "cut at {first} and {second}");
                assert_eq!(filtered(&chunks), kept, "cut at {first} and {second}");
            }
        }
        let bytes: Vec<_> = stream.chunks(1).collect();
        assert_eq!(events(&bytes), EVENTS, "single bytes");
        assert_eq!(filtered(&bytes), kept, "single bytes");
    }

    #[test]
    fn an_unfinished_last_event_can_be_hidden_or_changed() {
        for chunks in [
            &[&b"data: a\n\nda"[..], b"ta: hide"][..],
            &[b"data: a\n\ndata: hide\n"],
        ] {
            assert_eq!(filtered(chunks), "data: a\n\n");
        }
        let changed = filtered(&[b"event: e\ndata: change\nid"]);
        assert_eq!(changed, "event: e\ndata: new\ndata: lines\n\n");
    }

    #[test]
    fn complete_events_are_forwarded_at_once_and_without_a_copy() {
        let mut framer = Framer::default();
        let mut push = |chunk: &Bytes| {
            let mut forwarded = Vec::new();
            framer.filter(chunk, |_| Edit::Keep, |bytes| forwarded.push(bytes));
            forwarded
        };
        let chunk = Bytes::from_static(b"data: a\n\ndata: b\n\ndata: c");
        let forwarded = push(&chunk);
        assert_eq!(forwarded, ["data: a\n\ndata: b\n\n"]);
        assert_eq!(forwarded[0].as_ptr(), chunk.as_ptr());
        assert_eq!(push(&Bytes::from_static(b"\n\n")), ["data: c", "\n\n"]);
    }

    #[test]
    fn a_too_large_event_is_forwarded_but_not_examined() {
        for (size, examined) in [
            (MAX_EVENT, true),
            (MAX_EVENT + 1, false),
            (3 * MAX_EVENT, false),
        ] {
            // Its last line alone looks like an event to hide.
            let text = "x".repeat(size - "data: \ndata: hide\n\n".len());
            let large = format!("data: {text}\ndata: hide\n\n");
            // Enough events for some to be cut.
            let after = "data: after\n\n".repeat(200);
            let stream = format!("{large}data: hide\n\n{after}");
            let kept = format!("{large}{after}");
            for length in [1000, 65_536, stream.len()] {
                let case = format!("{size} in chunks of {length}");
                let chunks: Vec<_> = stream.as_bytes().chunks(length).collect();
                let found = events(&chunks);
                assert_eq!(found.len(), 201 + usize::from(examined), "{case}");
                assert_eq!(found[found.len() - 201], "hide", "{case}");
                assert!(filtered(&chunks) == kept, "{case}");
            }
        }
    }

    #[test]
    fn a_stream_without_line_ends_is_not_kept() {
        let mut framer = Framer::default();
        let chunk = Bytes::from(vec![b'x'; 100_000]);
        let mut forwarded = 0;
        for count in 1..=50 {
            framer.filter(&chunk, |_| Edit::Hide, |bytes| forwarded += bytes.len());
            assert!(framer.held.capacity() <= 2 * MAX_EVENT, "{count}");
            assert_eq!(forwarded + framer.held.len(), count * chunk.len());
        }
        assert_eq!(framer.held.capacity(), 0);
    }
}
