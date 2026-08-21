//! notify-send wrapper. Never fatal: a missing notifier just loses a
//! cosmetic, the session itself is unaffected.

use std::process::{Command, Stdio};

pub fn notify(title: &str, body: &str) {
    let out = Command::new("notify-send")
        .args([title, body])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    if let Err(e) = out {
        eprintln!("rwed: notify-send unavailable: {e}");
    }
}
