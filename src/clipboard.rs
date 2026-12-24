//! Wayland clipboard (WLR data-control) via wl-clipboard-rs, in-process.
//! Snapshot before paste, restore ~500 ms after (so the target app has
//! time to consume the paste first).

use std::io::Read;

use wl_clipboard_rs::copy::{MimeType as CopyMime, Options, Source};
use wl_clipboard_rs::paste::{
    get_contents, ClipboardType, Error as PasteError, MimeType as PasteMime, Seat,
};

/// Put `text` on the regular (Ctrl+C/V) clipboard.
pub fn set_text(text: &str) -> anyhow::Result<()> {
    let opts = Options::new();
    opts.copy(
        Source::Bytes(text.as_bytes().to_vec().into()),
        CopyMime::Text,
    )
    .map_err(|e| anyhow::anyhow!("clipboard set: {e}"))
}

/// Read the current clipboard as text, or None when empty/unsupported.
pub fn get_text() -> Option<String> {
    match get_contents(ClipboardType::Regular, Seat::Unspecified, PasteMime::Text) {
        Ok((mut pipe, _)) => {
            let mut buf = Vec::new();
            pipe.read_to_end(&mut buf).ok()?;
            Some(String::from_utf8_lossy(&buf).into_owned())
        }
        Err(PasteError::NoSeats | PasteError::ClipboardEmpty | PasteError::NoMimeType) => None,
        Err(e) => {
            log::warn!("clipboard get: {e}");
            None
        }
    }
}
