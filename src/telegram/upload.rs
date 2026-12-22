//! An image (a screenshot JPEG) ready to be uploaded with `sendPhoto` or `sendDocument`
//! ([`super::Telegram::send_image`]).
//!
//! Memory: the producer (the capture code) hands over one buffer laid out as
//! `[spare head room][JPEG]`, with a few spare bytes of capacity after the JPEG. The request body
//! is framed as `multipart/form-data` around the JPEG inside that buffer
//! ([`crate::net::multipart`]), so the image exists exactly once in the service, is never copied
//! and is freed when the [`ImageUpload`] is dropped. The buffer's room is checked here: a buffer
//! without enough of it is refused with an error instead of being grown (which would copy the
//! image).
//!
//! Telegram's `sendPhoto` limits: at most 10 MB, width + height at most 10000, aspect ratio at
//! most 20. An image outside them goes out with `sendDocument` (up to 50 MB), which delivers the
//! file as it is instead of as an inline (recompressed) photo.

use std::fmt;
use std::ops::Range;

use crate::net::multipart::{CLOSE_LEN, MultipartBody, MultipartError};

/// Largest image sent with `sendPhoto`.
pub const PHOTO_MAX_BYTES: usize = 10 * 1024 * 1024;
/// `sendPhoto`: width + height at most this.
pub const PHOTO_MAX_DIM_SUM: u64 = 10_000;
/// `sendPhoto`: the longer side at most this many times the shorter one.
pub const PHOTO_MAX_RATIO: u64 = 20;
/// Largest file Telegram accepts from a bot (`sendDocument`).
pub const DOCUMENT_MAX_BYTES: usize = 50 * 1024 * 1024;
/// Caption limit, in UTF-16 code units after entity parsing (like the message text limit).
pub const MAX_CAPTION_LEN: usize = 1024;
/// Media type of every upload (the capture helper encodes JPEG).
pub const IMAGE_MIME: &str = "image/jpeg";
/// Longest file name accepted.
const MAX_FILE_NAME: usize = 128;

/// Multipart field of the file in `sendPhoto`.
pub(crate) const PHOTO_FIELD: &str = "photo";
/// Multipart field of the file in `sendDocument` (the longer one: head room is sized for it, so a
/// switch from photo to document always fits).
pub(crate) const DOCUMENT_FIELD: &str = "document";
/// `chat_id` as long as it can get (sizes the smallest head an upload needs).
const LONGEST_CHAT_ID: &str = "-9223372036854775808";

/// The outcome of [`super::Telegram::send_image`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SentImage {
    pub message_id: i64,
    /// Delivered as a file (`sendDocument`): outside the photo limits, forced, or refused as a
    /// photo by Telegram.
    pub as_document: bool,
}

/// A JPEG in its upload buffer plus what Telegram needs to know about it.
pub struct ImageUpload {
    body: MultipartBody,
    width: u32,
    height: u32,
    file_name: String,
    force_document: bool,
}

impl fmt::Debug for ImageUpload {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Never the image itself.
        f.debug_struct("ImageUpload")
            .field("len", &self.len())
            .field("width", &self.width)
            .field("height", &self.height)
            .field("file_name", &self.file_name)
            .field("force_document", &self.force_document)
            .finish()
    }
}

impl ImageUpload {
    /// Take over `buf`, in which `buf[image]` is a JPEG of `width` x `height` pixels (0 = unknown:
    /// sent as a document) and `buf[..image.start]` free head room; the capacity after the image
    /// must have room for the closing multipart delimiter (46 bytes; producers reserve 64). The
    /// head room must at least hold the fields of a caption-less upload (about 300 bytes;
    /// producers reserve 4 KiB, so a caption and buttons fit too).
    ///
    /// `file_name` is what the recipient sees for a document: 1..=128 characters of
    /// `[A-Za-z0-9._-]`, not starting with a dot (e.g. `screenshot-20261222-140312.jpg`).
    ///
    /// Errors are one-line texts for the log or the chat; nothing is allocated or copied on any
    /// path (the buffer is dropped on error).
    pub fn new(buf: Vec<u8>, image: Range<usize>, width: u32, height: u32, file_name: String) -> Result<Self, String> {
        if image.start > image.end || image.end > buf.len() {
            return Err("the image is not inside its buffer".into());
        }
        let len = image.len();
        if len == 0 {
            return Err("the image is empty".into());
        }
        if len > DOCUMENT_MAX_BYTES {
            return Err(format!(
                "the image is too large for Telegram ({} MB; at most {} MB)",
                len.div_ceil(1024 * 1024),
                DOCUMENT_MAX_BYTES / (1024 * 1024)
            ));
        }
        if !valid_file_name(&file_name) {
            return Err("invalid image file name".into());
        }
        let body = MultipartBody::new(buf, image).map_err(|e| match e {
            MultipartError::NoRoom { have, .. } => {
                format!("the image buffer has no room after the image ({have} bytes spare, {CLOSE_LEN} needed)")
            }
            other => other.to_string(),
        })?;
        let upload = Self { body, width, height, file_name, force_document: false };
        let need = upload.head_len(&[("chat_id", LONGEST_CHAT_ID)], DOCUMENT_FIELD);
        if upload.head_room() < need {
            return Err(format!(
                "the image buffer has too little room in front of the image ({} bytes, at least {need} needed)",
                upload.head_room()
            ));
        }
        Ok(upload)
    }

    /// Within Telegram's `sendPhoto` limits: 1 byte to 10 MiB, both sides known, width + height
    /// at most 10000 and the longer side at most 20 times the shorter one.
    pub fn photo_allowed(&self) -> bool {
        let (w, h) = (u64::from(self.width), u64::from(self.height));
        (1..=PHOTO_MAX_BYTES).contains(&self.len())
            && w > 0
            && h > 0
            && w + h <= PHOTO_MAX_DIM_SUM
            && w.max(h) <= PHOTO_MAX_RATIO * w.min(h)
    }

    /// Send as a file even when it would be allowed as a photo (full resolution, no
    /// recompression by Telegram).
    pub fn set_force_document(&mut self, yes: bool) {
        self.force_document = yes;
    }

    pub fn force_document(&self) -> bool {
        self.force_document
    }

    /// Will go out with `sendDocument` (forced, or outside the photo limits).
    pub fn wants_document(&self) -> bool {
        self.force_document || !self.photo_allowed()
    }

    /// Size of the image in bytes.
    pub fn len(&self) -> usize {
        self.body.file_len()
    }

    /// Always false for an upload that was created successfully (empty images are refused).
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    pub fn file_name(&self) -> &str {
        &self.file_name
    }

    pub fn mime(&self) -> &'static str {
        IMAGE_MIME
    }

    /// Frame the request body with these text fields and the image under `file_field`.
    pub(crate) fn frame(&mut self, fields: &[(&str, &str)], file_field: &str) -> Result<(), MultipartError> {
        self.body.frame(fields, file_field, &self.file_name, IMAGE_MIME)
    }

    /// Head size [`ImageUpload::frame`] would need for these fields.
    pub(crate) fn head_len(&self, fields: &[(&str, &str)], file_field: &str) -> usize {
        self.body.head_len(fields, file_field, &self.file_name, IMAGE_MIME)
    }

    /// Free bytes in front of the image.
    pub(crate) fn head_room(&self) -> usize {
        self.body.head_room()
    }

    /// The request body (empty until framed).
    pub(crate) fn bytes(&self) -> &[u8] {
        self.body.bytes()
    }

    /// `multipart/form-data; boundary=…`.
    pub(crate) fn content_type(&self) -> &str {
        self.body.content_type()
    }
}

/// `[A-Za-z0-9._-]{1,128}`, not starting with a dot: safe in a quoted multipart parameter and as
/// a file name on the recipient's device.
fn valid_file_name(name: &str) -> bool {
    (1..=MAX_FILE_NAME).contains(&name.len())
        && !name.starts_with('.')
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'_' || b == b'-')
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Head room the capture side leaves in front of the image.
    pub(crate) const HEAD: usize = 4096;
    /// Spare capacity the capture side leaves after the image.
    pub(crate) const TAIL: usize = 64;

    /// A buffer laid out like the capture side's: `[HEAD zero bytes][len image bytes]` + `TAIL`.
    pub(crate) fn capture_buffer(head: usize, len: usize, tail: usize) -> (Vec<u8>, Range<usize>) {
        let mut buf = Vec::with_capacity(head + len + tail);
        buf.resize(head, 0);
        buf.extend((0..len).map(|i| (i % 251) as u8));
        (buf, head..head + len)
    }

    pub(crate) fn upload(len: usize, width: u32, height: u32) -> ImageUpload {
        let (buf, image) = capture_buffer(HEAD, len, TAIL);
        ImageUpload::new(buf, image, width, height, "screenshot-20261222-140312.jpg".into()).unwrap()
    }

    /// Like [`upload`] but with untouched zero pages (cheap even for tens of MiB): the allocation
    /// is zeroed by the OS and truncating keeps its capacity as the tail room.
    fn zeroed_upload(len: usize, width: u32, height: u32) -> ImageUpload {
        let mut buf = vec![0u8; HEAD + len + TAIL];
        buf.truncate(HEAD + len);
        ImageUpload::new(buf, HEAD..HEAD + len, width, height, "a.jpg".into()).unwrap()
    }

    #[test]
    fn photo_limits_on_the_dimensions() {
        let ok = |w, h| upload(1000, w, h).photo_allowed();
        assert!(ok(1920, 1080));
        // width + height
        assert!(ok(5000, 5000));
        assert!(!ok(5001, 5000));
        assert!(ok(9500, 500), "sum 10000 at a 19:1 ratio");
        assert!(!ok(9501, 500), "sum 10001");
        assert!(!ok(9524, 476), "sum 10000 but just over 20:1");
        // aspect ratio
        assert!(ok(2000, 100), "exactly 20:1");
        assert!(!ok(2001, 100), "just over 20:1");
        assert!(ok(100, 2000));
        assert!(!ok(100, 2001));
        // unknown or empty dimensions
        assert!(!ok(0, 1080));
        assert!(!ok(1920, 0));
        // u64 arithmetic: huge values cannot overflow into "allowed"
        assert!(!ok(u32::MAX, u32::MAX));
        assert!(!ok(u32::MAX, 1));
    }

    #[test]
    fn photo_limit_on_the_size() {
        assert!(zeroed_upload(PHOTO_MAX_BYTES, 1920, 1080).photo_allowed());
        let big = zeroed_upload(PHOTO_MAX_BYTES + 1, 1920, 1080);
        assert!(!big.photo_allowed());
        assert!(big.wants_document());
        assert_eq!(big.len(), PHOTO_MAX_BYTES + 1);
        // the document limit is the hard limit
        assert!(zeroed_upload(DOCUMENT_MAX_BYTES, 1920, 1080).wants_document());
        let buf = vec![0u8; HEAD + DOCUMENT_MAX_BYTES + 1];
        let e = ImageUpload::new(buf, HEAD..HEAD + DOCUMENT_MAX_BYTES + 1, 1, 1, "a.jpg".into()).unwrap_err();
        assert_eq!(e, "the image is too large for Telegram (51 MB; at most 50 MB)");
    }

    #[test]
    fn forcing_a_document() {
        let mut u = upload(1000, 1920, 1080);
        assert!(!u.wants_document() && !u.force_document());
        u.set_force_document(true);
        assert!(u.wants_document() && u.force_document() && u.photo_allowed());
        u.set_force_document(false);
        assert!(!u.wants_document());
        assert_eq!((u.width(), u.height(), u.len(), u.is_empty()), (1920, 1080, 1000, false));
        assert_eq!((u.file_name(), u.mime()), ("screenshot-20261222-140312.jpg", "image/jpeg"));
    }

    #[test]
    fn buffers_without_room_are_refused_cleanly() {
        let name = || "a.jpg".to_string();
        // no spare capacity for the closing delimiter
        let (buf, image) = capture_buffer(HEAD, 100, CLOSE_LEN - 1);
        let e = ImageUpload::new(buf, image, 10, 10, name()).unwrap_err();
        assert!(e.contains("no room after the image") && e.contains("45 bytes spare"), "{e}");
        let (buf, image) = capture_buffer(HEAD, 100, CLOSE_LEN);
        assert!(ImageUpload::new(buf, image, 10, 10, name()).is_ok());
        // too little room in front for even a caption-less request
        let (buf, image) = capture_buffer(64, 100, TAIL);
        let e = ImageUpload::new(buf, image, 10, 10, name()).unwrap_err();
        assert!(e.contains("too little room in front of the image (64 bytes"), "{e}");
        // the minimum is exactly what a caption-less sendDocument needs
        let need = {
            let (buf, image) = capture_buffer(HEAD, 100, TAIL);
            ImageUpload::new(buf, image, 10, 10, name()).unwrap().head_len(&[("chat_id", LONGEST_CHAT_ID)], "document")
        };
        assert!(need < 400, "{need}");
        let (buf, image) = capture_buffer(need, 100, TAIL);
        let mut u = ImageUpload::new(buf, image, 10, 10, name()).unwrap();
        u.frame(&[("chat_id", LONGEST_CHAT_ID)], DOCUMENT_FIELD).unwrap();
        let (buf, image) = capture_buffer(need - 1, 100, TAIL);
        assert!(ImageUpload::new(buf, image, 10, 10, name()).is_err());
    }

    #[test]
    fn bad_ranges_names_and_empty_images_are_refused() {
        let (buf, _) = capture_buffer(HEAD, 100, TAIL);
        assert_eq!(
            ImageUpload::new(buf, HEAD..HEAD + 101, 1, 1, "a.jpg".into()).unwrap_err(),
            "the image is not inside its buffer"
        );
        let (buf, _) = capture_buffer(HEAD, 100, TAIL);
        assert_eq!(ImageUpload::new(buf, HEAD..HEAD, 1, 1, "a.jpg".into()).unwrap_err(), "the image is empty");
        for bad in ["", ".hidden.jpg", "a b.jpg", "a\".jpg", "a/b.jpg", "a\r\n.jpg", "\u{e9}.jpg", &"n".repeat(129)] {
            let (buf, image) = capture_buffer(HEAD, 100, TAIL);
            assert_eq!(
                ImageUpload::new(buf, image, 1, 1, bad.into()).unwrap_err(),
                "invalid image file name",
                "{bad:?}"
            );
        }
        assert!(valid_file_name(&"n".repeat(128)));
    }

    #[test]
    fn debug_output_never_contains_the_image() {
        let u = upload(3, 1, 1);
        assert_eq!(
            format!("{u:?}"),
            "ImageUpload { len: 3, width: 1, height: 1, file_name: \"screenshot-20261222-140312.jpg\", \
             force_document: false }"
        );
    }
}
