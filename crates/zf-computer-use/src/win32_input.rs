//! In-process Win32 input driver.
//!
//! On Windows, pointer/keyboard actions are synthesized directly through
//! `user32.dll`'s `SetCursorPos` and `SendInput` instead of spawning
//! `powershell.exe` per action. Actions that need a shell launch
//! (`OpenUrl`/`OpenApp`) or a sleep (`Wait`) return `Ok(false)` so
//! [`crate::windows::WindowsRuntime`] falls back to the PowerShell path.
//!
//! The key-name helpers are plain Rust and compile on every target so key
//! normalization and virtual-key mapping are unit-tested on macOS/Linux too.

use crate::types::{ComputerAction, Result};

/// Normalizes a modifier/key name for Windows.
///
/// macOS-style command modifiers (`cmd`, `command`, `super`) map to `ctrl` on
/// Windows. Other names are returned trimmed and lowercased when they match one
/// of those aliases, otherwise the trimmed input is preserved verbatim.
pub fn normalize_windows_key(key: &str) -> &str {
    let trimmed = key.trim();
    if trimmed.eq_ignore_ascii_case("cmd")
        || trimmed.eq_ignore_ascii_case("command")
        || trimmed.eq_ignore_ascii_case("super")
    {
        "ctrl"
    } else {
        trimmed
    }
}

/// Maps a key name to its Win32 virtual-key code (`VK_*`).
///
/// Accepts `a`–`z`, `0`–`9`, named navigation/editing/function keys and the
/// common modifier aliases. Returns `None` for unknown names.
pub fn virtual_key_code(key: &str) -> Option<u16> {
    let normalized = normalize_windows_key(key).to_ascii_lowercase();
    let bytes = normalized.as_bytes();
    if bytes.len() == 1 {
        let byte = bytes[0];
        return match byte {
            b'a'..=b'z' => Some(u16::from(byte - b'a') + 0x41),
            b'0'..=b'9' => Some(u16::from(byte - b'0') + 0x30),
            _ => None,
        };
    }
    match normalized.as_str() {
        "enter" | "return" => Some(0x0D),
        "esc" | "escape" => Some(0x1B),
        "tab" => Some(0x09),
        "space" => Some(0x20),
        "backspace" => Some(0x08),
        "delete" | "del" | "forwarddelete" | "forward_delete" => Some(0x2E),
        "up" => Some(0x26),
        "down" => Some(0x28),
        "left" => Some(0x25),
        "right" => Some(0x27),
        "home" => Some(0x24),
        "end" => Some(0x23),
        "pageup" | "page_up" => Some(0x21),
        "pagedown" | "page_down" => Some(0x22),
        "insert" | "ins" => Some(0x2D),
        "capslock" | "caps_lock" => Some(0x14),
        "printscreen" | "print_screen" => Some(0x2C),
        "ctrl" | "control" => Some(0x11),
        "shift" => Some(0x10),
        "alt" | "opt" | "option" => Some(0x12),
        "win" | "meta" | "windows" => Some(0x5B),
        "f1" => Some(0x70),
        "f2" => Some(0x71),
        "f3" => Some(0x72),
        "f4" => Some(0x73),
        "f5" => Some(0x74),
        "f6" => Some(0x75),
        "f7" => Some(0x76),
        "f8" => Some(0x77),
        "f9" => Some(0x78),
        "f10" => Some(0x79),
        "f11" => Some(0x7A),
        "f12" => Some(0x7B),
        "plus" => Some(0xBB),
        "comma" => Some(0xBC),
        "minus" => Some(0xBD),
        "period" => Some(0xBE),
        "slash" => Some(0xBF),
        "backtick" | "grave" => Some(0xC0),
        "semicolon" => Some(0xBA),
        "quote" => Some(0xDE),
        "leftbracket" => Some(0xDB),
        "backslash" => Some(0xDC),
        "rightbracket" => Some(0xDD),
        _ => None,
    }
}

#[cfg(target_os = "windows")]
mod win32 {
    use std::mem::size_of;
    use std::thread;
    use std::time::Duration;

    use super::{normalize_windows_key, virtual_key_code};
    use crate::types::{ComputerAction, ComputerError, Result, runtime_err};

    const INPUT_MOUSE: u32 = 0;
    const INPUT_KEYBOARD: u32 = 1;

    const MOUSEEVENTF_LEFTDOWN: u32 = 0x0002;
    const MOUSEEVENTF_LEFTUP: u32 = 0x0004;
    const MOUSEEVENTF_RIGHTDOWN: u32 = 0x0008;
    const MOUSEEVENTF_RIGHTUP: u32 = 0x0010;
    const MOUSEEVENTF_WHEEL: u32 = 0x0800;
    const MOUSEEVENTF_HWHEEL: u32 = 0x1000;

    const KEYEVENTF_KEYUP: u32 = 0x0002;
    const KEYEVENTF_UNICODE: u32 = 0x0004;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn SetCursorPos(x: i32, y: i32) -> i32;
        fn SendInput(c_inputs: u32, p_inputs: *const Input, cb_size: i32) -> u32;
    }

    /// `INPUT` for Win64: a 4-byte `type` discriminant followed by a
    /// 32-byte union (8-byte alignment), 40 bytes total.
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Input {
        r#type: u32,
        u: InputUnion,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    union InputUnion {
        mi: MouseInput,
        ki: KeybdInput,
        _pad: [u64; 4],
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct MouseInput {
        dx: i32,
        dy: i32,
        mouse_data: u32,
        dw_flags: u32,
        time: u32,
        dw_extra_info: usize,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct KeybdInput {
        w_vk: u16,
        w_scan: u16,
        dw_flags: u32,
        time: u32,
        dw_extra_info: usize,
    }

    impl Input {
        fn mouse(dx: i32, dy: i32, mouse_data: u32, dw_flags: u32) -> Self {
            Self {
                r#type: INPUT_MOUSE,
                u: InputUnion {
                    mi: MouseInput {
                        dx,
                        dy,
                        mouse_data,
                        dw_flags,
                        time: 0,
                        dw_extra_info: 0,
                    },
                },
            }
        }

        fn keybd(w_vk: u16, w_scan: u16, dw_flags: u32) -> Self {
            Self {
                r#type: INPUT_KEYBOARD,
                u: InputUnion {
                    ki: KeybdInput {
                        w_vk,
                        w_scan,
                        dw_flags,
                        time: 0,
                        dw_extra_info: 0,
                    },
                },
            }
        }
    }

    fn send(inputs: &[Input]) -> Result<()> {
        let count =
            u32::try_from(inputs.len()).map_err(|_| runtime_err("SendInput batch too large"))?;
        let sent = unsafe { SendInput(count, inputs.as_ptr(), size_of::<Input>() as i32) };
        if sent != count {
            return Err(runtime_err(format!(
                "SendInput delivered {sent} of {count} inputs"
            )));
        }
        Ok(())
    }

    fn move_to(x: i32, y: i32) -> Result<()> {
        let ok = unsafe { SetCursorPos(x, y) };
        if ok == 0 {
            return Err(runtime_err(format!("SetCursorPos({x}, {y}) failed")));
        }
        Ok(())
    }

    fn mouse_button(flags: u32, x: i32, y: i32) -> Result<()> {
        move_to(x, y)?;
        send(&[Input::mouse(0, 0, 0, flags)])
    }

    fn mouse_click(x: i32, y: i32, down: u32, up: u32) -> Result<()> {
        move_to(x, y)?;
        send(&[Input::mouse(0, 0, 0, down), Input::mouse(0, 0, 0, up)])
    }

    fn expand_keys(keys: &[String]) -> Result<Vec<u16>> {
        let mut expanded = Vec::new();
        for key in keys {
            let trimmed = key.trim();
            if trimmed.is_empty() {
                continue;
            }
            if trimmed.len() > 1 && trimmed.contains('+') {
                for part in trimmed.split('+') {
                    let part = part.trim();
                    if !part.is_empty() {
                        expanded.push(part.to_string());
                    }
                }
            } else {
                expanded.push(trimmed.to_string());
            }
        }
        if expanded.is_empty() {
            return Err(ComputerError::InvalidInput(
                "`key_chord` requires at least one key".into(),
            ));
        }
        expanded
            .iter()
            .map(|key| {
                let normalized = normalize_windows_key(key);
                virtual_key_code(normalized)
                    .ok_or_else(|| ComputerError::InvalidInput(format!("unsupported key `{key}`")))
            })
            .collect()
    }

    fn single_key(key: &str) -> Result<u16> {
        let normalized = normalize_windows_key(key);
        if normalized.is_empty() {
            return Err(ComputerError::InvalidInput(
                "key action requires a non-empty `key`".into(),
            ));
        }
        virtual_key_code(normalized)
            .ok_or_else(|| ComputerError::InvalidInput(format!("unsupported key `{normalized}`")))
    }

    fn key_down(vk: u16) -> Input {
        Input::keybd(vk, 0, 0)
    }

    fn key_up(vk: u16) -> Input {
        Input::keybd(vk, 0, KEYEVENTF_KEYUP)
    }

    fn execute(action: &ComputerAction) -> Result<bool> {
        match action {
            ComputerAction::Move { x, y } => {
                move_to(*x, *y)?;
            }
            ComputerAction::Click { x, y } => {
                mouse_click(*x, *y, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP)?;
            }
            ComputerAction::DoubleClick { x, y } => {
                mouse_click(*x, *y, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP)?;
                thread::sleep(Duration::from_millis(25));
                mouse_click(*x, *y, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP)?;
            }
            ComputerAction::RightClick { x, y } => {
                mouse_click(*x, *y, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP)?;
            }
            ComputerAction::MouseDown { x, y } => {
                mouse_button(MOUSEEVENTF_LEFTDOWN, *x, *y)?;
            }
            ComputerAction::MouseUp { x, y } => {
                mouse_button(MOUSEEVENTF_LEFTUP, *x, *y)?;
            }
            ComputerAction::Drag { from, to, steps } => {
                let (fx, fy) = *from;
                let (tx, ty) = *to;
                let steps = (*steps).max(1);
                move_to(fx, fy)?;
                send(&[Input::mouse(0, 0, 0, MOUSEEVENTF_LEFTDOWN)])?;
                for step in 1..=steps {
                    let step = step as i64;
                    let total = steps as i64;
                    let x = fx as i64 + (tx as i64 - fx as i64) * step / total;
                    let y = fy as i64 + (ty as i64 - fy as i64) * step / total;
                    thread::sleep(Duration::from_millis(8));
                    move_to(x as i32, y as i32)?;
                }
                send(&[Input::mouse(0, 0, 0, MOUSEEVENTF_LEFTUP)])?;
            }
            ComputerAction::Scroll { dx, dy } => {
                if *dx == 0 && *dy == 0 {
                    return Err(ComputerError::InvalidInput(
                        "`scroll` requires a non-zero `dx` or `dy`".into(),
                    ));
                }
                let wheel = dy.saturating_mul(120);
                if wheel != 0 {
                    send(&[Input::mouse(0, 0, wheel as u32, MOUSEEVENTF_WHEEL)])?;
                }
                if *dx != 0 {
                    let hwheel = dx.saturating_mul(120);
                    send(&[Input::mouse(0, 0, hwheel as u32, MOUSEEVENTF_HWHEEL)])?;
                }
            }
            ComputerAction::TypeText { text } => {
                if text.is_empty() {
                    return Err(ComputerError::InvalidInput(
                        "`type_text` requires non-empty text".into(),
                    ));
                }
                for unit in text.encode_utf16() {
                    let down = Input::keybd(0, unit, KEYEVENTF_UNICODE);
                    let up = Input::keybd(0, unit, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP);
                    send(&[down, up])?;
                }
            }
            ComputerAction::KeyCombo { keys } => {
                let vks = expand_keys(keys)?;
                let downs: Vec<Input> = vks.iter().map(|vk| key_down(*vk)).collect();
                send(&downs)?;
                let ups: Vec<Input> = vks.iter().rev().map(|vk| key_up(*vk)).collect();
                send(&ups)?;
            }
            ComputerAction::KeyDown { key } => {
                send(&[key_down(single_key(key)?)])?;
            }
            ComputerAction::KeyUp { key } => {
                send(&[key_up(single_key(key)?)])?;
            }
            ComputerAction::OpenUrl { .. }
            | ComputerAction::OpenApp { .. }
            | ComputerAction::Wait { .. }
            | ComputerAction::KeyChord { .. } => return Ok(false),
        }
        Ok(true)
    }

    pub fn try_execute(action: &ComputerAction) -> Result<bool> {
        execute(action)
    }
}

/// Executes `action` in-process through Win32 `SendInput` / `SetCursorPos`.
///
/// Returns `Ok(true)` when the action was performed natively. Returns
/// `Ok(false)` for actions that are not handled natively so the caller can
/// fall back to the PowerShell driver. On non-Windows targets this always
/// returns `Ok(false)`.
pub fn try_execute_native(action: &ComputerAction) -> Result<bool> {
    #[cfg(target_os = "windows")]
    {
        win32::try_execute(action)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = action;
        Ok(false)
    }
}

// ---------------------------------------------------------------------------
// Tests (compiled on every OS)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_maps_command_aliases_to_ctrl() {
        assert_eq!(normalize_windows_key("cmd"), "ctrl");
        assert_eq!(normalize_windows_key("CMD"), "ctrl");
        assert_eq!(normalize_windows_key("  command  "), "ctrl");
        assert_eq!(normalize_windows_key("Super"), "ctrl");
        assert_eq!(normalize_windows_key("ctrl"), "ctrl");
        assert_eq!(normalize_windows_key(" shift "), "shift");
        assert_eq!(normalize_windows_key("A"), "A");
    }

    #[test]
    fn virtual_keys_cover_letters_digits_named_and_modifiers() {
        assert_eq!(virtual_key_code("a"), Some(0x41));
        assert_eq!(virtual_key_code("A"), Some(0x41));
        assert_eq!(virtual_key_code("z"), Some(0x5A));
        assert_eq!(virtual_key_code("5"), Some(0x35));
        assert_eq!(virtual_key_code("enter"), Some(0x0D));
        assert_eq!(virtual_key_code("return"), Some(0x0D));
        assert_eq!(virtual_key_code("esc"), Some(0x1B));
        assert_eq!(virtual_key_code("escape"), Some(0x1B));
        assert_eq!(virtual_key_code("tab"), Some(0x09));
        assert_eq!(virtual_key_code("space"), Some(0x20));
        assert_eq!(virtual_key_code("backspace"), Some(0x08));
        assert_eq!(virtual_key_code("delete"), Some(0x2E));
        assert_eq!(virtual_key_code("up"), Some(0x26));
        assert_eq!(virtual_key_code("down"), Some(0x28));
        assert_eq!(virtual_key_code("left"), Some(0x25));
        assert_eq!(virtual_key_code("right"), Some(0x27));
        assert_eq!(virtual_key_code("home"), Some(0x24));
        assert_eq!(virtual_key_code("end"), Some(0x23));
        assert_eq!(virtual_key_code("pageup"), Some(0x21));
        assert_eq!(virtual_key_code("pagedown"), Some(0x22));
        assert_eq!(virtual_key_code("f1"), Some(0x70));
        assert_eq!(virtual_key_code("f12"), Some(0x7B));
        assert_eq!(virtual_key_code("ctrl"), Some(0x11));
        assert_eq!(virtual_key_code("control"), Some(0x11));
        assert_eq!(virtual_key_code("shift"), Some(0x10));
        assert_eq!(virtual_key_code("alt"), Some(0x12));
        assert_eq!(virtual_key_code("win"), Some(0x5B));
        assert_eq!(virtual_key_code("meta"), Some(0x5B));
        // "cmd" normalizes to "ctrl" on Windows.
        assert_eq!(virtual_key_code("cmd"), Some(0x11));
    }

    #[test]
    fn virtual_key_code_rejects_unknown_and_empty() {
        assert_eq!(virtual_key_code("nope"), None);
        assert_eq!(virtual_key_code(""), None);
        assert_eq!(virtual_key_code("   "), None);
        assert_eq!(virtual_key_code("f13"), None);
    }
}
