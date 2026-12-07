//! Global shortcuts registered only while the copilot runs.

use std::sync::mpsc;

use agentdictate_core::{
    CopilotShortcutConfig, CopilotShortcutKey, CopilotShortcutModifiers, CopilotShortcuts,
    ParsedCopilotShortcut, parse_copilot_shortcut,
};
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
#[derive(Clone, Debug, PartialEq, Eq)]
enum ShortcutOverride {
    Default,
    Disabled,
    Custom {
        modifiers: HOT_KEY_MODIFIERS,
        key: Key,
        glyph: String,
    },
}

fn win32_modifiers(mods: CopilotShortcutModifiers) -> HOT_KEY_MODIFIERS {
    let mut flags: HOT_KEY_MODIFIERS = 0;
    if mods.win {
        flags |= MOD_WIN;
    }
    if mods.ctrl {
        flags |= MOD_CONTROL;
    }
    if mods.alt {
        flags |= MOD_ALT;
    }
    if mods.shift {
        flags |= MOD_SHIFT;
    }
    flags
}

fn win32_key(key: CopilotShortcutKey) -> Key {
    match key {
        CopilotShortcutKey::Enter => Key::Fixed(VK_RETURN),
        CopilotShortcutKey::Backspace => Key::Fixed(VK_BACK),
        CopilotShortcutKey::Space => Key::Fixed(VK_SPACE),
        CopilotShortcutKey::Tab => Key::Fixed(VK_TAB),
        CopilotShortcutKey::Escape => Key::Fixed(VK_ESCAPE),
        CopilotShortcutKey::Backslash => Key::Backslash,
        CopilotShortcutKey::Function(n) => Key::Fixed(VK_F1 + u16::from(n - 1)),
        CopilotShortcutKey::Letter(b) | CopilotShortcutKey::Digit(b) => Key::Fixed(u16::from(b)),
    }
}

/// Parses a configured copilot shortcut such as `"Ctrl+Alt+Enter"` or `"off"`.
/// Blank strings keep the built-in default; invalid or unsafe strings also fall
/// back to default after logging a warning so a manual JSON edit never leaves
/// the user stuck or breaks typing/system shortcuts.
fn parse_shortcut_override(raw: &str) -> ShortcutOverride {
    match parse_copilot_shortcut(raw) {
        Ok(ParsedCopilotShortcut::Default) => ShortcutOverride::Default,
        Ok(ParsedCopilotShortcut::Disabled) => ShortcutOverride::Disabled,
        Ok(ParsedCopilotShortcut::Custom(chord)) => ShortcutOverride::Custom {
            modifiers: win32_modifiers(chord.modifiers),
            key: win32_key(chord.key),
            glyph: chord.key.glyph(),
        },
        Err(reason) => {
            tracing::warn!(shortcut = %raw.trim(), %reason, "using default copilot shortcut");
            ShortcutOverride::Default
        }
    }
}

/// Labels for the shortcut actually registered: its modifiers (Win, Ctrl, Alt,
/// Shift — including Shift for `\` on Canadian French or Alt after a conflict)
/// and the key's glyph.
fn key_labels(modifiers: HOT_KEY_MODIFIERS, glyph: &str) -> Vec<String> {
    [
        (MOD_WIN, "Win"),
        (MOD_CONTROL, "Ctrl"),
        (MOD_ALT, "Alt"),
        (MOD_SHIFT, "Shift"),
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

/// Returns whether `Ctrl+Alt+<key>` (without `Win`) types a printable character
/// via AltGr on `layout` (for example `AltGr+2` = `@` on Canadian French),
/// which a global `RegisterHotKey` would otherwise hijack across every app.
fn collides_with_altgr_typing(modifiers: HOT_KEY_MODIFIERS, key: VIRTUAL_KEY, layout: HKL) -> bool {
    if (modifiers & (MOD_CONTROL | MOD_ALT)) != (MOD_CONTROL | MOD_ALT)
        || (modifiers & MOD_WIN) != 0
    {
        return false;
    }
    let mut state = [0u8; 256];
    state[VK_CONTROL as usize] = 0x80;
    state[VK_MENU as usize] = 0x80;
    if (modifiers & MOD_SHIFT) != 0 {
        state[VK_SHIFT as usize] = 0x80;
    }
    let mut buffer = [0u16; 8];
    // Flag bit 2 (`0x0004`, `TOUNICODE_NO_STATE_CHANGE` on Win10 1607+) avoids
    // mutating dead-key state while probing.
    let written = unsafe {
        let scan = MapVirtualKeyExW(u32::from(key), MAPVK_VK_TO_VSC, layout);
        ToUnicodeEx(
            u32::from(key),
            scan,
            state.as_ptr(),
            buffer.as_mut_ptr(),
            buffer.len() as i32,
            0x0004,
            layout,
        )
    };
    if written < 0 {
        // Dead key produced by AltGr (e.g. accent): still blocks typing.
        return true;
    }
    if written > 0 {
        return buffer[..written as usize]
            .iter()
            .any(|&unit| unit >= 0x20 && unit != 0x7F);
    }
    false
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
            // Any action bound to `\`, re-registered when the keyboard layout changes.
            let mut backslash_bindings: Vec<(i32, HOT_KEY_MODIFIERS)> = Vec::new();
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
            let mut needs_default: Vec<(i32, &[Candidate])> = Vec::new();
            // Pass 1: register every user-configured custom chord first so a
            // default fallback for another action can never steal it.
            for (id, override_spec, defaults) in specs {
                match override_spec {
                    ShortcutOverride::Disabled => continue,
                    ShortcutOverride::Custom {
                        modifiers,
                        key,
                        glyph,
                    } => {
                        let resolved = resolve(modifiers, key, layout);
                        if collides_with_altgr_typing(resolved.0, resolved.1, layout) {
                            tracing::warn!(
                                id,
                                "configured Ctrl+Alt shortcut collides with AltGr typing on this keyboard layout; using built-in defaults"
                            );
                            needs_default.push((id, defaults));
                        } else if register(id, resolved) {
                            if key == Key::Backslash {
                                backslash_bindings.push((id, modifiers));
                            }
                            let labels = key_labels(resolved.0, &glyph);
                            match id {
                                1 => shortcuts.assist = labels,
                                TOGGLE_ID => shortcuts.toggle = labels,
                                CATCH_UP_ID => shortcuts.catch_up = labels,
                                _ => shortcuts.ask = labels,
                            }
                        } else {
                            tracing::warn!(
                                id,
                                "configured copilot shortcut is already in use; trying built-in defaults"
                            );
                            needs_default.push((id, defaults));
                        }
                    }
                    ShortcutOverride::Default => needs_default.push((id, defaults)),
                }
            }
            // Pass 2: register defaults and fallbacks for remaining actions.
            for (id, defaults) in needs_default {
                for candidate in defaults {
                    let resolved = resolve(candidate.modifiers, candidate.key, layout);
                    if register(id, resolved) {
                        if candidate.key == Key::Backslash {
                            backslash_bindings.push((id, candidate.modifiers));
                        }
                        let glyph = candidate.labels.last().copied().unwrap_or_default();
                        let labels = key_labels(resolved.0, glyph);
                        match id {
                            1 => shortcuts.assist = labels,
                            TOGGLE_ID => shortcuts.toggle = labels,
                            CATCH_UP_ID => shortcuts.catch_up = labels,
                            _ => shortcuts.ask = labels,
                        }
                        break;
                    }
                    tracing::warn!(
                        id,
                        "copilot shortcut is already in use; trying fallback"
                    );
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
                        let previous_layout = layout;
                        layout = current;
                        for &(id, modifiers) in &backslash_bindings {
                            let before = resolve(modifiers, Key::Backslash, previous_layout);
                            let after = resolve(modifiers, Key::Backslash, current);
                            if before == after {
                                continue;
                            }
                            UnregisterHotKey(std::ptr::null_mut(), id);
                            if register(id, after) {
                                tracing::info!(
                                    id,
                                    key = after.1,
                                    "backslash shortcut follows the new keyboard layout"
                                );
                            } else if !register(id, before) {
                                tracing::warn!(
                                    id,
                                    "backslash shortcut could not be re-registered"
                                );
                            }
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
        assert_eq!(key_labels(MOD_WIN | MOD_CONTROL, "K"), ["Win", "Ctrl", "K"]);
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
                glyph: "\u{21b5}".to_owned(),
            }
        );
        assert_eq!(
            parse_shortcut_override("Alt+F9"),
            ShortcutOverride::Custom {
                modifiers: MOD_ALT,
                key: Key::Fixed(VK_F9),
                glyph: "F9".to_owned(),
            }
        );
        assert_eq!(
            parse_shortcut_override("Ctrl+Shift+\\"),
            ShortcutOverride::Custom {
                modifiers: MOD_CONTROL | MOD_SHIFT,
                key: Key::Backslash,
                glyph: "\\".to_owned(),
            }
        );
        // Unmodified, Shift-only, reserved system, or invalid specs fall back safely.
        assert_eq!(parse_shortcut_override("Enter"), ShortcutOverride::Default);
        assert_eq!(
            parse_shortcut_override("Shift+A"),
            ShortcutOverride::Default
        );
        assert_eq!(parse_shortcut_override("Ctrl+C"), ShortcutOverride::Default);
        assert_eq!(parse_shortcut_override("Alt+F4"), ShortcutOverride::Default);
        assert_eq!(
            parse_shortcut_override("Ctrl+UnknownKey"),
            ShortcutOverride::Default
        );
    }
}
