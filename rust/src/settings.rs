use std::{collections::BTreeMap, ffi::c_void, os::windows::ffi::OsStrExt};

use windows::{
    Win32::{
        Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS},
        System::Registry::*,
        UI::Input::KeyboardAndMouse::{HOT_KEY_MODIFIERS, MOD_NOREPEAT},
    },
    core::{HSTRING, PCWSTR, Result, w},
};

use crate::paint::{ACRYLIC, FROSTED, MICA, SOLID};

const CONFIG: PCWSTR = w!("Software\\TrayMixer");
const RUST_CONFIG: PCWSTR = w!("Software\\TrayMixer\\Rust");
const NAMES: PCWSTR = w!("Software\\TrayMixer\\SliderNames");
const RUN: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const AUTOSTART: PCWSTR = w!("TrayMixer");
const PROTOTYPE_AUTOSTART: PCWSTR = w!("TrayMixerRust");

pub struct Settings {
    russian: bool,
    pub hidden: BTreeMap<String, String>,
    pub shortcut: Option<(HOT_KEY_MODIFIERS, u32)>,
    pub backdrop: u32,
    pub animations: Option<bool>,
    packed_shortcut: u32,
    show_battery: bool,
    show_player: bool,
    show_mixer_icons: bool,
}

impl Settings {
    pub fn load() -> Self {
        let russian = read_string(CONFIG, w!("Language")).as_deref() != Some("en");
        let mut hidden = read(CONFIG, w!("Hidden"), RRF_RT_REG_MULTI_SZ);
        if hidden.is_empty() {
            hidden = read(RUST_CONFIG, w!("Hidden"), RRF_RT_REG_MULTI_SZ);
        }
        let hidden = hidden
            .split(|unit| *unit == 0)
            .filter_map(|entry| {
                let entry = String::from_utf16(entry).ok()?;
                let (key, name) = entry.split_once('|')?;
                Some((key.to_owned(), name.to_owned()))
            })
            .collect();
        let packed = read_string(CONFIG, w!("OpenShortcut"))
            .and_then(|value| value.parse::<u32>().ok())
            .filter(|&value| value == 0 || valid_shortcut(value))
            .unwrap_or(0x0006_004d);
        Self {
            russian,
            hidden,
            shortcut: shortcut(packed),
            packed_shortcut: packed,
            show_battery: dword(CONFIG, w!("ShowBatteryIndicator")).unwrap_or(1) != 0,
            show_player: dword(CONFIG, w!("ShowPlayer")).unwrap_or(1) != 0,
            show_mixer_icons: dword(CONFIG, w!("ShowMixerIcons")).unwrap_or(1) != 0,
            backdrop: dword(CONFIG, w!("Backdrop"))
                .filter(|value| matches!(*value, MICA | ACRYLIC | FROSTED | SOLID))
                .unwrap_or(MICA),
            animations: dword(CONFIG, w!("Animations")).map(|value| value != 0),
        }
    }

    pub fn russian(&self) -> bool {
        self.russian
    }

    pub fn show_battery(&self) -> bool {
        self.show_battery
    }

    pub fn set_show_battery(&mut self, show: bool) -> Result<()> {
        set_dword(CONFIG, w!("ShowBatteryIndicator"), u32::from(show))?;
        self.show_battery = show;
        Ok(())
    }

    pub fn show_player(&self) -> bool {
        self.show_player
    }

    pub fn set_show_player(&mut self, show: bool) -> Result<()> {
        set_dword(CONFIG, w!("ShowPlayer"), u32::from(show))?;
        self.show_player = show;
        Ok(())
    }

    pub fn show_mixer_icons(&self) -> bool {
        self.show_mixer_icons
    }

    pub fn set_show_mixer_icons(&mut self, show: bool) -> Result<()> {
        set_dword(CONFIG, w!("ShowMixerIcons"), u32::from(show))?;
        self.show_mixer_icons = show;
        Ok(())
    }

    pub fn packed_shortcut(&self) -> u32 {
        self.packed_shortcut
    }

    pub fn set_shortcut(&mut self, packed: u32) -> Result<()> {
        let encoded: Vec<_> = packed.to_string().encode_utf16().chain([0]).collect();
        write(CONFIG, w!("OpenShortcut"), REG_SZ, &encoded)?;
        self.packed_shortcut = packed;
        self.shortcut = shortcut(packed);
        Ok(())
    }

    pub fn set_row_name(&self, id: &str, name: Option<&str>) -> Result<()> {
        let key = HSTRING::from(id);
        if let Some(name) = name {
            let encoded: Vec<_> = name.encode_utf16().chain([0]).collect();
            return write(NAMES, PCWSTR(key.as_ptr()), REG_SZ, &encoded);
        }
        let result = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, NAMES, &key) };
        if result == ERROR_FILE_NOT_FOUND {
            Ok(())
        } else {
            result.ok()
        }
    }

    pub fn change_language(&mut self, russian: bool) -> Result<()> {
        let value = if russian {
            [114, 117, 0]
        } else {
            [101, 110, 0]
        };
        write(CONFIG, w!("Language"), REG_SZ, &value)?;
        self.russian = russian;
        Ok(())
    }

    pub fn change_backdrop(&mut self, value: u32) -> Result<()> {
        set_dword(CONFIG, w!("Backdrop"), value)?;
        self.backdrop = value;
        Ok(())
    }

    pub fn change_animations(&mut self, enabled: Option<bool>) -> Result<()> {
        if let Some(enabled) = enabled {
            set_dword(CONFIG, w!("Animations"), u32::from(enabled))?;
        } else {
            let result = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, CONFIG, w!("Animations")) };
            if result != ERROR_FILE_NOT_FOUND {
                result.ok()?;
            }
        }
        self.animations = enabled;
        Ok(())
    }

    pub fn text<'a>(&self, en: &'a str, ru: &'a str) -> &'a str {
        if self.russian { ru } else { en }
    }

    pub fn row_name(&self, key: &str, fallback: String) -> String {
        let key = HSTRING::from(key);
        read_string(NAMES, PCWSTR(key.as_ptr()))
            .filter(|value| !value.trim().is_empty())
            .unwrap_or(fallback)
    }

    pub fn save_hidden(&self) -> Result<()> {
        let mut data = Vec::new();
        for (key, name) in &self.hidden {
            data.extend(key.encode_utf16());
            data.push(b'|' as u16);
            data.extend(name.encode_utf16());
            data.push(0);
        }
        data.resize((data.len() + 1).max(2), 0);
        write(CONFIG, w!("Hidden"), REG_MULTI_SZ, &data)
    }
}

pub fn valid_shortcut(packed: u32) -> bool {
    let key = packed & 0xffff;
    packed & !0x0007_ffff == 0
        && packed & 0x0006_0000 != 0
        && key != 0x7b
        && matches!(key, 0x41..=0x5a | 0x30..=0x39 | 0x70..=0x87 | 0x60..=0x6f |
            0x20..=0x28 | 0x2d | 0x2e)
}

pub fn shortcut(packed: u32) -> Option<(HOT_KEY_MODIFIERS, u32)> {
    if !valid_shortcut(packed) {
        return None;
    }
    // WinForms Keys uses bits 16–18 for Shift, Ctrl and Alt.
    let shift = (packed >> 16) & 1;
    let ctrl = (packed >> 17) & 1;
    let alt = (packed >> 18) & 1;
    Some((
        MOD_NOREPEAT | HOT_KEY_MODIFIERS(alt | (ctrl << 1) | (shift << 2)),
        packed & 0xffff,
    ))
}

pub fn dword(path: PCWSTR, name: PCWSTR) -> Option<u32> {
    let mut value = 0_u32;
    let mut bytes = size_of::<u32>() as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            path,
            name,
            RRF_RT_REG_DWORD,
            None,
            Some((&mut value as *mut u32).cast()),
            Some(&mut bytes),
        )
    };
    (status == ERROR_SUCCESS).then_some(value)
}

fn set_dword(path: PCWSTR, name: PCWSTR, value: u32) -> Result<()> {
    unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            path,
            name,
            REG_DWORD.0,
            Some((&value as *const u32).cast()),
            size_of::<u32>() as u32,
        )
        .ok()
    }
}

pub fn binary(path: PCWSTR, name: PCWSTR) -> Vec<u8> {
    let mut bytes = 0;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            path,
            name,
            RRF_RT_REG_BINARY,
            None,
            None,
            Some(&mut bytes),
        )
    };
    if status != ERROR_SUCCESS {
        return Vec::new();
    }
    let mut data = vec![0_u8; bytes as usize];
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            path,
            name,
            RRF_RT_REG_BINARY,
            None,
            Some(data.as_mut_ptr().cast()),
            Some(&mut bytes),
        )
    };
    if status != ERROR_SUCCESS {
        return Vec::new();
    }
    data.truncate(bytes as usize);
    data
}

pub fn autostart_enabled() -> bool {
    read_string(RUN, AUTOSTART).is_some() || read_string(RUN, PROTOTYPE_AUTOSTART).is_some()
}

pub fn initialize_autostart() -> Result<()> {
    let first = dword(CONFIG, w!("Initialized")).is_none();
    let executable = std::env::current_exe()?;
    let legacy = format!("\"{}\"", executable.display());
    let existing = read_string(RUN, AUTOSTART);
    if (first && !autostart_enabled())
        || existing.is_some_and(|command| command.eq_ignore_ascii_case(&legacy))
    {
        enable_autostart()?;
    }
    if first {
        set_dword(CONFIG, w!("Initialized"), 1)?;
    }
    Ok(())
}

fn enable_autostart() -> Result<()> {
    let path = std::env::current_exe()?;
    let mut command = vec![b'"' as u16];
    command.extend(path.as_os_str().encode_wide());
    command.extend("\" --startup\0".encode_utf16());
    write(RUN, AUTOSTART, REG_SZ, &command)
}

pub fn toggle_autostart() -> Result<()> {
    if autostart_enabled() {
        for value in [AUTOSTART, PROTOTYPE_AUTOSTART] {
            let error = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN, value) };
            if error != ERROR_FILE_NOT_FOUND {
                error.ok()?;
            }
        }
    } else {
        enable_autostart()?;
    }
    Ok(())
}

fn read_string(path: PCWSTR, name: PCWSTR) -> Option<String> {
    let data = read(path, name, RRF_RT_REG_SZ);
    String::from_utf16(data.strip_suffix(&[0])?).ok()
}

fn read(path: PCWSTR, name: PCWSTR, flags: REG_ROUTINE_FLAGS) -> Vec<u16> {
    let mut bytes = 0;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            path,
            name,
            flags,
            None,
            None,
            Some(&mut bytes),
        )
    };
    if status != ERROR_SUCCESS || bytes % 2 != 0 {
        return Vec::new();
    }
    let mut data = vec![0_u16; bytes as usize / 2];
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            path,
            name,
            flags,
            None,
            Some(data.as_mut_ptr().cast::<c_void>()),
            Some(&mut bytes),
        )
    };
    if status != ERROR_SUCCESS {
        return Vec::new();
    }
    data.truncate(bytes as usize / 2);
    data
}

fn write(path: PCWSTR, name: PCWSTR, kind: REG_VALUE_TYPE, data: &[u16]) -> Result<()> {
    unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            path,
            name,
            kind.0,
            Some(data.as_ptr().cast()),
            std::mem::size_of_val(data) as u32,
        )
        .ok()
    }
}
