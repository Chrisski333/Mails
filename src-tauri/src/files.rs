//! Small helpers for files: safe names, file information, pictures.

use base64::Engine;
use serde_json::{Value, json};
use std::path::Path;
use tauri::{AppHandle, Manager};

/// Longest file name written (keeps paths short enough for Windows).
const MAX_NAME: usize = 180;

/// A file name that is safe on every system: only the last part of a path
/// (whatever separator the sender used), no characters Windows forbids,
/// no reserved device names (CON, NUL, …), no trailing dots or spaces.
pub fn safe_file_name(name: &str) -> String {
    safe_file_name_or(name, "attachment")
}

/// Like [`safe_file_name`] with an own fallback for empty names.
pub fn safe_file_name_or(name: &str, fallback: &str) -> String {
    let last = name.rsplit(['/', '\\']).next().unwrap_or_default();
    let mut base: String = last
        .chars()
        .map(|c| if "<>:\"/\\|?*".contains(c) || (c as u32) < 0x20 || c == '\u{7f}' { '_' } else { c })
        .collect();
    base = base.trim_end_matches(['.', ' ']).trim().to_string();
    if base.is_empty() {
        return fallback.to_string();
    }
    let stem = base.split('.').next().unwrap_or_default().to_ascii_lowercase();
    let reserved = ["con", "prn", "aux", "nul"].contains(&stem.as_str())
        || ((stem.starts_with("com") || stem.starts_with("lpt")) && stem.len() == 4 && stem.as_bytes()[3].is_ascii_digit());
    if reserved {
        base = format!("_{base}");
    }
    if base.chars().count() > MAX_NAME {
        // Shorten, but keep a short extension so the file still opens.
        let ext = base
            .rfind('.')
            .map(|i| &base[i..])
            .filter(|e| e.chars().count() <= 11 && e.len() > 1)
            .unwrap_or("")
            .to_string();
        let keep = MAX_NAME - ext.chars().count();
        base = base.chars().take(keep).collect::<String>() + &ext;
    }
    base
}

/// A name not yet in `taken` ("a.pdf", "a (2).pdf", …); it is added there.
pub fn free_name(name: &str, taken: &mut std::collections::HashSet<String>) -> String {
    let lower = |s: &str| s.to_lowercase();
    if taken.insert(lower(name)) {
        return name.to_string();
    }
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    };
    for n in 2.. {
        let candidate = format!("{stem} ({n}){ext}");
        if taken.insert(lower(&candidate)) {
            return candidate;
        }
    }
    unreachable!()
}

/// {path, name, size} of a file the user chose or dropped (remembered as
/// allowed for later requests), None when it is no regular file.
pub fn info(app: &AppHandle, path: &Path) -> Option<Value> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    app.state::<crate::state::App>().allow_path(path);
    Some(json!({
        "path": path.to_string_lossy(),
        "name": path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
        "size": meta.len()
    }))
}

/// Picture types the composer accepts (extension → MIME type).
pub const IMAGE_EXTENSIONS: [&str; 6] = ["png", "jpg", "jpeg", "gif", "webp", "bmp"];
/// Largest picture placed into the text of a message.
pub const MAX_IMAGE_BYTES: u64 = 10 * 1024 * 1024;

/// MIME type of a picture by its extension.
pub fn image_type(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_string_lossy().to_ascii_lowercase();
    Some(match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        _ => return None,
    })
}

/// {name, size, url} of a picture with a data: URL, None when it is no
/// known picture type or too large.
pub fn image_data_url(path: &Path) -> Option<Value> {
    let kind = image_type(path)?;
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_IMAGE_BYTES {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    Some(json!({
        "name": path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
        "size": bytes.len(),
        "url": format!("data:{kind};base64,{}", base64::engine::general_purpose::STANDARD.encode(&bytes))
    }))
}

/// Mark a saved file as "downloaded from the internet" (Windows: zone
/// identifier; macOS: quarantine attribute), so the system warns before a
/// program in it is run - exactly as for a file from the browser.
pub fn mark_downloaded(path: &Path) {
    #[cfg(target_os = "windows")]
    {
        let mut ads = path.as_os_str().to_owned();
        ads.push(":Zone.Identifier");
        let _ = std::fs::write(ads, "[ZoneTransfer]\r\nZoneId=3\r\n");
    }
    #[cfg(target_os = "macos")]
    {
        let value = format!("0081;{:x};AUTEVICO Bureau Mails;", chrono::Utc::now().timestamp());
        let _ = xattr_set(path, "com.apple.quarantine", value.as_bytes());
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let _ = path;
}

#[cfg(target_os = "macos")]
fn xattr_set(path: &Path, name: &str, value: &[u8]) -> std::io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let p = CString::new(path.as_os_str().as_bytes())?;
    let n = CString::new(name)?;
    unsafe extern "C" {
        fn setxattr(path: *const i8, name: *const i8, value: *const u8, size: usize, position: u32, options: i32) -> i32;
    }
    let r = unsafe { setxattr(p.as_ptr(), n.as_ptr(), value.as_ptr(), value.len(), 0, 0) };
    if r == 0 { Ok(()) } else { Err(std::io::Error::last_os_error()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(safe_file_name("../../etc/passwd"), "passwd");
        assert_eq!(safe_file_name("C:\\x\\a<b>.txt"), "a_b_.txt");
        assert_eq!(safe_file_name("con.txt"), "_con.txt");
        assert_eq!(safe_file_name(".."), "attachment");
        assert_eq!(safe_file_name("COM1"), "_COM1");
        let long = format!("{}.pdf", "x".repeat(300));
        let s = safe_file_name(&long);
        assert_eq!(s.chars().count(), 180);
        assert!(s.ends_with(".pdf"));
        let mut taken = std::collections::HashSet::new();
        assert_eq!(free_name("a.pdf", &mut taken), "a.pdf");
        assert_eq!(free_name("A.pdf", &mut taken), "A (2).pdf");
    }
}
