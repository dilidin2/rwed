//! Text injection into the focused window.
//!
//! Three modes (config `paste_mode`):
//! - `clipboard`: snapshot clipboard → set text → synthetic Ctrl+V
//!   (Ctrl+Shift+V in terminals) → restore clipboard. Atomic, instant.
//! - `auto`: clipboard, choosing the paste combo from the focused window
//!   class (compositor IPC) against the config's terminal list.
//! - `type`: char-by-char via the uinput virtual keyboard. Slow but
//!   universal — works where paste shortcuts are rebound. Used as the
//!   fallback when the text contains characters we cannot key (non-ASCII).
//!
//! If /dev/uinput is unavailable (udev rule / group not applied), the
//! text is still placed on the clipboard and the user is told to paste
//! manually — transcription is never lost to an injection failure.

use std::thread;
use std::time::Duration;

use uinput::event::keyboard::{Key, Keyboard};
use uinput::Device;

use crate::clipboard;
use crate::focus::focused_class;
use crate::notify;

#[derive(Debug)]
#[allow(dead_code)] // fields are for future diagnostics; variants used via Debug
pub enum InjectOutcome {
    /// Text landed in the focused app via the clipboard path.
    Pasted { via_terminal_combo: bool },
    /// Text was typed char-by-char.
    Typed,
    /// uinput was unavailable; text is on the clipboard for manual paste.
    ClipboardOnly(String /* reason */),
}

/// Create the virtual keyboard.
fn open_keyboard() -> anyhow::Result<Device> {
    let dev = uinput::default()
        .map_err(|e| anyhow::anyhow!("/dev/uinput: {e}"))?
        .name("rwed")
        .map_err(|e| anyhow::anyhow!("uinput name: {e}"))?
        .event(Keyboard::All)
        .map_err(|e| anyhow::anyhow!("uinput event: {e}"))?
        .create()
        .map_err(|e| anyhow::anyhow!("uinput create: {e}"))?;
    // Sway/libinput needs a beat before it accepts events from the new
    // device (measured ~90-100 ms after UI_DEV_CREATE); keys sent before
    // registration are silently dropped. Wait until the compositor lists
    // the device instead of guessing a fixed delay.
    wait_for_keyboard("rwed");
    Ok(dev)
}

/// Block until `swaymsg -t get_inputs` lists a keyboard named `name`.
/// Up to 1 s of 5 ms-spaced polls. niri has no IPC command listing input
/// devices, and if swaymsg is unavailable (non-Sway session) there is
/// nothing to observe, so both fall back to the fixed delay below.
fn wait_for_keyboard(name: &str) {
    if crate::focus::backend() != "sway" {
        log::info!("niri session: using fixed 200 ms keyboard registration delay");
        thread::sleep(Duration::from_millis(200));
        return;
    }
    use std::time::Instant;
    let start = Instant::now();
    let deadline = Duration::from_millis(1000);
    let mut sway = true;
    while start.elapsed() < deadline {
        match std::process::Command::new("swaymsg")
            .arg("-t")
            .arg("get_inputs")
            .output()
        {
            Ok(out) if out.status.success() => {
                if String::from_utf8_lossy(&out.stdout).contains(name) {
                    log::info!(
                        "uinput keyboard registered after {} ms",
                        start.elapsed().as_millis()
                    );
                    return;
                }
            }
            Err(_) => {
                sway = false;
                break;
            }
            Ok(_) => {} // transient failure, keep polling
        }
        thread::sleep(Duration::from_millis(5));
    }
    if !sway {
        log::warn!("swaymsg unavailable; using fixed 200 ms registration delay");
        thread::sleep(Duration::from_millis(200));
    } else {
        log::warn!("keyboard not listed by swaymsg within 1 s; sending anyway");
    }
}

/// Map an ASCII char to (key, needs-shift). Non-mappable → None.
fn char_to_key(c: char) -> Option<(Key, bool)> {
    let upper = |k: Key| Some((k, true));
    let plain = |k: Key| Some((k, false));
    match c {
        'a'..='z' => {
            let k = match c {
                'a' => Key::A,
                'b' => Key::B,
                'c' => Key::C,
                'd' => Key::D,
                'e' => Key::E,
                'f' => Key::F,
                'g' => Key::G,
                'h' => Key::H,
                'i' => Key::I,
                'j' => Key::J,
                'k' => Key::K,
                'l' => Key::L,
                'm' => Key::M,
                'n' => Key::N,
                'o' => Key::O,
                'p' => Key::P,
                'q' => Key::Q,
                'r' => Key::R,
                's' => Key::S,
                't' => Key::T,
                'u' => Key::U,
                'v' => Key::V,
                'w' => Key::W,
                'x' => Key::X,
                'y' => Key::Y,
                'z' => Key::Z,
                _ => unreachable!(),
            };
            plain(k)
        }
        'A'..='Z' => char_to_key(c.to_ascii_lowercase()).map(|(k, _)| (k, true)),
        '0'..='9' => {
            let k = match c {
                '0' => Key::_0,
                '1' => Key::_1,
                '2' => Key::_2,
                '3' => Key::_3,
                '4' => Key::_4,
                '5' => Key::_5,
                '6' => Key::_6,
                '7' => Key::_7,
                '8' => Key::_8,
                '9' => Key::_9,
                _ => unreachable!(),
            };
            plain(k)
        }
        ' ' => plain(Key::Space),
        '.' => plain(Key::Dot),
        ',' => plain(Key::Comma),
        '/' => plain(Key::Slash),
        '-' => plain(Key::Minus),
        '=' => plain(Key::Equal),
        '[' => plain(Key::LeftBrace),
        ']' => plain(Key::RightBrace),
        '\\' => plain(Key::BackSlash),
        ';' => plain(Key::SemiColon),
        '\'' => plain(Key::Apostrophe),
        '`' => plain(Key::Grave),
        '!' => upper(Key::_1),
        '@' => upper(Key::_2),
        '#' => upper(Key::_3),
        '$' => upper(Key::_4),
        '%' => upper(Key::_5),
        '^' => upper(Key::_6),
        '&' => upper(Key::_7),
        '*' => upper(Key::_8),
        '(' => upper(Key::_9),
        ')' => upper(Key::_0),
        '?' => upper(Key::Slash),
        ':' => upper(Key::SemiColon),
        '"' => upper(Key::Apostrophe),
        '<' => upper(Key::Comma),
        '>' => upper(Key::Dot),
        '_' => upper(Key::Minus),
        '+' => upper(Key::Equal),
        '{' => upper(Key::LeftBrace),
        '}' => upper(Key::RightBrace),
        '|' => upper(Key::BackSlash),
        '~' => upper(Key::Grave),
        _ => None,
    }
}

fn is_typeable(text: &str) -> bool {
    text.chars().all(|c| char_to_key(c).is_some())
}

fn click_key(dev: &mut Device, key: Key, shift: bool) -> anyhow::Result<()> {
    // Each transition gets its own SYN_REPORT: the kernel delivers events
    // to listeners only after EV_SYN, so a single trailing sync would
    // hand the compositor one atomic batch instead of a temporal sequence.
    if shift {
        dev.press(&Key::LeftShift)?;
        dev.synchronize()?;
    }
    dev.press(&key)?;
    dev.synchronize()?;
    dev.release(&key)?;
    dev.synchronize()?;
    if shift {
        dev.release(&Key::LeftShift)?;
        dev.synchronize()?;
    }
    Ok(())
}

fn click_combo(dev: &mut Device, keys: &[Key]) -> anyhow::Result<()> {
    // Same rule as click_key: one SYN_REPORT per press/release, like a
    // physical keyboard scan at each transition.
    for k in keys {
        dev.press(k)?;
        dev.synchronize()?;
    }
    thread::sleep(Duration::from_millis(20));
    for k in keys.iter().rev() {
        dev.release(k)?;
        dev.synchronize()?;
    }
    Ok(())
}

fn type_text(dev: &mut Device, text: &str) -> anyhow::Result<()> {
    for c in text.chars() {
        let (key, shift) = char_to_key(c)
            .ok_or_else(|| anyhow::anyhow!("character {c:?} cannot be typed via uinput"))?;
        click_key(dev, key, shift)?;
    }
    Ok(())
}

/// Inject `text` at the cursor per the config's paste mode.
pub fn inject(
    text: &str,
    paste_mode: &str,
    clipboard_restore: bool,
    terminal_classes: &[String],
) -> InjectOutcome {
    let terminal = match focused_class() {
        Some(class) => {
            let is_term = terminal_classes.iter().any(|t| t == &class);
            log::info!("focused window class: {class:?} (terminal: {is_term})");
            is_term
        }
        None => {
            log::warn!("focused window unknown; assuming non-terminal (Ctrl+V)");
            false
        }
    };

    // SPEC §5.2: `auto`/`clipboard` always go through the clipboard (atomic,
    // instant). `type` is the explicit last resort; if the text contains a
    // character we cannot key, type_text fails and we fall back to the
    // clipboard below.
    let use_type_mode = paste_mode == "type";
    if use_type_mode && !is_typeable(text) {
        log::info!("text has characters untypeable via uinput; clipboard fallback expected");
    }

    if use_type_mode {
        match open_keyboard() {
            Ok(mut dev) => {
                if let Err(e) = type_text(&mut dev, text) {
                    log::error!("uinput typing failed: {e}; falling back to clipboard");
                    return clipboard_inject(text, false, clipboard_restore, "typing failed");
                }
                return InjectOutcome::Typed;
            }
            Err(e) => {
                log::warn!("uinput unavailable ({e}); using clipboard");
                return clipboard_inject(text, false, clipboard_restore, &e.to_string());
            }
        }
    }

    let via_terminal_combo = terminal;
    clipboard_inject(text, via_terminal_combo, clipboard_restore, "")
}

fn clipboard_inject(
    text: &str,
    terminal_combo: bool,
    clipboard_restore: bool,
    uinput_error: &str,
) -> InjectOutcome {
    let snapshot = if clipboard_restore {
        clipboard::get_text()
    } else {
        None
    };

    if let Err(e) = clipboard::set_text(text) {
        // Clipboard failed too — last resort is stdout so at least the
        // terminal shows what was said.
        eprintln!("rwed: clipboard set failed ({e}); transcript:\n{text}");
        notify::notify(
            "rwed",
            &format!("clipboard unavailable ({e}); transcript printed to stderr"),
        );
        return InjectOutcome::ClipboardOnly(e.to_string());
    }

    if !uinput_error.is_empty() {
        notify::notify(
            "rwed",
            &format!("paste blocked: {uinput_error}\nText is on the clipboard — press Ctrl+V to paste manually."),
        );
        return InjectOutcome::ClipboardOnly(uinput_error.to_string());
    }

    let paste_keys: &[Key] = if terminal_combo {
        &[Key::LeftControl, Key::LeftShift, Key::V]
    } else {
        &[Key::LeftControl, Key::V]
    };

    match open_keyboard() {
        Ok(mut dev) => {
            if let Err(e) = click_combo(&mut dev, paste_keys) {
                notify::notify(
                    "rwed",
                    &format!("paste blocked: {e}\nText is on the clipboard — press Ctrl+V to paste manually."),
                );
                restore_later(snapshot, clipboard_restore);
                return InjectOutcome::ClipboardOnly(e.to_string());
            }
            restore_later(snapshot, clipboard_restore);
            InjectOutcome::Pasted {
                via_terminal_combo: terminal_combo,
            }
        }
        Err(e) => {
            notify::notify(
                "rwed",
                &format!("paste blocked: {e}\nText is on the clipboard — press Ctrl+V to paste manually."),
            );
            InjectOutcome::ClipboardOnly(e.to_string())
        }
    }
}

fn restore_later(snapshot: Option<String>, enabled: bool) {
    if !enabled {
        return;
    }
    thread::spawn(move || {
        // Give the focused app time to consume the paste before we
        // clobber the clipboard back.
        thread::sleep(Duration::from_millis(500));
        if let Some(prev) = snapshot {
            if let Err(e) = clipboard::set_text(&prev) {
                log::warn!("clipboard restore failed: {e}");
            }
        }
    });
}
