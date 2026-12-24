//! Windows desktop runtime and shared PowerShell script builders.
//!
//! Capture and input synthesis are driven through `powershell.exe` with
//! `System.Drawing` / `user32.dll` so no native Windows SDK is required at
//! build time. The script builders and key map are compiled on every OS so
//! their escaping and command generation can be unit-tested cross-platform;
//! the [`WindowsRuntime`] itself is only compiled on Windows.

#[cfg(target_os = "windows")]
use std::sync::Mutex;
#[cfg(target_os = "windows")]
use std::sync::PoisonError;
#[cfg(target_os = "windows")]
use std::time::Instant;

#[cfg(target_os = "windows")]
use async_trait::async_trait;

#[cfg(target_os = "windows")]
use crate::runtime::now_ms;
use crate::runtime::{validate_open_app, validate_open_url};
#[cfg(target_os = "windows")]
use crate::types::{
    ActionReceipt, CursorSample, FrameObservation, PermissionStatus, SessionId, runtime_err,
};
use crate::types::{ComputerAction, ComputerError, Result};

/// PowerShell launch flags used for every generated script: no profile, no
/// window, bypass the local execution policy and run a single `-Command`.
#[cfg(target_os = "windows")]
const PS_PREFIX: &[&str] = &[
    "-NoProfile",
    "-NonInteractive",
    "-WindowStyle",
    "Hidden",
    "-ExecutionPolicy",
    "Bypass",
    "-Command",
];

// ---------------------------------------------------------------------------
// Cross-platform helpers
// ---------------------------------------------------------------------------

/// Maps a key name to its Windows virtual-key code (`VK_*`).
///
/// Accepts the same aliases as the macOS runtime (`cmd`, `ctrl`, `alt`,
/// `escape`, `pageup`, …), named navigation/function keys and single ASCII
/// characters (letters, digits, punctuation and whitespace).
pub fn windows_vk_code(key: &str) -> Option<u16> {
    let lower = key.trim().to_ascii_lowercase();
    let named = match lower.as_str() {
        "cmd" | "command" | "super" | "meta" | "win" | "windows" => Some(0x5B),
        "ctrl" | "control" => Some(0x11),
        "alt" | "opt" | "option" => Some(0x12),
        "shift" => Some(0x10),
        "return" | "enter" => Some(0x0D),
        "tab" => Some(0x09),
        "space" => Some(0x20),
        "backspace" | "delete" => Some(0x08),
        "escape" | "esc" => Some(0x1B),
        "left" => Some(0x25),
        "up" => Some(0x26),
        "right" => Some(0x27),
        "down" => Some(0x28),
        "home" => Some(0x24),
        "end" => Some(0x23),
        "pageup" | "page_up" => Some(0x21),
        "pagedown" | "page_down" => Some(0x22),
        "forwarddelete" | "forward_delete" | "del" => Some(0x2E),
        "insert" => Some(0x2D),
        "capslock" | "caps_lock" => Some(0x14),
        "printscreen" | "print_screen" => Some(0x2C),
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
    };
    if named.is_some() {
        return named;
    }
    let bytes = lower.as_bytes();
    if bytes.len() == 1 {
        let byte = bytes[0];
        return match byte {
            b'a'..=b'z' => Some((byte - b'a' + b'A') as u16),
            b'0'..=b'9' => Some(0x30 + u16::from(byte - b'0')),
            _ => None,
        };
    }
    if let Some(rest) = lower.strip_prefix('f')
        && rest.len() == 1
        && rest.as_bytes()[0].is_ascii_digit()
    {
        return Some(0x6F + u16::from(rest.as_bytes()[0] - b'0'));
    }
    None
}

/// Escapes `s` for a PowerShell single-quoted string literal (doubles `'`).
pub fn ps_escape_single_quoted(s: &str) -> String {
    s.replace('\'', "''")
}

/// Builds a PowerShell script that captures the primary screen to `out_path`
/// as a JPEG with its longest edge scaled to at most `max_edge` and the given
/// `quality` (1-100).
pub fn build_capture_script(out_path: &str, max_edge: u32, quality: u8) -> String {
    let out = ps_escape_single_quoted(out_path);
    let edge = max_edge.max(1);
    let quality = quality.clamp(1, 100);
    format!(
        "Add-Type -AssemblyName System.Windows.Forms,System.Drawing\n\
         $b = [System.Windows.Forms.Screen]::PrimaryScreen.Bounds\n\
         $src = New-Object System.Drawing.Bitmap $b.Width, $b.Height\n\
         $g = [System.Drawing.Graphics]::FromImage($src)\n\
         $g.CopyFromScreen($b.Location, [System.Drawing.Point]::Empty, $b.Size)\n\
         $g.Dispose()\n\
         $scale = [Math]::Min(1.0, {edge}.0 / [Math]::Max($b.Width, $b.Height))\n\
         $w = [Math]::Max(1, [int]($b.Width * $scale))\n\
         $h = [Math]::Max(1, [int]($b.Height * $scale))\n\
         $dst = New-Object System.Drawing.Bitmap $w, $h\n\
         $g2 = [System.Drawing.Graphics]::FromImage($dst)\n\
         $g2.InterpolationMode = [System.Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic\n\
         $g2.DrawImage($src, 0, 0, $w, $h)\n\
         $g2.Dispose(); $src.Dispose()\n\
         $codec = [System.Drawing.Imaging.ImageCodecInfo]::GetImageEncoders() | Where-Object {{ $_.MimeType -eq 'image/jpeg' }}\n\
         $params = New-Object System.Drawing.Imaging.EncoderParameters 1\n\
         $params.Param[0] = New-Object System.Drawing.Imaging.EncoderParameter ([System.Drawing.Imaging.Encoder]::Quality), ([long]{quality})\n\
         $dst.Save('{out}', $codec, $params)\n\
         $dst.Dispose()\n\
         [Console]::Out.Write(\"$w $h\")"
    )
}

/// Builds a PowerShell script that synthesizes `action` via `user32.dll`
/// (`SetCursorPos`, `mouse_event`, `keybd_event`, `SendInput`, …).
///
/// Text and key data are embedded as base64 UTF-16LE constants so arbitrary
/// input can never break out of the generated script. `OpenUrl`/`OpenApp` are
/// validated and launched with `Invoke-Item` / `Start-Process` rather than
/// shell-evaluated.
pub fn build_input_script(action: &ComputerAction) -> Result<String> {
    let mut prelude = String::new();
    match action {
        ComputerAction::Move { x, y } => {
            prelude.push_str(&format!("[W]::SetCursorPos({x},{y}) | Out-Null\n"));
        }
        ComputerAction::Click { x, y } => {
            prelude.push_str(&format!(
                "[W]::SetCursorPos({x},{y}) | Out-Null\n[W]::mouse_event(2,0,0,0,0)\n[W]::mouse_event(4,0,0,0,0)\n"
            ));
        }
        ComputerAction::DoubleClick { x, y } => {
            prelude.push_str(&format!(
                "[W]::SetCursorPos({x},{y}) | Out-Null\n[W]::mouse_event(2,0,0,0,0)\n[W]::mouse_event(4,0,0,0,0)\nStart-Sleep -Milliseconds 25\n[W]::mouse_event(2,0,0,0,0)\n[W]::mouse_event(4,0,0,0,0)\n"
            ));
        }
        ComputerAction::RightClick { x, y } => {
            prelude.push_str(&format!(
                "[W]::SetCursorPos({x},{y}) | Out-Null\n[W]::mouse_event(8,0,0,0,0)\n[W]::mouse_event(16,0,0,0,0)\n"
            ));
        }
        ComputerAction::MouseDown { x, y } => {
            prelude.push_str(&format!(
                "[W]::SetCursorPos({x},{y}) | Out-Null\n[W]::mouse_event(2,0,0,0,0)\n"
            ));
        }
        ComputerAction::MouseUp { x, y } => {
            prelude.push_str(&format!(
                "[W]::SetCursorPos({x},{y}) | Out-Null\n[W]::mouse_event(4,0,0,0,0)\n"
            ));
        }
        ComputerAction::Drag { from, to, steps } => {
            let steps = (*steps).max(1);
            let (fx, fy) = *from;
            let (tx, ty) = *to;
            prelude.push_str(&format!(
                "[W]::SetCursorPos({fx},{fy}) | Out-Null\n\
                 [W]::mouse_event(2,0,0,0,0)\n\
                 1..{steps} | ForEach-Object {{ Start-Sleep -Milliseconds 8; [W]::SetCursorPos({fx} + ({tx} - {fx}) * $_ / {steps}, {fy} + ({ty} - {fy}) * $_ / {steps}) | Out-Null }}\n\
                 [W]::mouse_event(4,0,0,0,0)\n"
            ));
        }
        ComputerAction::Scroll { dx, dy } => {
            if *dx == 0 && *dy == 0 {
                return Err(ComputerError::InvalidInput(
                    "`scroll` requires a non-zero `dx` or `dy`".into(),
                ));
            }
            let wheel = dy.saturating_mul(120);
            if wheel != 0 {
                prelude.push_str(&format!(
                    "[W]::mouse_event(0x0800,0,0,{wheel},0) | Out-Null\n"
                ));
            }
            if *dx != 0 {
                let hwheel = dx.saturating_mul(120);
                prelude.push_str(&format!(
                    "[W]::mouse_event(0x1000,0,0,{hwheel},0) | Out-Null\n"
                ));
            }
        }
        ComputerAction::TypeText { text } => {
            if text.is_empty() {
                return Err(ComputerError::InvalidInput(
                    "`type_text` requires non-empty text".into(),
                ));
            }
            let payload = base64_utf16(text);
            prelude.push_str(&format!(
                "[W]::TypeText([Text.Encoding]::Unicode.GetString([Convert]::FromBase64String('{payload}')))\n"
            ));
        }
        ComputerAction::KeyCombo { keys } => {
            let vks = resolve_keys(keys)?;
            for vk in &vks {
                prelude.push_str(&format!("[W]::keybd_event({vk},0,0,0)\n"));
            }
            for vk in vks.iter().rev() {
                prelude.push_str(&format!("[W]::keybd_event({vk},0,2,0)\n"));
            }
        }
        ComputerAction::KeyDown { key } => {
            let vk = resolve_key(key)?;
            prelude.push_str(&format!("[W]::keybd_event({vk},0,0,0)\n"));
        }
        ComputerAction::KeyUp { key } => {
            let vk = resolve_key(key)?;
            prelude.push_str(&format!("[W]::keybd_event({vk},0,2,0)\n"));
        }
        ComputerAction::KeyChord { keys, hold_ms } => {
            let vks = resolve_keys(keys)?;
            for vk in &vks {
                prelude.push_str(&format!("[W]::keybd_event({vk},0,0,0)\n"));
            }
            prelude.push_str(&format!("Start-Sleep -Milliseconds {hold_ms}\n"));
            for vk in vks.iter().rev() {
                prelude.push_str(&format!("[W]::keybd_event({vk},0,2,0)\n"));
            }
        }
        ComputerAction::OpenUrl { url } => {
            validate_open_url(url)?;
            let target = ps_escape_single_quoted(url.trim());
            prelude.push_str(&format!("Start-Process '{target}'\n"));
        }
        ComputerAction::OpenApp { app } => {
            validate_open_app(app)?;
            let target = ps_escape_single_quoted(app.trim());
            prelude.push_str(&format!("Start-Process -FilePath '{target}'\n"));
        }
        ComputerAction::Wait { ms } => {
            prelude.push_str(&format!("Start-Sleep -Milliseconds {ms}\n"));
        }
    }
    Ok(format!(
        "{}\n{}[Console]::Out.Write('ok')",
        win32_prelude(),
        prelude
    ))
}

/// Returns the shared `user32.dll` P/Invoke prelude (`$W` helper type).
fn win32_prelude() -> &'static str {
    r#"$sig = @'
using System;
using System.Runtime.InteropServices;
public static class W {
  [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
  [DllImport("user32.dll")] public static extern bool GetCursorPos(out POINT p);
  [DllImport("user32.dll")] public static extern void mouse_event(uint f, uint dx, uint dy, int data, UIntPtr extra);
  [DllImport("user32.dll")] public static extern void keybd_event(byte vk, byte scan, uint flags, UIntPtr extra);
  [DllImport("user32.dll")] public static extern uint SendInput(uint n, INPUT[] inputs, int size);
  [StructLayout(LayoutKind.Sequential)] public struct POINT { public int X; public int Y; }
  [StructLayout(LayoutKind.Sequential)] public struct INPUT { public uint type; public INPUTUNION u; }
  [StructLayout(LayoutKind.Explicit)] public struct INPUTUNION { [FieldOffset(0)] public MOUSEINPUT mi; [FieldOffset(0)] public KEYBDINPUT ki; }
  [StructLayout(LayoutKind.Sequential)] public struct MOUSEINPUT { public int dx; public int dy; public uint mouseData; public uint dwFlags; public uint time; public UIntPtr dwExtraInfo; }
  [StructLayout(LayoutKind.Sequential)] public struct KEYBDINPUT { public ushort wVk; public ushort wScan; public uint dwFlags; public uint time; public UIntPtr dwExtraInfo; }
  public static void TypeText(string s) {
    foreach (char ch in s) {
      INPUT[] a = new INPUT[2];
      a[0].type = 1; a[0].u.ki.wScan = ch; a[0].u.ki.dwFlags = 4;
      a[1].type = 1; a[1].u.ki.wScan = ch; a[1].u.ki.dwFlags = 6;
      SendInput(2, a, Marshal.SizeOf(typeof(INPUT)));
    }
  }
}
'@
Add-Type -TypeDefinition $sig -Language CSharp
"#
}

/// Base64-encoded UTF-16LE bytes (PowerShell `Text.Encoding.Unicode`).
fn base64_utf16(text: &str) -> String {
    let bytes: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
    base64_encode(&bytes)
}

/// Minimal RFC 4648 base64 encoder (standard alphabet, padded).
fn base64_encode(input: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(ALPHABET[((triple >> 18) & 0x3F) as usize] as char);
        out.push(ALPHABET[((triple >> 12) & 0x3F) as usize] as char);
        out.push(if chunk.len() > 1 {
            ALPHABET[((triple >> 6) & 0x3F) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            ALPHABET[(triple & 0x3F) as usize] as char
        } else {
            '='
        });
    }
    out
}

/// Validates a single key name and resolves it to a virtual-key code.
fn resolve_key(key: &str) -> Result<u8> {
    let trimmed = key.trim();
    if trimmed.is_empty() {
        return Err(ComputerError::InvalidInput(
            "key action requires a non-empty `key`".into(),
        ));
    }
    windows_vk_code(trimmed)
        .map(|vk| vk as u8)
        .ok_or_else(|| ComputerError::InvalidInput(format!("unsupported key `{trimmed}`")))
}

/// Expands `+`-delimited chords (`["ctrl+l"]` → `["ctrl", "l"]`) and resolves
/// every entry, rejecting empty chords and unknown keys.
fn resolve_keys(keys: &[String]) -> Result<Vec<u8>> {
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
    expanded.iter().map(|key| resolve_key(key)).collect()
}

// ---------------------------------------------------------------------------
// Windows runtime
// ---------------------------------------------------------------------------

/// Native Windows desktop runtime reusing PowerShell + `user32.dll`.
///
/// Mirrors [`crate::runtime::MacOsRuntime`]: pointer, keyboard and capture
/// actions run through the cross-platform script builders so the same escaping
/// and validation rules apply on every platform.
#[cfg(target_os = "windows")]
pub struct WindowsRuntime {
    /// Tracks whether a mouse button was pressed for `release_all_buttons`.
    button_down: Mutex<bool>,
    /// Keys currently held down through `KeyDown` / in-progress `KeyChord`.
    held_keys: Mutex<Vec<String>>,
}

#[cfg(target_os = "windows")]
impl WindowsRuntime {
    /// Creates a Windows runtime.
    pub fn new() -> Self {
        Self {
            button_down: Mutex::new(false),
            held_keys: Mutex::new(Vec::new()),
        }
    }

    /// Runs one blocking PowerShell script on the blocking pool.
    async fn run_ps_blocking(script: String) -> Result<String> {
        tokio::task::spawn_blocking(move || run_powershell(&script))
            .await
            .map_err(|error| runtime_err(format!("powershell task failed: {error}")))?
    }

    fn remember_key(&self, key: &str) {
        let mut keys = self
            .held_keys
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if !keys.iter().any(|existing| existing == key) {
            keys.push(key.to_string());
        }
    }

    fn forget_key(&self, key: &str) {
        self.held_keys
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|existing| existing != key);
    }
}

#[cfg(target_os = "windows")]
impl Default for WindowsRuntime {
    fn default() -> Self {
        Self::new()
    }
}

/// Runs a generated script with `powershell.exe` and returns stdout, mapping
/// a non-zero exit / spawn failure to a typed runtime error.
#[cfg(target_os = "windows")]
fn run_powershell(script: &str) -> Result<String> {
    let output = std::process::Command::new("powershell.exe")
        .args(PS_PREFIX)
        .arg(script)
        .output()
        .map_err(|error| runtime_err(format!("failed to run powershell.exe: {error}")))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(runtime_err(format!(
            "powershell.exe failed: {}",
            stderr.trim()
        )));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Parses the `"<width> <height>"` line printed by [`build_capture_script`].
#[cfg(target_os = "windows")]
fn parse_capture_size(stdout: &str) -> Option<(u32, u32)> {
    let mut parts = stdout.trim().split_whitespace();
    let width = parts.next()?.parse().ok()?;
    let height = parts.next()?.parse().ok()?;
    Some((width, height))
}

#[cfg(target_os = "windows")]
#[async_trait]
impl crate::runtime::DesktopRuntime for WindowsRuntime {
    async fn observe(&self, seq: u64) -> Result<FrameObservation> {
        let tmp = std::env::temp_dir().join(format!(
            "zf-cu-frame-{}-{seq}.jpg",
            uuid::Uuid::now_v7().simple()
        ));
        let script = build_capture_script(&tmp.to_string_lossy(), 1280, 70);
        let stdout = Self::run_ps_blocking(script).await?;
        let bytes = tokio::fs::read(&tmp)
            .await
            .map_err(|error| runtime_err(format!("failed to read screenshot: {error}")))?;
        let _ = std::fs::remove_file(&tmp);
        let (width, height) = parse_capture_size(&stdout).unwrap_or((0, 0));
        let button_down = *self
            .button_down
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let timestamp_ms = now_ms();
        Ok(FrameObservation {
            seq,
            timestamp_ms,
            width,
            height,
            png_bytes: bytes,
            cursor: CursorSample {
                x: 0,
                y: 0,
                button_down,
                timestamp_ms,
            },
            fovea_png_bytes: None,
        })
    }

    async fn execute(&self, action: &ComputerAction) -> Result<ActionReceipt> {
        let started = Instant::now();
        if !crate::win32_input::try_execute_native(action)? {
            let script = build_input_script(action)?;
            Self::run_ps_blocking(script).await?;
        }
        match action {
            ComputerAction::MouseDown { .. } => {
                *self
                    .button_down
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner) = true;
            }
            ComputerAction::MouseUp { .. } => {
                *self
                    .button_down
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner) = false;
            }
            ComputerAction::KeyDown { key } => {
                self.remember_key(key.trim());
            }
            ComputerAction::KeyUp { key } => {
                self.forget_key(key.trim());
            }
            _ => {}
        }
        let elapsed_ms = started.elapsed().as_millis() as u64;
        Ok(ActionReceipt {
            session_id: SessionId("windows".into()),
            ok: true,
            detail: format!("{action:?}"),
            delay_ms: 0,
            elapsed_ms,
        })
    }

    async fn release_all_buttons(&self) -> Result<()> {
        {
            let mut down = self
                .button_down
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if !*down {
                return Ok(());
            }
            *down = false;
        }
        Self::run_ps_blocking(build_input_script(&ComputerAction::MouseUp { x: 0, y: 0 })?).await?;
        Ok(())
    }

    async fn release_all_inputs(&self) -> Result<()> {
        self.release_all_buttons().await?;
        let keys: Vec<String> = {
            let mut held = self
                .held_keys
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            std::mem::take(&mut *held)
        };
        for key in keys.into_iter().rev() {
            if let Ok(script) = build_input_script(&ComputerAction::KeyUp { key }) {
                let _ = Self::run_ps_blocking(script).await;
            }
        }
        Ok(())
    }

    async fn permissions(&self) -> PermissionStatus {
        PermissionStatus {
            screen_recording: true,
            accessibility: true,
            probed: false,
        }
    }
}

// ---------------------------------------------------------------------------
// Tests (compiled on every OS)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vk_code_maps_named_and_ascii_keys() {
        assert_eq!(windows_vk_code("Return"), Some(0x0D));
        assert_eq!(windows_vk_code("esc"), Some(0x1B));
        assert_eq!(windows_vk_code("cmd"), Some(0x5B));
        assert_eq!(windows_vk_code("a"), Some(0x41));
        assert_eq!(windows_vk_code("A"), Some(0x41));
        assert_eq!(windows_vk_code("5"), Some(0x35));
        assert_eq!(windows_vk_code("f4"), Some(0x73));
        assert_eq!(windows_vk_code("nope"), None);
        assert_eq!(windows_vk_code(""), None);
    }

    #[test]
    fn ps_escape_doubles_single_quotes() {
        assert_eq!(
            ps_escape_single_quoted("C:\\temp\\shot.jpg"),
            "C:\\temp\\shot.jpg"
        );
        assert_eq!(ps_escape_single_quoted("it's"), "it''s");
        assert_eq!(ps_escape_single_quoted("Rock 'n' roll"), "Rock ''n'' roll");
    }

    #[test]
    fn capture_script_escapes_path_and_clamps_params() {
        let script = build_capture_script("C:\\tmp\\it's.jpg", 1920, 80);
        assert!(script.contains("PrimaryScreen"));
        assert!(script.contains("C:\\tmp\\it''s.jpg"));
        assert!(script.contains("1920.0"));
        assert!(script.contains("[long]80"));
        assert!(script.contains("image/jpeg"));
    }

    #[test]
    fn input_script_handles_pointer_keys_text_and_launch() {
        let click = build_input_script(&ComputerAction::Click { x: 10, y: 20 }).unwrap();
        assert!(click.contains("[W]::SetCursorPos(10,20)"));
        assert!(click.contains("mouse_event(2,"));
        assert!(click.contains("mouse_event(4,"));

        let chord = build_input_script(&ComputerAction::KeyChord {
            keys: vec!["ctrl+c".into()],
            hold_ms: 50,
        })
        .unwrap();
        assert!(chord.contains("keybd_event(17,0,0,0)"));
        assert!(chord.contains("keybd_event(67,0,0,0)"));
        assert!(chord.contains("Start-Sleep -Milliseconds 50"));

        let typed = build_input_script(&ComputerAction::TypeText { text: "hi".into() }).unwrap();
        let encoded = base64_utf16("hi");
        assert!(typed.contains(&encoded));
        assert_eq!(encoded, "aABpAA==");

        let url = build_input_script(&ComputerAction::OpenUrl {
            url: "https://example.com/a'b".into(),
        })
        .unwrap();
        assert!(url.contains("Start-Process 'https://example.com/a''b'"));

        assert!(
            build_input_script(&ComputerAction::OpenUrl {
                url: "file:///etc/passwd".into()
            })
            .is_err()
        );
        assert!(build_input_script(&ComputerAction::Scroll { dx: 0, dy: 0 }).is_err());
        assert!(
            build_input_script(&ComputerAction::Scroll { dx: 0, dy: 2 })
                .unwrap()
                .contains("mouse_event(0x0800,0,0,240,0)")
        );
    }
}
