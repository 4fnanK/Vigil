//! `multipart/form-data` request bodies (RFC 7578) framed around a file that already sits in its
//! final buffer (pure, no I/O).
//!
//! Why: an uploaded screenshot is the largest thing the service ever holds in memory. The capture
//! side reads the image straight into a buffer that leaves free *head room* in front of it and
//! spare *capacity* after it: `[head room][file]`, plus at least [`CLOSE_LEN`] bytes of capacity.
//! [`MultipartBody::frame`] writes the text fields and the file part's header right-aligned into
//! the head room, so that they end exactly where the file starts, and the closing delimiter into
//! the spare capacity. The request body is then one contiguous slice of that buffer: the file is
//! never copied or moved, and the buffer never reallocates. Framing again (for example `photo` →
//! `document` after Telegram refused a photo) rewrites only the head.
//!
//! Layout (every line ends with CRLF; `B` is the boundary, `vigil-` + 32 random hex digits):
//!
//! ```text
//! --B
//! Content-Disposition: form-data; name="chat_id"
//!
//! 123456789
//! ... one such part per text field ...
//! --B
//! Content-Disposition: form-data; name="photo"; filename="screenshot.jpg"
//! Content-Type: image/jpeg
//!
//! <file bytes>
//! --B--
//! ```
//!
//! The boundary carries 128 random bits (OS RNG), so the file is not scanned for it: a file that
//! happens to contain it is practically impossible. It consists of token characters only, so the
//! `Content-Type` header needs no quoting.

use std::fmt;
use std::ops::Range;

/// Fixed start of every boundary.
const BOUNDARY_PREFIX: &[u8] = b"vigil-";
/// Random bytes in a boundary (written as twice as many hex digits).
const BOUNDARY_RANDOM: usize = 16;
/// Length of a boundary: `vigil-` + 32 hex digits.
pub const BOUNDARY_LEN: usize = BOUNDARY_PREFIX.len() + 2 * BOUNDARY_RANDOM;
/// Bytes after the file: CRLF `--` boundary `--` CRLF. The buffer's spare capacity after the
/// file must hold at least this many bytes.
pub const CLOSE_LEN: usize = 4 + BOUNDARY_LEN + 4;
/// Longest field name, file name or media type accepted.
const MAX_PARAM: usize = 256;

/// Why a body could not be built.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MultipartError {
    /// Not enough free room: `need` bytes are required, `have` are free. From
    /// [`MultipartBody::frame`] this is the head in front of the file (nothing was changed); from
    /// [`MultipartBody::new`] the capacity after the file for the closing delimiter.
    NoRoom { need: usize, have: usize },
    /// The file range is not inside the buffer.
    BadRange,
    /// A field name, file name or media type is empty, longer than 256 bytes, or contains a
    /// character that could break the part header (`"`, `\`, CR, LF, other controls, non-ASCII).
    InvalidName,
}

impl fmt::Display for MultipartError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MultipartError::NoRoom { need, have } => {
                write!(f, "not enough room in the upload buffer ({need} bytes needed, {have} free)")
            }
            MultipartError::BadRange => f.write_str("the file is not inside the upload buffer"),
            MultipartError::InvalidName => f.write_str("invalid field name, file name or media type"),
        }
    }
}

impl std::error::Error for MultipartError {}

/// A `multipart/form-data` body built in place around one file. See the module docs.
pub struct MultipartBody {
    /// `[unused head room][head][file][closing delimiter]` once framed.
    buf: Vec<u8>,
    /// First byte of the request body in `buf` (the start of the head).
    start: usize,
    /// The file; it never moves.
    file: Range<usize>,
    boundary: [u8; BOUNDARY_LEN],
    /// `multipart/form-data; boundary=…`, built once.
    content_type: String,
    framed: bool,
}

impl fmt::Debug for MultipartBody {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Never the contents (a screenshot, a caption).
        f.debug_struct("MultipartBody")
            .field("len", &self.bytes().len())
            .field("file_len", &self.file_len())
            .field("head_room", &self.head_room())
            .finish_non_exhaustive()
    }
}

impl MultipartBody {
    /// Take over `buf`, whose bytes `buf[file]` are the file and `buf[..file.start]` free head
    /// room. Anything after `file.end` is discarded; the capacity after the file must hold at least
    /// [`CLOSE_LEN`] bytes, so framing never reallocates. The boundary is random.
    pub fn new(buf: Vec<u8>, file: Range<usize>) -> Result<Self, MultipartError> {
        let mut random = [0u8; BOUNDARY_RANDOM];
        crate::util::rand::fill(&mut random);
        Self::with_random(buf, file, random)
    }

    /// [`MultipartBody::new`] with the given boundary randomness (tests need fixed bytes).
    fn with_random(
        mut buf: Vec<u8>,
        file: Range<usize>,
        random: [u8; BOUNDARY_RANDOM],
    ) -> Result<Self, MultipartError> {
        if file.start > file.end || file.end > buf.len() {
            return Err(MultipartError::BadRange);
        }
        let tail = buf.capacity() - file.end;
        if tail < CLOSE_LEN {
            return Err(MultipartError::NoRoom { need: CLOSE_LEN, have: tail });
        }
        buf.truncate(file.end);
        let boundary = boundary_from(random);
        let mut content_type = String::with_capacity(30 + BOUNDARY_LEN);
        content_type.push_str("multipart/form-data; boundary=");
        content_type.extend(boundary.iter().map(|&b| char::from(b)));
        Ok(Self { buf, start: file.start, file, boundary, content_type, framed: false })
    }

    /// Write the text `fields` (name, value) and the header of the file part (`file_field`,
    /// `file_name`, `mime`) right-aligned in front of the file, and the closing delimiter after
    /// it. May be called again with other fields or another field name: only the head moves.
    ///
    /// Fails without changing anything when a name is unsafe ([`MultipartError::InvalidName`]) or
    /// the head does not fit the head room ([`MultipartError::NoRoom`]). Values are sent as they
    /// are (UTF-8; line breaks are allowed in a part).
    pub fn frame(
        &mut self,
        fields: &[(&str, &str)],
        file_field: &str,
        file_name: &str,
        mime: &str,
    ) -> Result<(), MultipartError> {
        let names_ok = fields.iter().all(|(name, _)| safe_param(name))
            && safe_param(file_field)
            && safe_param(file_name)
            && safe_param(mime);
        if !names_ok {
            return Err(MultipartError::InvalidName);
        }
        let need = self.head_len(fields, file_field, file_name, mime);
        let have = self.file.start;
        if need > have {
            return Err(MultipartError::NoRoom { need, have });
        }
        let start = have - need;
        let boundary = self.boundary;
        let buf = &mut self.buf;
        let mut at = start;
        write_head(&boundary, fields, file_field, file_name, mime, &mut |part: &[u8]| {
            buf[at..at + part.len()].copy_from_slice(part);
            at += part.len();
        });
        debug_assert_eq!(at, self.file.start, "the head must end where the file starts");
        // The closing delimiter goes into the capacity reserved after the file (checked in `new`),
        // so these appends never reallocate.
        self.buf.truncate(self.file.end);
        self.buf.extend_from_slice(b"\r\n--");
        self.buf.extend_from_slice(&boundary);
        self.buf.extend_from_slice(b"--\r\n");
        self.start = start;
        self.framed = true;
        Ok(())
    }

    /// Size of the head [`MultipartBody::frame`] would write for these arguments (callers use it
    /// to fit a caption into the head room).
    pub fn head_len(&self, fields: &[(&str, &str)], file_field: &str, file_name: &str, mime: &str) -> usize {
        let mut n = 0;
        write_head(&self.boundary, fields, file_field, file_name, mime, &mut |part: &[u8]| n += part.len());
        n
    }

    /// Free bytes in front of the file (the largest head that fits).
    pub fn head_room(&self) -> usize {
        self.file.start
    }

    /// The request body; empty until [`MultipartBody::frame`] has succeeded once.
    pub fn bytes(&self) -> &[u8] {
        if self.framed { &self.buf[self.start..] } else { &[] }
    }

    /// `multipart/form-data; boundary=…` for the request's `Content-Type` header.
    pub fn content_type(&self) -> &str {
        &self.content_type
    }

    /// The file bytes.
    pub fn file(&self) -> &[u8] {
        &self.buf[self.file.clone()]
    }

    pub fn file_len(&self) -> usize {
        self.file.len()
    }
}

/// `vigil-` + the random bytes as lower-case hex.
fn boundary_from(random: [u8; BOUNDARY_RANDOM]) -> [u8; BOUNDARY_LEN] {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut b = [0u8; BOUNDARY_LEN];
    b[..BOUNDARY_PREFIX.len()].copy_from_slice(BOUNDARY_PREFIX);
    for (i, byte) in random.iter().enumerate() {
        b[BOUNDARY_PREFIX.len() + 2 * i] = HEX[usize::from(byte >> 4)];
        b[BOUNDARY_PREFIX.len() + 2 * i + 1] = HEX[usize::from(byte & 0x0F)];
    }
    b
}

/// A name or media type that can be put between quotes in a part header as it is.
fn safe_param(s: &str) -> bool {
    (1..=MAX_PARAM).contains(&s.len()) && s.bytes().all(|b| (0x20..=0x7E).contains(&b) && b != b'"' && b != b'\\')
}

/// Emit the head (text parts, then the file part's header) through `out`. The same code measures
/// and writes it, so the two can never disagree.
fn write_head<F: FnMut(&[u8])>(
    boundary: &[u8],
    fields: &[(&str, &str)],
    file_field: &str,
    file_name: &str,
    mime: &str,
    out: &mut F,
) {
    for (name, value) in fields {
        part_start(boundary, out);
        out(b"Content-Disposition: form-data; name=\"");
        out(name.as_bytes());
        out(b"\"\r\n\r\n");
        out(value.as_bytes());
        out(b"\r\n");
    }
    part_start(boundary, out);
    out(b"Content-Disposition: form-data; name=\"");
    out(file_field.as_bytes());
    out(b"\"; filename=\"");
    out(file_name.as_bytes());
    out(b"\"\r\nContent-Type: ");
    out(mime.as_bytes());
    out(b"\r\n\r\n");
}

fn part_start<F: FnMut(&[u8])>(boundary: &[u8], out: &mut F) {
    out(b"--");
    out(boundary);
    out(b"\r\n");
}

#[cfg(test)]
mod tests {
    use super::*;

    const RANDOM: [u8; 16] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];
    const B: &str = "vigil-000102030405060708090a0b0c0d0e0f";
    const FILE: &[u8] = b"\xFF\xD8 jpeg \r\n--vigil- data \xFF\xD9";

    /// `[head_room zero bytes][FILE]` with exactly `tail` spare bytes of capacity.
    fn buffer(head_room: usize, tail: usize) -> Vec<u8> {
        let mut buf = Vec::with_capacity(head_room + FILE.len() + tail);
        buf.resize(head_room, 0);
        buf.extend_from_slice(FILE);
        assert_eq!(buf.capacity(), head_room + FILE.len() + tail, "allocator gave extra capacity");
        buf
    }

    fn body(head_room: usize) -> MultipartBody {
        MultipartBody::with_random(buffer(head_room, CLOSE_LEN), head_room..head_room + FILE.len(), RANDOM).unwrap()
    }

    fn fields() -> [(&'static str, &'static str); 3] {
        [("chat_id", "123456789"), ("caption", "📸 <b>LAPTOP</b> · 22 Dec 14:03:12"), ("parse_mode", "HTML")]
    }

    fn expected(file_field: &str) -> Vec<u8> {
        let mut e = format!(
            "--{B}\r\nContent-Disposition: form-data; name=\"chat_id\"\r\n\r\n123456789\r\n\
             --{B}\r\nContent-Disposition: form-data; name=\"caption\"\r\n\r\n📸 <b>LAPTOP</b> · 22 Dec 14:03:12\r\n\
             --{B}\r\nContent-Disposition: form-data; name=\"parse_mode\"\r\n\r\nHTML\r\n\
             --{B}\r\nContent-Disposition: form-data; name=\"{file_field}\"; filename=\"screenshot-20261222-140312.jpg\"\r\n\
             Content-Type: image/jpeg\r\n\r\n"
        )
        .into_bytes();
        e.extend_from_slice(FILE);
        e.extend_from_slice(format!("\r\n--{B}--\r\n").as_bytes());
        e
    }

    #[test]
    fn golden_layout() {
        let mut b = body(4096);
        assert!(b.bytes().is_empty(), "nothing to send before the first frame");
        b.frame(&fields(), "photo", "screenshot-20261222-140312.jpg", "image/jpeg").unwrap();
        assert_eq!(String::from_utf8_lossy(b.bytes()), String::from_utf8_lossy(&expected("photo")));
        assert_eq!(b.bytes(), expected("photo").as_slice());
        assert_eq!(b.content_type(), format!("multipart/form-data; boundary={B}"));
        assert_eq!(b.file(), FILE);
        assert_eq!(b.file_len(), FILE.len());
        assert_eq!(CLOSE_LEN, 46);
        assert_eq!(BOUNDARY_LEN, 38);
        // the head ends exactly at the file, the closing delimiter fills the reserved tail
        let head = b.head_len(&fields(), "photo", "screenshot-20261222-140312.jpg", "image/jpeg");
        assert_eq!(b.bytes().len(), head + FILE.len() + CLOSE_LEN);
        assert_eq!(b.buf.len(), b.buf.capacity());
    }

    #[test]
    fn reframing_moves_only_the_head() {
        let mut b = body(4096);
        let (ptr, cap) = (b.buf.as_ptr(), b.buf.capacity());
        b.frame(&fields(), "photo", "screenshot-20261222-140312.jpg", "image/jpeg").unwrap();
        let photo_start = b.start;
        let file_at = b.bytes()[b.bytes().len() - FILE.len() - CLOSE_LEN..].as_ptr();
        b.frame(&fields(), "document", "screenshot-20261222-140312.jpg", "image/jpeg").unwrap();
        assert_eq!(b.bytes(), expected("document").as_slice());
        assert_eq!(b.start, photo_start - 3, "\"document\" is 3 bytes longer than \"photo\"");
        assert_eq!((b.buf.as_ptr(), b.buf.capacity()), (ptr, cap), "no reallocation");
        assert_eq!(b.bytes()[b.bytes().len() - FILE.len() - CLOSE_LEN..].as_ptr(), file_at, "the file never moves");
        assert_eq!(b.file(), FILE);
        // and back, with fewer fields: still consistent
        b.frame(&[("chat_id", "-42")], "photo", "a.jpg", "image/jpeg").unwrap();
        let text = String::from_utf8_lossy(b.bytes()).into_owned();
        assert!(text.starts_with(&format!("--{B}\r\nContent-Disposition: form-data; name=\"chat_id\"\r\n\r\n-42\r\n")));
        assert_eq!(text.matches(&format!("--{B}")).count(), 3, "two part starts and the close");
        assert!(b.bytes().ends_with(format!("\r\n--{B}--\r\n").as_bytes()));
        assert_eq!((b.buf.as_ptr(), b.buf.capacity()), (ptr, cap));
    }

    #[test]
    fn too_little_head_room_changes_nothing() {
        let f = [("chat_id", "1")];
        let need = body(0).head_len(&f, "photo", "a.jpg", "image/jpeg");
        // exactly enough
        let mut exact = body(need);
        exact.frame(&f, "photo", "a.jpg", "image/jpeg").unwrap();
        assert_eq!(exact.start, 0);
        // one byte short
        let mut short = body(need - 1);
        assert_eq!(
            short.frame(&f, "photo", "a.jpg", "image/jpeg"),
            Err(MultipartError::NoRoom { need, have: need - 1 })
        );
        assert!(short.bytes().is_empty());
        // a failed re-frame keeps the previous, complete body
        let mut b = body(need + 2);
        b.frame(&f, "photo", "a.jpg", "image/jpeg").unwrap();
        let before = b.bytes().to_vec();
        assert_eq!(
            b.frame(&f, "document", "a.jpg", "image/jpeg"),
            Err(MultipartError::NoRoom { need: need + 3, have: need + 2 })
        );
        assert_eq!(b.bytes(), before.as_slice());
    }

    #[test]
    fn construction_checks_the_range_and_the_tail_room() {
        let len = FILE.len();
        assert_eq!(
            MultipartBody::with_random(buffer(8, CLOSE_LEN - 1), 8..8 + len, RANDOM).unwrap_err(),
            MultipartError::NoRoom { need: CLOSE_LEN, have: CLOSE_LEN - 1 }
        );
        assert!(MultipartBody::with_random(buffer(8, CLOSE_LEN), 8..8 + len, RANDOM).is_ok());
        // past the end, reversed (start after end), far past the end
        for bad in [8..9 + len, Range { start: 9, end: 8 }, 0..usize::MAX] {
            assert_eq!(
                MultipartBody::with_random(buffer(8, 64), bad.clone(), RANDOM).unwrap_err(),
                MultipartError::BadRange,
                "{bad:?}"
            );
        }
        // bytes after the file are not part of it (and their room counts as tail room)
        let mut buf = buffer(512, 64);
        buf.extend_from_slice(b"junk");
        let mut b = MultipartBody::with_random(buf, 512..512 + len, RANDOM).unwrap();
        b.frame(&[], "document", "a.jpg", "image/jpeg").unwrap();
        assert!(b.bytes().ends_with(&[FILE, format!("\r\n--{B}--\r\n").as_bytes()].concat()));
        assert_eq!(b.file(), FILE);
        // an empty file is framed like any other
        let mut v = Vec::with_capacity(512 + CLOSE_LEN);
        v.resize(512, 0);
        let mut empty = MultipartBody::with_random(v, 512..512, RANDOM).unwrap();
        empty.frame(&[], "document", "a.jpg", "image/jpeg").unwrap();
        assert!(empty.bytes().ends_with(format!("image/jpeg\r\n\r\n\r\n--{B}--\r\n").as_bytes()));
    }

    #[test]
    fn unsafe_names_are_refused() {
        let mut b = body(4096);
        for (fields, field, name, mime) in [
            (&[("chat\"id", "1")][..], "photo", "a.jpg", "image/jpeg"),
            (&[("", "1")][..], "photo", "a.jpg", "image/jpeg"),
            (&[], "pho\r\nto", "a.jpg", "image/jpeg"),
            (&[], "photo", "a\".jpg", "image/jpeg"),
            (&[], "photo", "a\\.jpg", "image/jpeg"),
            (&[], "photo", "\u{e9}.jpg", "image/jpeg"),
            (&[], "photo", "", "image/jpeg"),
            (&[], "photo", "a.jpg", "image/jpeg\r\nX: 1"),
        ] {
            assert_eq!(b.frame(fields, field, name, mime), Err(MultipartError::InvalidName), "{field} {name} {mime}");
        }
        assert!(b.bytes().is_empty());
        let long = "n".repeat(MAX_PARAM + 1);
        assert_eq!(b.frame(&[], "photo", &long, "image/jpeg"), Err(MultipartError::InvalidName));
        // values may contain anything, including line breaks
        b.frame(&[("caption", "line 1\r\nline \"2\"")], "photo", "a b.jpg", "image/jpeg").unwrap();
    }

    #[test]
    fn random_boundaries() {
        let mk = || MultipartBody::new(buffer(1024, CLOSE_LEN), 1024..1024 + FILE.len()).unwrap();
        let (a, b) = (mk(), mk());
        for body in [&a, &b] {
            let boundary = body.content_type().strip_prefix("multipart/form-data; boundary=").unwrap();
            assert_eq!(boundary.len(), BOUNDARY_LEN);
            let hex = boundary.strip_prefix("vigil-").unwrap();
            assert!(hex.bytes().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c)), "{boundary}");
            assert!(crate::net::http1::valid_header_value(body.content_type()));
        }
        assert_ne!(a.content_type(), b.content_type());
        assert_eq!(&boundary_from([0xAB; 16])[6..10], b"abab");
        // never prints the contents
        let dbg = format!("{a:?}");
        assert!(dbg.starts_with("MultipartBody { len: 0, file_len: ") && !dbg.contains("jpeg"), "{dbg}");
    }

    /// A real multipart parser reads the fields and the file back exactly (on the transport in
    /// use; `VIGIL_HTTP_TRANSPORT=direct|winhttp` picks one):
    /// `cargo test --lib net::multipart -- --ignored --nocapture`.
    #[test]
    #[ignore = "needs internet access to httpbin.org"]
    fn live_server_parses_the_body() {
        use crate::net::http::{HttpClient, Interruptible};
        let file: Vec<u8> = (0..100 * 1024).map(|i| b'a' + (i % 26) as u8).collect();
        let mut buf = Vec::with_capacity(4096 + file.len() + 64);
        buf.resize(4096, 0);
        buf.extend_from_slice(&file);
        let mut b = MultipartBody::new(buf, 4096..4096 + file.len()).unwrap();
        b.frame(&[("chat_id", "-42"), ("caption", "📸 <b>PC</b>\r\nline 2")], "photo", "s.jpg", "text/plain").unwrap();
        let http = HttpClient::new("VigilTest/1.0").unwrap();
        let r = http
            .post(
                "httpbin.org",
                "/post",
                b.content_type(),
                b.bytes(),
                std::time::Duration::from_secs(60),
                Interruptible::UntilSent,
            )
            .unwrap_or_else(|e| panic!("transport failed: {e}"));
        assert_eq!(r.status, 200, "{}", String::from_utf8_lossy(&r.body));
        let v: serde_json::Value = serde_json::from_slice(&r.body).unwrap();
        println!(
            "{}: form {} / file {} bytes",
            http.transport_name(),
            v["form"],
            v["files"]["photo"].as_str().map_or(0, str::len)
        );
        assert_eq!(v["form"]["chat_id"], "-42");
        assert_eq!(v["form"]["caption"], "📸 <b>PC</b>\r\nline 2");
        assert_eq!(v["files"]["photo"].as_str().unwrap().as_bytes(), file.as_slice());
    }
}
