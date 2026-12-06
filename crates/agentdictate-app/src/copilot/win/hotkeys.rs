//! Global shortcuts registered only while the copilot runs.

use std::sync::mpsc;

use agentdictate_core::{CopilotShortcutConfig, CopilotShortcuts};
use windows_sys::Win32::{
    System::Threading::GetCurrentThreadId,
    UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};

use crate::copilot::engine::HotkeyCommand;

struct Candidate {
    modifiers: HOT_KEY_MODIFIERS,
    key: Key,
    labels: &'static [&'static str],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Key {
    Fixed(VIRTUAL_KEY),
    /// Whichever key types `\` on the active keyboard layout.
    Backslash,
}

const ASSIST: [Candidate; 2] = [
    Candidate {
        modifiers: MOD_CONTROL,
        key: Key::Fixed(VK_RETURN),
        labels: &["Ctrl", "\u{21b5}"],
    },
    Candidate {
        modifiers: MOD_CONTROL | MOD_ALT,
        key: Key::Fixed(VK_RETURN),
        labels: &["Ctrl", "Alt", "\u{21b5}"],
    },
];
const TOGGLE: [Candidate; 2] = [
    Candidate {
        modifiers: MOD_CONTROL,
        key: Key::Backslash,
        labels: &["Ctrl", "\\"],
    },
    Candidate {
        modifiers: MOD_CONTROL | MOD_ALT,
        key: Key::Backslash,
        labels: &["Ctrl", "Alt", "\\"],
    },
];
const ASK: [Candidate; 1] = [Candidate {
    modifiers: MOD_CONTROL | MOD_SHIFT,
    key: Key::Fixed(VK_RETURN),
    labels: &["Ctrl", "Shift", "\u{21b5}"],
}];

const CATCH_UP: [Candidate; 2] = [
    Candidate {
        modifiers: MOD_CONTROL | MOD_SHIFT,
        key: Key::Fixed(VK_BACK),
        labels: &["Ctrl", "Shift", "\u{232b}"],
    },
    Candidate {
        modifiers: MOD_CONTROL | MOD_ALT,
        key: Key::Fixed(VK_BACK),
        labels: &["Ctrl", "Alt", "\u{232b}"],
    },
];

const TOGGLE_ID: i32 = 2;
const CATCH_UP_ID: i32 = 4;
/// How often the foreground keyboard layout is checked for changes.
const LAYOUT_POLL_MS: u32 = 500;

/// Reads `VkKeyScanExW` output for `\`: the key, plus Shift when the layout
/// needs it (as on Canadian French keyboards). Layouts that need AltGr, or have
/// no backslash key, keep the US key position, since Ctrl+AltGr would collide
/// with typing the character.
fn backslash_key_from_scan(scan: i16) -> (HOT_KEY_MODIFIERS, VIRTUAL_KEY) {
    if scan == -1 {
        return (0, VK_OEM_5);
    }
    let key = (scan as u16) & 0xff;
    match ((scan as u16) >> 8) & 0xff {
        0 => (0, key),
        1 => (MOD_SHIFT, key),
        _ => (0, VK_OEM_5),
    }
}

/// The keyboard layout of the window the user is typing in.
fn foreground_layout() -> HKL {
    unsafe {
        let thread = GetWindowThreadProcessId(GetForegroundWindow(), std::ptr::null_mut());
        GetKeyboardLayout(thread)
    }
}

fn resolve(
    modifiers: HOT_KEY_MODIFIERS,
    key: Key,
    layout: HKL,
) -> (HOT_KEY_MODIFIERS, VIRTUAL_KEY) {
    match key {
        Key::Fixed(key) => (modifiers, key),
        Key::Backslash => {
            let (shift, key) =
                backslash_key_from_scan(unsafe { VkKeyScanExW(u16::from(b'\\'), layout) });
            (modifiers | shift, key)
        }
    }
}

/// Parsed user override for one global copilot shortcut.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ShortcutOverride {
    Default,
    Disabled,
    Custom {
        modifiers: HOT_KEY_MODIFIERS,
        key: Key,
        glyph: &'static str,
    },
}

fn parse_shortcut_key(token: &str) -> Option<(Key, &'static str)> {
    match token.to_ascii_lowercase().as_str() {
        "enter" | "return" => Some((Key::Fixed(VK_RETURN), "\u{21b5}")),
        "backspace" | "back" => Some((Key::Fixed(VK_BACK), "\u{232b}")),
        "space" => Some((Key::Fixed(VK_SPACE), "Space")),
        "tab" => Some((Key::Fixed(VK_TAB), "Tab")),
        "esc" | "escape" => Some((Key::Fixed(VK_ESCAPE), "Esc")),
        "\\" | "backslash" => Some((Key::Backslash, "\\")),
        "f1" => Some((Key::Fixed(VK_F1), "F1")),
        "f2" => Some((Key::Fixed(VK_F2), "F2")),
        "f3" => Some((Key::Fixed(VK_F3), "F3")),
        "f4" => Some((Key::Fixed(VK_F4), "F4")),
        "f5" => Some((Key::Fixed(VK_F5), "F5")),
        "f6" => Some((Key::Fixed(VK_F6), "F6")),
        "f7" => Some((Key::Fixed(VK_F7), "F7")),
        "f8" => Some((Key::Fixed(VK_F8), "F8")),
        "f9" => Some((Key::Fixed(VK_F9), "F9")),
        "f10" => Some((Key::Fixed(VK_F10), "F10")),
        "f11" => Some((Key::Fixed(VK_F11), "F11")),
        "f12" => Some((Key::Fixed(VK_F12), "F12")),
        letter if letter.len() == 1 => {
            let byte = letter.as_bytes()[0];
            if byte.is_ascii_lowercase() {
                const LETTERS: [&str; 26] = [
                    "A", "B", "C", "D", "E", "F", "G", "H", "I", "J", "K", "L", "M", "N", "O", "P",
                    "Q", "R", "S", "T", "U", "V", "W", "X", "Y", "Z",
                ];
                let idx = (byte - b'a') as usize;
                Some((Key::Fixed(u16::from(b'A') + idx as u16), LETTERS[idx]))
            } else if byte.is_ascii_digit() {
                const DIGITS: [&str; 10] = ["0", "1", "2", "3", "4", "5", "6", "7", "8", "9"];
                let idx = (byte - b'0') as usize;
                Some((Key::Fixed(u16::from(b'0') + idx as u16), DIGITS[idx]))
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Parses a configured copilot shortcut such as `"Ctrl+Alt+Enter"` or `"off"`.
/// Blank strings keep the built-in default; unrecognized strings also fall back
/// to default after logging a warning so a typo never leaves the user stuck.
fn parse_shortcut_override(raw: &str) -> ShortcutOverride {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return ShortcutOverride::Default;
    }
    if matches!(
        trimmed.to_ascii_lowercase().as_str(),
        "off" | "none" | "disabled"
    ) {
        return ShortcutOverride::Disabled;
    }
    let mut modifiers: HOT_KEY_MODIFIERS = 0;
    let mut key_choice: Option<(Key, &'static str)> = None;
    for part in trimmed.split('+').map(str::trim).filter(|p| !p.is_empty()) {
        match part.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => modifiers |= MOD_CONTROL,
            "alt" => modifiers |= MOD_ALT,
            "shift" => modifiers |= MOD_SHIFT,
            "win" | "meta" | "super" => modifiers |= MOD_WIN,
            _ => {
                if key_choice.is_some() {
                    tracing::warn!(shortcut = %trimmed, "invalid copilot shortcut; using default");
                    return ShortcutOverride::Default;
                }
                let Some(parsed) = parse_shortcut_key(part) else {
                    tracing::warn!(shortcut = %trimmed, "unknown copilot shortcut key; using default");
                    return ShortcutOverride::Default;
                };
                key_choice = Some(parsed);
            }
        }
    }
    match key_choice {
        Some((key, glyph)) if modifiers != 0 => ShortcutOverride::Custom {
            modifiers,
            key,
            glyph,
        },
        _ => {
            tracing::warn!(shortcut = %trimmed, "copilot shortcut needs a modifier and key; using default");
            ShortcutOverride::Default
        }
    }
}

/// Labels for the shortcut actually registered: its modifiers, which can
/// include Shift for the backslash key on Canadian French or Alt after a
/// conflict, and the key's glyph.
fn key_labels(modifiers: HOT_KEY_MODIFIERS, glyph: &str) -> Vec<String> {
    [
        (MOD_CONTROL, "Ctrl"),
        (MOD_ALT, "Alt"),
        (MOD_SHIFT, "Shift"),
        (MOD_WIN, "Win"),
    ]
    .iter()
    .filter(|(flag, _)| modifiers & flag != 0)
    .map(|(_, name)| (*name).to_owned())
    .chain(std::iter::once(glyph.to_owned()))
    .collect()
}

fn register(id: i32, (modifiers, key): (HOT_KEY_MODIFIERS, VIRTUAL_KEY)) -> bool {
    unsafe {
        RegisterHotKey(
            std::ptr::null_mut(),
            id,
            modifiers | MOD_NOREPEAT,
            u32::from(key),
        ) != 0
    }
}

/// Owns the hotkey thread; dropping it unregisters every shortcut.
pub(crate) struct CopilotHotkeys {
    thread_id: u32,
}

impl Drop for CopilotHotkeys {
    fn drop(&mut self) {
        unsafe {
            PostThreadMessageW(self.thread_id, WM_QUIT, 0, 0);
        }
    }
}

/// Registers the copilot shortcuts (honoring optional user overrides) and
/// reports which ones are active.
pub(crate) fn start(
    config: CopilotShortcutConfig,
    on_command: impl Fn(HotkeyCommand) + Send + 'static,
) -> Result<(CopilotHotkeys, CopilotShortcuts), String> {
    let (ready, registered) = mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("copilot-hotkeys".into())
        .spawn(move || unsafe {
            let mut message: MSG = std::mem::zeroed();
            PeekMessageW(&mut message, std::ptr::null_mut(), 0, 0, PM_NOREMOVE);
            let mut shortcuts = CopilotShortcuts {
                assist: Vec::new(),
                toggle: Vec::new(),
                ask: Vec::new(),
                catch_up: Vec::new(),
            };
            let mut layout = foreground_layout();
            // The show/hide modifiers in use when bound to `\`, re-registered on layout changes.
            let mut toggle_modifiers = None;
            let specs = [
                (1, parse_shortcut_override(&config.assist), &ASSIST[..]),
                (
                    TOGGLE_ID,
                    parse_shortcut_override(&config.toggle),
                    &TOGGLE[..],
                ),
                (3, parse_shortcut_override(&config.ask), &ASK[..]),
                (
                    CATCH_UP_ID,
                    parse_shortcut_override(&config.catch_up),
                    &CATCH_UP[..],
                ),
            ];
            for (id, override_spec, defaults) in specs {
                let mut record =
                    |labels: Vec<String>, key: Key, modifiers: HOT_KEY_MODIFIERS| match id {
                        1 => shortcuts.assist = labels,
                        TOGGLE_ID => {
                            shortcuts.toggle = labels;
                            if key == Key::Backslash {
                                toggle_modifiers = Some(modifiers);
                            }
                        }
                        CATCH_UP_ID => shortcuts.catch_up = labels,
                        _ => shortcuts.ask = labels,
                    };
                match override_spec {
                    ShortcutOverride::Disabled => continue,
                    ShortcutOverride::Custom {
                        modifiers,
                        key,
                        glyph,
                    } => {
                        let resolved = resolve(modifiers, key, layout);
                        if register(id, resolved) {
                            record(key_labels(resolved.0, glyph), key, modifiers);
                        } else {
                            tracing::warn!(id, "configured copilot shortcut is already in use");
                        }
                    }
                    ShortcutOverride::Default => {
                        for candidate in defaults {
                            let resolved = resolve(candidate.modifiers, candidate.key, layout);
                            if register(id, resolved) {
                                let glyph = candidate.labels.last().copied().unwrap_or_default();
                                record(
                                    key_labels(resolved.0, glyph),
                                    candidate.key,
                                    candidate.modifiers,
                                );
                                break;
                            }
                            tracing::warn!(
                                id,
                                "copilot shortcut is already in use; trying fallback"
                            );
                        }
                    }
                }
            }
            let _ = ready.send((GetCurrentThreadId(), shortcuts));
            let timer = SetTimer(std::ptr::null_mut(), 0, LAYOUT_POLL_MS, None);
            while GetMessageW(&mut message, std::ptr::null_mut(), 0, 0) > 0 {
                match message.message {
                    WM_HOTKEY => match message.wParam {
                        1 => on_command(HotkeyCommand::Assist),
                        2 => on_command(HotkeyCommand::Toggle),
                        3 => on_command(HotkeyCommand::Ask),
                        4 => on_command(HotkeyCommand::CatchUp),
                        _ => {}
                    },
                    WM_TIMER => {
                        let current = foreground_layout();
                        if current == layout || current.is_null() {
                            continue;
                        }
                        let Some(modifiers) = toggle_modifiers else {
                            continue;
                        };
                        let before = resolve(modifiers, Key::Backslash, layout);
                        let after = resolve(modifiers, Key::Backslash, current);
                        layout = current;
                        if before == after {
                            continue;
                        }
                        UnregisterHotKey(std::ptr::null_mut(), TOGGLE_ID);
                        if register(TOGGLE_ID, after) {
                            tracing::info!(
                                key = after.1,
                                "show/hide follows the new keyboard layout"
                            );
                        } else if !register(TOGGLE_ID, before) {
                            tracing::warn!("show/hide shortcut could not be re-registered");
                        }
                    }
                    _ => {}
                }
            }
            if timer != 0 {
                KillTimer(std::ptr::null_mut(), timer);
            }
            for id in 1..=CATCH_UP_ID {
                UnregisterHotKey(std::ptr::null_mut(), id);
            }
        })
        .map_err(|error| error.to_string())?;
    let (thread_id, shortcuts) = registered
        .recv()
        .map_err(|_| "copilot shortcuts could not start".to_owned())?;
    Ok((CopilotHotkeys { thread_id }, shortcuts))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_name_the_registered_modifiers() {
        assert_eq!(
            key_labels(MOD_CONTROL | MOD_SHIFT, "\\"),
            ["Ctrl", "Shift", "\\"]
        );
        assert_eq!(
            key_labels(MOD_CONTROL | MOD_ALT | MOD_NOREPEAT, "\u{21b5}"),
            ["Ctrl", "Alt", "\u{21b5}"]
        );
    }

    #[test]
    fn backslash_follows_the_layout_key_and_its_shift() {
        // US: the OEM_5 key, unshifted.
        assert_eq!(backslash_key_from_scan(0x00dc), (0, VK_OEM_5));
        // Canadian French: Shift plus the key left of 1.
        assert_eq!(backslash_key_from_scan(0x01de), (MOD_SHIFT, VK_OEM_7));
        // AltGr layouts (German) and missing keys keep the US position.
        assert_eq!(backslash_key_from_scan(0x06db), (0, VK_OEM_5));
        assert_eq!(backslash_key_from_scan(-1), (0, VK_OEM_5));
    }

    #[test]
    fn shortcut_overrides_parse_custom_chords_disabled_and_fallback() {
        assert_eq!(parse_shortcut_override(""), ShortcutOverride::Default);
        assert_eq!(parse_shortcut_override("   "), ShortcutOverride::Default);
        assert_eq!(parse_shortcut_override("off"), ShortcutOverride::Disabled);
        assert_eq!(parse_shortcut_override("NONE"), ShortcutOverride::Disabled);
        assert_eq!(
            parse_shortcut_override("Ctrl+Alt+Enter"),
            ShortcutOverride::Custom {
                modifiers: MOD_CONTROL | MOD_ALT,
                key: Key::Fixed(VK_RETURN),
                glyph: "\u{21b5}",
            }
        );
        assert_eq!(
            parse_shortcut_override("Alt+F9"),
            ShortcutOverride::Custom {
                modifiers: MOD_ALT,
                key: Key::Fixed(VK_F9),
                glyph: "F9",
            }
        );
        assert_eq!(
            parse_shortcut_override("Ctrl+Shift+\\"),
            ShortcutOverride::Custom {
                modifiers: MOD_CONTROL | MOD_SHIFT,
                key: Key::Backslash,
                glyph: "\\",
            }
        );
        // Unmodified or invalid specs fall back safely to built-in defaults.
        assert_eq!(parse_shortcut_override("Enter"), ShortcutOverride::Default);
        assert_eq!(
            parse_shortcut_override("Ctrl+UnknownKey"),
            ShortcutOverride::Default
        );
    }
}
