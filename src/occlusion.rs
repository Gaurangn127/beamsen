//! Windows background-pause prevention: Chrome/Edge HKCU policies & Discord shortcut launcher.

use std::env;
use std::fs;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::Storage::FileSystem::WIN32_FIND_DATAW;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    CoUninitialize, IPersistFile, STGM_READ, STGM_READWRITE,
};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_DWORD, REG_OPTION_NON_VOLATILE,
    REG_SZ, RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW,
    RegSetValueExW,
};
use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
use windows::core::{HSTRING, Interface, PCWSTR};

pub const OCCLUSION_FLAGS: &str =
    "--disable-backgrounding-occluded-windows --disable-features=CalculateNativeWinOcclusion";

const OCCLUSION_FLAG_ARGS: [&str; 2] = [
    "--disable-backgrounding-occluded-windows",
    "--disable-features=CalculateNativeWinOcclusion",
];

const CHROME_POLICY_KEY: &str = r"Software\Policies\Google\Chrome";
const EDGE_POLICY_KEY: &str = r"Software\Policies\Microsoft\Edge";
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const POLICY_VALUES: [&str; 2] = ["WindowOcclusionEnabled", "NativeWindowOcclusionEnabled"];
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone, Default)]
pub struct OcclusionStatus {
    pub chrome_policy_active: bool,
    pub edge_policy_active: bool,
    pub discord_exe: Option<PathBuf>,
    pub discord_shortcuts_total: usize,
    pub discord_shortcuts_patched: usize,
}

impl OcclusionStatus {
    pub fn is_fully_configured(&self) -> bool {
        let discord_ok = self.discord_exe.is_none()
            || (self.discord_shortcuts_total > 0
                && self.discord_shortcuts_patched == self.discord_shortcuts_total);
        self.chrome_policy_active && self.edge_policy_active && discord_ok
    }
}

struct ComStaGuard(bool);

impl Drop for ComStaGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

fn init_com_sta() -> ComStaGuard {
    let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    ComStaGuard(hr.is_ok())
}

/// Inspect current Chrome/Edge HKCU policies and Discord shortcut/binary state (read-only).
pub fn inspect_status() -> OcclusionStatus {
    let chrome_policy_active = query_hkcu_dword(CHROME_POLICY_KEY, "WindowOcclusionEnabled") == Some(0);
    let edge_policy_active = query_hkcu_dword(EDGE_POLICY_KEY, "WindowOcclusionEnabled") == Some(0);
    let discord_exe = find_latest_discord_exe();
    let shortcuts = find_discord_shortcuts();
    let _com = init_com_sta();

    let mut patched = 0usize;
    for lnk in &shortcuts {
        if is_shortcut_patched(lnk) {
            patched += 1;
        }
    }

    OcclusionStatus {
        chrome_policy_active,
        edge_policy_active,
        discord_exe,
        discord_shortcuts_total: shortcuts.len(),
        discord_shortcuts_patched: patched,
    }
}

/// Apply Chrome + Edge HKCU policies and patch Discord shortcuts (optionally relaunching Discord).
pub fn prevent_background_pause(relaunch_discord: bool) -> Result<String> {
    enable_browser_policies()?;

    let mut notes = vec!["Chrome & Edge HKCU background occlusion disabled".to_string()];

    if let Some(discord_exe) = find_latest_discord_exe() {
        let count = patch_discord_shortcuts_to(&discord_exe)?;
        notes.push(format!("updated {count} Discord shortcut(s)"));
        if relaunch_discord {
            relaunch_discord_with_flags(&discord_exe)?;
            notes.push("relaunched Discord cleanly".into());
        }
    } else {
        notes.push("Discord install not found (skipped shortcuts)".into());
    }

    Ok(format!("{}.", notes.join("; ")))
}

/// Remove the Chrome & Edge HKCU occlusion policies (`RegDeleteValueW`).
pub fn revert_browser_policies() -> Result<()> {
    for subkey in [CHROME_POLICY_KEY, EDGE_POLICY_KEY] {
        for val_name in POLICY_VALUES {
            let _ = delete_hkcu_value(subkey, val_name);
        }
    }
    Ok(())
}

pub fn enable_browser_policies() -> Result<()> {
    for subkey in [CHROME_POLICY_KEY, EDGE_POLICY_KEY] {
        for val_name in POLICY_VALUES {
            set_hkcu_dword(subkey, val_name, 0)
                .with_context(|| format!("Failed to set HKCU\\{subkey}\\{val_name}"))?;
        }
    }
    Ok(())
}

pub fn find_latest_discord_exe() -> Option<PathBuf> {
    let local_app_data = env::var_os("LOCALAPPDATA")?;
    find_latest_discord_in_dir(&PathBuf::from(local_app_data).join("Discord"))
}

fn find_latest_discord_in_dir(discord_root: &Path) -> Option<PathBuf> {
    let entries = fs::read_dir(discord_root).ok()?;
    let mut candidates: Vec<(String, PathBuf)> = entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            if !name.starts_with("app-") {
                return None;
            }
            let exe = e.path().join("Discord.exe");
            exe.is_file().then_some((name, exe))
        })
        .collect();
    candidates.sort_by(|a, b| compare_app_versions(&b.0, &a.0));
    candidates.into_iter().next().map(|(_, p)| p)
}

fn compare_app_versions(a: &str, b: &str) -> std::cmp::Ordering {
    let parse_parts = |s: &str| -> Vec<u32> {
        s.trim_start_matches("app-")
            .split('.')
            .filter_map(|p| p.parse::<u32>().ok())
            .collect()
    };
    parse_parts(a).cmp(&parse_parts(b)).then_with(|| a.cmp(b))
}

fn patch_discord_shortcuts_to(discord_exe: &Path) -> Result<usize> {
    let exe_str = discord_exe
        .to_str()
        .context("Discord path is not valid UTF-8")?;
    let shortcuts = find_discord_shortcuts();
    let _com = init_com_sta();

    let mut updated = 0usize;
    for path in &shortcuts {
        patch_lnk(path, exe_str, OCCLUSION_FLAGS)
            .with_context(|| format!("Failed to update shortcut {}", path.display()))?;
        updated += 1;
    }

    // Keep Windows Run startup key in sync if user enabled "Open Discord" on boot.
    if query_hkcu_string(RUN_KEY, "Discord").is_some() {
        let cmd = format!("\"{exe_str}\" {OCCLUSION_FLAGS}");
        set_hkcu_string(RUN_KEY, "Discord", &cmd)?;
    }

    Ok(updated)
}

pub fn relaunch_discord_with_flags(discord_exe: &Path) -> Result<()> {
    let _ = Command::new("taskkill")
        .args(["/F", "/IM", "Discord.exe"])
        .creation_flags(CREATE_NO_WINDOW)
        .status();

    Command::new(discord_exe)
        .args(OCCLUSION_FLAG_ARGS)
        .spawn()
        .with_context(|| format!("Failed to launch {}", discord_exe.display()))?;
    Ok(())
}

fn find_discord_shortcuts() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(appdata) = env::var_os("APPDATA") {
        let base = PathBuf::from(appdata);
        roots.push(base.join(r"Microsoft\Windows\Start Menu"));
        roots.push(base.join(r"Microsoft\Internet Explorer\Quick Launch\User Pinned"));
    }
    if let Some(profile) = env::var_os("USERPROFILE") {
        roots.push(PathBuf::from(profile).join("Desktop"));
    }
    if let Some(onedrive) = env::var_os("OneDrive") {
        roots.push(PathBuf::from(onedrive).join("Desktop"));
    }

    let mut found = Vec::new();
    for root in roots {
        collect_discord_lnks(&root, &mut found);
    }
    found.sort();
    found.dedup();
    found
}

fn collect_discord_lnks(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_discord_lnks(&path, out);
        } else if path
            .extension()
            .and_then(|s| s.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("lnk"))
            && path
                .file_name()
                .and_then(|s| s.to_str())
                .is_some_and(|n| n.to_ascii_lowercase().contains("discord"))
        {
            out.push(path);
        }
    }
}

fn is_shortcut_patched(lnk_path: &Path) -> bool {
    let Ok((target, args)) = read_lnk(lnk_path) else {
        return false;
    };
    let t_lower = target.to_ascii_lowercase();
    t_lower.contains(r"\app-")
        && t_lower.ends_with(r"\discord.exe")
        && args.contains("CalculateNativeWinOcclusion")
}

fn read_lnk(lnk_path: &Path) -> Result<(String, String)> {
    let link: IShellLinkW = unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)? };
    let persist: IPersistFile = link.cast()?;
    let path_h = HSTRING::from(lnk_path.as_os_str());
    unsafe { persist.Load(&path_h, STGM_READ)? };

    let mut target_buf = [0u16; 1024];
    let mut find_data = WIN32_FIND_DATAW::default();
    unsafe { link.GetPath(&mut target_buf, &mut find_data, 0)? };

    let mut args_buf = [0u16; 2048];
    unsafe { link.GetArguments(&mut args_buf)? };

    Ok((utf16_cstr(&target_buf), utf16_cstr(&args_buf)))
}

fn patch_lnk(lnk_path: &Path, target_exe: &str, args: &str) -> Result<()> {
    let link: IShellLinkW = unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)? };
    let persist: IPersistFile = link.cast()?;
    let path_h = HSTRING::from(lnk_path.as_os_str());
    unsafe { persist.Load(&path_h, STGM_READWRITE)? };

    let target_h = HSTRING::from(target_exe);
    let args_h = HSTRING::from(args);
    unsafe {
        link.SetPath(&target_h)?;
        link.SetArguments(&args_h)?;
        persist.Save(&path_h, true)?;
    }
    Ok(())
}

fn utf16_cstr(buf: &[u16]) -> String {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len])
}

struct HkeyGuard(HKEY);

impl Drop for HkeyGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = RegCloseKey(self.0);
            }
        }
    }
}

fn query_hkcu_dword(subkey: &str, value_name: &str) -> Option<u32> {
    let subkey_h = HSTRING::from(subkey);
    let mut key = HKEY::default();
    let err = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, &subkey_h, None, KEY_READ, &mut key) };
    if err != ERROR_SUCCESS {
        return None;
    }
    let _guard = HkeyGuard(key);

    let val_h = HSTRING::from(value_name);
    let mut data: u32 = 0;
    let mut size = size_of::<u32>() as u32;
    let mut kind = REG_DWORD;
    let q_err = unsafe {
        RegQueryValueExW(
            key,
            &val_h,
            None,
            Some(&mut kind),
            Some((&raw mut data).cast()),
            Some(&mut size),
        )
    };
    (q_err == ERROR_SUCCESS && kind == REG_DWORD && size == size_of::<u32>() as u32)
        .then_some(data)
}

fn query_hkcu_string(subkey: &str, value_name: &str) -> Option<String> {
    let subkey_h = HSTRING::from(subkey);
    let mut key = HKEY::default();
    let err = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, &subkey_h, None, KEY_READ, &mut key) };
    if err != ERROR_SUCCESS {
        return None;
    }
    let _guard = HkeyGuard(key);

    let val_h = HSTRING::from(value_name);
    let mut size = 0u32;
    let mut kind = REG_SZ;
    let probe = unsafe {
        RegQueryValueExW(
            key,
            &val_h,
            None,
            Some(&mut kind),
            None,
            Some(&mut size),
        )
    };
    if probe != ERROR_SUCCESS || size == 0 || kind != REG_SZ {
        return None;
    }

    let mut bytes = vec![0u8; size as usize];
    let read_err = unsafe {
        RegQueryValueExW(
            key,
            &val_h,
            None,
            Some(&mut kind),
            Some(bytes.as_mut_ptr()),
            Some(&mut size),
        )
    };
    if read_err != ERROR_SUCCESS {
        return None;
    }
    let u16s: Vec<u16> = bytes[..size as usize]
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    Some(utf16_cstr(&u16s))
}

fn set_hkcu_dword(subkey: &str, value_name: &str, value: u32) -> Result<()> {
    let subkey_h = HSTRING::from(subkey);
    let mut key = HKEY::default();
    let err = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            &subkey_h,
            None,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            None,
            &mut key,
            None,
        )
    };
    if err != ERROR_SUCCESS {
        bail!("RegCreateKeyExW failed with {:?}", err);
    }
    let _guard = HkeyGuard(key);

    let val_h = HSTRING::from(value_name);
    let bytes = value.to_le_bytes();
    let s_err = unsafe { RegSetValueExW(key, &val_h, None, REG_DWORD, Some(&bytes)) };
    if s_err != ERROR_SUCCESS {
        bail!("RegSetValueExW failed with {:?}", s_err);
    }
    Ok(())
}

fn set_hkcu_string(subkey: &str, value_name: &str, value: &str) -> Result<()> {
    let subkey_h = HSTRING::from(subkey);
    let mut key = HKEY::default();
    let err = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            &subkey_h,
            None,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            None,
            &mut key,
            None,
        )
    };
    if err != ERROR_SUCCESS {
        bail!("RegCreateKeyExW failed with {:?}", err);
    }
    let _guard = HkeyGuard(key);

    let val_h = HSTRING::from(value_name);
    let u16_bytes: Vec<u8> = value
        .encode_utf16()
        .chain(std::iter::once(0))
        .flat_map(u16::to_le_bytes)
        .collect();
    let s_err = unsafe { RegSetValueExW(key, &val_h, None, REG_SZ, Some(&u16_bytes)) };
    if s_err != ERROR_SUCCESS {
        bail!("RegSetValueExW failed with {:?}", s_err);
    }
    Ok(())
}

fn delete_hkcu_value(subkey: &str, value_name: &str) -> Result<()> {
    let subkey_h = HSTRING::from(subkey);
    let mut key = HKEY::default();
    let err = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, &subkey_h, None, KEY_WRITE, &mut key) };
    if err != ERROR_SUCCESS {
        return Ok(());
    }
    let _guard = HkeyGuard(key);
    let val_h = HSTRING::from(value_name);
    let _ = unsafe { RegDeleteValueW(key, &val_h) };
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_highest_discord_version_folder() {
        let root = std::env::temp_dir().join(format!("beamsen_discord_ver_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let v1 = root.join("app-1.0.9009");
        let v2 = root.join("app-1.0.9273");
        let v3 = root.join("app-1.0.10000");
        fs::create_dir_all(&v1).unwrap();
        fs::create_dir_all(&v2).unwrap();
        fs::create_dir_all(&v3).unwrap();
        fs::write(v1.join("Discord.exe"), b"").unwrap();
        fs::write(v2.join("Discord.exe"), b"").unwrap();
        fs::write(v3.join("Discord.exe"), b"").unwrap();

        let chosen = find_latest_discord_in_dir(&root).unwrap();
        assert_eq!(chosen, v3.join("Discord.exe"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn rounds_trip_utf16_cstr() {
        let wide: Vec<u16> = "Discord.exe\0garbage".encode_utf16().collect();
        assert_eq!(utf16_cstr(&wide), "Discord.exe");
    }
}
