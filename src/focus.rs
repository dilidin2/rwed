//! Focused-window detection behind a small compositor abstraction.
//!
//! Two backends, chosen by the environment (see [`backend`]):
//! - **sway** (legacy): `swaymsg -t get_tree`, walk the tree for the
//!   focused con. Kept byte-identical to the original implementation.
//! - **niri**: `niri msg -j focused-window`, read `.app_id`.
//!
//! Both return the app_id (Wayland class / X11 WM_CLASS) of the focused
//! window.

use serde_json::Value;
use std::process::{Command, Stdio};

/// Which compositor backend is active: `"sway"` or `"niri"`.
///
/// Detected from the environment: `$NIRI_SOCKET` set → `"niri"`,
/// otherwise `"sway"` (the legacy default, so sway sessions behave
/// exactly as before, even with `$SWAYSOCK` unset).
pub fn backend() -> &'static str {
    let niri = std::env::var_os("NIRI_SOCKET").is_some_and(|s| !s.is_empty());
    backend_from(niri)
}

/// Selection rule: niri when `$NIRI_SOCKET` names a socket, sway
/// otherwise (legacy default; keeps sway sessions untouched).
fn backend_from(niri_socket_set: bool) -> &'static str {
    if niri_socket_set {
        "niri"
    } else {
        "sway"
    }
}

/// Class/app_id of the focused window, if any.
pub fn focused_class() -> Option<String> {
    match backend() {
        "niri" => niri_focused_app_id(),
        _ => sway_focused_class(),
    }
}

/// app_id of the window focused in the running niri instance.
///
/// `niri msg -j focused-window` exits non-zero when no window has
/// focus, so a failed or empty query maps to None, same as sway.
fn niri_focused_app_id() -> Option<String> {
    let out = Command::new("niri")
        .args(["msg", "-j", "focused-window"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let win: Value = serde_json::from_slice(&out.stdout).ok()?;
    focused_app_id(&win)
}

/// Pull `app_id` out of `niri msg -j focused-window` JSON. XWayland
/// windows may carry `app_id: null`; they have no class we can use.
fn focused_app_id(win: &Value) -> Option<String> {
    win.get("app_id")
        .and_then(Value::as_str)
        .map(str::to_string)
}

/// Sway backend: walk `swaymsg -t get_tree` for the focused con.
fn sway_focused_class() -> Option<String> {
    let out = Command::new("swaymsg")
        .args(["-t", "get_tree"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let tree: Value = serde_json::from_slice(&out.stdout).ok()?;
    find_focused_window(&tree)
}

fn find_focused_window(node: &Value) -> Option<String> {
    // Depth-first; take the focused *window* node.
    // Real windows are leaf "con"/"floating_con" nodes carrying an
    // identity: `app_id` (Wayland) or `window_properties.class` (X11).
    // Layout containers (split/tabs) are also "con" but have neither.
    // Sway marks the focused leaf (and its ancestors) focused=true; a
    // later match in the traversal overwrites an earlier one, so the
    // deepest focused window wins.
    let mut best: Option<String> = None;
    walk(node, &mut best);
    best
}

fn walk(node: &Value, best: &mut Option<String>) {
    let ty = node.get("type").and_then(|t| t.as_str()).unwrap_or("");
    let is_container = ty == "con" || ty == "floating_con";

    let app_id = node.get("app_id").and_then(|v| v.as_str());
    let x11_class = node
        .get("window_properties")
        .and_then(|w| w.get("class"))
        .and_then(|v| v.as_str());
    let identity = app_id.or(x11_class);

    if is_container
        && identity.is_some()
        && node
            .get("focused")
            .and_then(|f| f.as_bool())
            .unwrap_or(false)
    {
        *best = identity.map(|s| s.to_string());
    }
    if let Some(children) = node.get("nodes").and_then(|n| n.as_array()) {
        for child in children {
            walk(child, best);
        }
    }
    if let Some(children) = node.get("floating_nodes").and_then(|n| n.as_array()) {
        for child in children {
            walk(child, best);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn niri_wins_when_socket_set_sway_is_default() {
        assert_eq!(backend_from(true), "niri");
        assert_eq!(backend_from(false), "sway");
    }

    #[test]
    fn parses_niri_focused_window_json() {
        let win: Value = serde_json::from_str(
            r#"{"id":32,"title":"t","app_id":"com.mitchellh.ghostty","pid":1,"is_focused":true}"#,
        )
        .unwrap();
        assert_eq!(
            focused_app_id(&win).as_deref(),
            Some("com.mitchellh.ghostty")
        );
    }

    #[test]
    fn niri_window_without_app_id_is_none() {
        let win: Value = serde_json::from_str(r#"{"id":7,"app_id":null}"#).unwrap();
        assert_eq!(focused_app_id(&win), None);
    }

    #[test]
    fn finds_nested_focused_window() {
        let tree: Value = serde_json::from_str(
            r#"{
                "type": "root",
                "focused": true,
                "nodes": [{
                    "type": "workspace", "focused": true,
                    "nodes": [{
                        "type": "con", "focused": true, "layout": "splitv",
                        "nodes": [{
                            "type": "con", "app_id": "foot", "focused": true
                        }]
                    }]
                }],
                "floating_nodes": [{
                    "type": "con", "focused": false,
                    "nodes": [{ "type": "con", "app_id": "firefox-esr", "focused": false }]
                }]
            }"#,
        )
        .unwrap();
        assert_eq!(find_focused_window(&tree).as_deref(), Some("foot"));
    }

    #[test]
    fn finds_focused_x11_window_via_window_properties() {
        // X11/XWayland windows carry no `app_id`; the class lives nested
        // under `window_properties`.
        let tree: Value = serde_json::from_str(
            r#"{
                "type": "root", "focused": true,
                "nodes": [{
                    "type": "workspace", "focused": true,
                    "nodes": [{
                        "type": "con", "focused": true,
                        "nodes": [{
                            "type": "con", "focused": true,
                            "window_properties": { "class": "XTerm", "instance": "xterm" }
                        }]
                    }]
                }]
            }"#,
        )
        .unwrap();
        assert_eq!(find_focused_window(&tree).as_deref(), Some("XTerm"));
    }

    #[test]
    fn no_focused_window_returns_none() {
        let tree: Value = serde_json::from_str(
            r#"{"type":"root","nodes":[{"type":"workspace","nodes":[{"type":"con","app_id":"foot","focused":false}]}]}"#,
        )
        .unwrap();
        assert_eq!(find_focused_window(&tree), None);
    }
}
