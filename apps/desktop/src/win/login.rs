//! Whether Windows opened the app as the user logged in. NSH's login item
//! is a value of the current user's `Run` key that names the program
//! alone, so once the user turned 开机时启动 on, the app adds `--login`
//! after it. NSH reads a value with arguments after the program as on,
//! and removes it when the user turns the item off.

use nsh_platform_windows::windows::Win32::System::Registry::{
    HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_DWORD, RRF_RT_REG_SZ, RegGetValueW, RegSetKeyValueW,
};
use nsh_platform_windows::windows::core::HSTRING;

const ARG: &str = "--login";
/// NSH's `Run` key, where the value is named by the app's id.
const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const INTERNET_SETTINGS: &str = r"Software\Microsoft\Windows\CurrentVersion\Internet Settings";
/// The longest command a `Run` value holds, in UTF-16 units.
const MAX_COMMAND: usize = 260;

pub fn at_login() -> bool {
    std::env::args().skip(1).any(|a| a == ARG)
}

/// Adds the mark to the value of `app_id` that NSH wrote, unless it has
/// it, or the command would grow past what the key starts.
pub fn mark(app_id: &str) {
    let Some(command) = read(app_id) else { return };
    if command.split_whitespace().any(|a| a == ARG) {
        return;
    }
    let marked = format!("{command} {ARG}");
    if marked.encode_utf16().count() <= MAX_COMMAND {
        write(app_id, &marked);
    }
}

fn read(name: &str) -> Option<String> {
    let (key, name) = (HSTRING::from(RUN), HSTRING::from(name));
    let mut units = vec![0u16; MAX_COMMAND + 1];
    let mut size = (units.len() * 2) as u32;
    // SAFETY: valid strings, and `units` holds `size` bytes.
    let code = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            &key,
            &name,
            RRF_RT_REG_SZ,
            None,
            Some(units.as_mut_ptr().cast()),
            Some(&mut size),
        )
    };
    // Missing, or longer than a `Run` command can be: none of NSH's.
    if code.is_err() {
        return None;
    }
    units.truncate(size as usize / 2);
    let end = units.iter().position(|&u| u == 0).unwrap_or(units.len());
    String::from_utf16(&units[..end]).ok()
}

/// Reads the current user's WinINet HTTP/HTTPS proxy from the registry when
/// `ProxyEnable` is 1.
pub fn system_proxy() -> Option<String> {
    if read_dword(INTERNET_SETTINGS, "ProxyEnable") != Some(1) {
        return None;
    }
    let raw = read_sz(INTERNET_SETTINGS, "ProxyServer")?;
    parse_proxy_server(&raw)
}

fn read_dword(subkey: &str, name: &str) -> Option<u32> {
    let (key, name) = (HSTRING::from(subkey), HSTRING::from(name));
    let mut val = 0u32;
    let mut size = std::mem::size_of::<u32>() as u32;
    // SAFETY: `val` holds 4 bytes (`size`), matching `RRF_RT_REG_DWORD`.
    let code = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            &key,
            &name,
            RRF_RT_REG_DWORD,
            None,
            Some((&mut val as *mut u32).cast()),
            Some(&mut size),
        )
    };
    code.is_ok().then_some(val)
}

fn read_sz(subkey: &str, name: &str) -> Option<String> {
    let (key, name) = (HSTRING::from(subkey), HSTRING::from(name));
    let mut units = vec![0u16; 1024];
    let mut size = (units.len() * 2) as u32;
    // SAFETY: `units` holds `size` bytes, matching `RRF_RT_REG_SZ`.
    let code = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            &key,
            &name,
            RRF_RT_REG_SZ,
            None,
            Some(units.as_mut_ptr().cast()),
            Some(&mut size),
        )
    };
    if code.is_err() {
        return None;
    }
    units.truncate(size as usize / 2);
    let end = units.iter().position(|&u| u == 0).unwrap_or(units.len());
    String::from_utf16(&units[..end]).ok()
}

fn parse_proxy_server(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if !trimmed.contains('=') {
        return Some(with_http_scheme(trimmed));
    }
    for scheme in ["https=", "http="] {
        for part in trimmed.split(';') {
            if let Some(addr) = part.trim().strip_prefix(scheme) {
                let addr = addr.trim();
                if !addr.is_empty() {
                    return Some(with_http_scheme(addr));
                }
            }
        }
    }
    None
}

fn with_http_scheme(addr: &str) -> String {
    if addr.contains("://") {
        addr.to_owned()
    } else {
        format!("http://{addr}")
    }
}

fn write(name: &str, value: &str) {
    let data: Vec<u16> = value.encode_utf16().chain(Some(0)).collect();
    // SAFETY: valid strings, and `data` with its length in bytes. A write
    // that fails leaves NSH's value, which opens the window at login.
    let _ = unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            &HSTRING::from(RUN),
            &HSTRING::from(name),
            REG_SZ.0,
            Some(data.as_ptr().cast()),
            (data.len() * 2) as u32,
        )
    };
}
