//! Repro for the "paste never lands" bug: mimics rwed's inject sequence
//! with wl-clipboard-rs (in-process) + uinput Ctrl+Shift+V, with a
//! configurable delay between clipboard-set and keypress, and a
//! configurable lifetime after the keypress (to simulate process exit).
//!
//! usage: paste_race <text> <delay_ms> <alive_after_key_ms>
//! Set alive_after_key_ms to a large value (e.g. 5000) to keep serving.

use wl_clipboard_rs::copy::{MimeType, Options, Source};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let text = args.get(1).cloned().unwrap_or_else(|| "PASTE-RACE".into());
    let delay = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(0);
    let alive = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(0);
    eprintln!("paste_race: text={text:?} delay={delay}ms alive_after={alive}ms");

    // 1) in-process clipboard set, exactly like rwed clipboard::set_text
    let opts = Options::new();
    opts
        .copy(Source::Bytes(text.clone().into_bytes().into()), MimeType::Text)
        .expect("clipboard set");

    // 2) wait the configurable gap
    std::thread::sleep(std::time::Duration::from_millis(delay));

    // 3) uinput Ctrl+Shift+V (same sequence as inject.rs click_combo)
    use uinput::event::keyboard::{Key, Keyboard};
    use uinput::Device;
    let dev = uinput::default()
        .expect("uinput open")
        .name("paste-race")
        .expect("uinput name")
        .event(Keyboard::All)
        .expect("uinput event")
        .create()
        .expect("uinput create");
    // poll mode: wait until Sway actually lists the device (args[4]=="poll")
    if args.get(4).map(|s| s == "poll").unwrap_or(false) {
        let start = std::time::Instant::now();
        loop {
            let out = std::process::Command::new("swaymsg")
                .arg("-t")
                .arg("get_inputs")
                .output()
                .ok();
            if let Some(o) = &out {
                if String::from_utf8_lossy(&o.stdout).contains("paste-race") {
                    eprintln!(
                        "device registered after {} ms",
                        start.elapsed().as_millis()
                    );
                    break;
                }
            }
            if start.elapsed() > std::time::Duration::from_millis(2000) {
                eprintln!("device NOT registered after 2000 ms");
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    } else {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let mut dev = dev;
    for k in [Key::LeftControl, Key::LeftShift, Key::V] {
        dev.press(&k).expect("press");
        dev.synchronize().expect("syn");
    }
    std::thread::sleep(std::time::Duration::from_millis(20));
    for k in [Key::V, Key::LeftShift, Key::LeftControl] {
        dev.release(&k).expect("release");
        dev.synchronize().expect("syn");
    }
    eprintln!("keys sent");

    // 4) stay alive (serving the clipboard) or exit immediately
    if alive > 0 {
        std::thread::sleep(std::time::Duration::from_millis(alive));
        eprintln!("exiting after {alive}ms");
    }
}
