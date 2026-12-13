use std::{cell::RefCell, collections::BTreeMap, path::Path, ptr::null_mut};

use windows::{
    Win32::{
        Devices::FunctionDiscovery::PKEY_Device_FriendlyName,
        Foundation::{CloseHandle, HWND, LPARAM, PROPERTYKEY, S_OK, WPARAM},
        Media::Audio::{Endpoints::*, *},
        Storage::FileSystem::{
            GetDriveTypeW, GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW,
        },
        System::{
            Com::{
                CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
                CoTaskMemFree, CoUninitialize, STGM_READ,
                StructuredStorage::{
                    PropVariantClear, PropVariantToStringAlloc, PropVariantToUInt32,
                },
            },
            Threading::{
                OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
                QueryFullProcessImageNameW,
            },
        },
        UI::WindowsAndMessaging::{PostMessageW, WM_APP},
    },
    core::{
        GUID, HRESULT, HSTRING, IUnknown, IUnknown_Vtbl, Interface, PCWSTR, PWSTR, Result,
        implement, w,
    },
};

pub const DEVICES_CHANGED: u32 = WM_APP + 1;
pub const MASTER_CHANGED: u32 = WM_APP + 2;
const CONTEXT: GUID = GUID::from_u128(0xa4a3eea2_8d31_4a32_ab4d_e91a96d22b38);

pub struct ComApartment;

impl ComApartment {
    pub fn new() -> Result<Self> {
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok()? };
        Ok(Self)
    }
}

impl Drop for ComApartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

#[implement(IMMNotificationClient)]
struct DeviceEvents(isize);

impl IMMNotificationClient_Impl for DeviceEvents_Impl {
    fn OnDeviceStateChanged(&self, _: &PCWSTR, _: DEVICE_STATE) -> Result<()> {
        self.post()
    }

    fn OnDeviceAdded(&self, _: &PCWSTR) -> Result<()> {
        self.post()
    }

    fn OnDeviceRemoved(&self, _: &PCWSTR) -> Result<()> {
        self.post()
    }

    fn OnDefaultDeviceChanged(&self, flow: EDataFlow, role: ERole, _: &PCWSTR) -> Result<()> {
        if flow == eRender && role == eMultimedia {
            self.post()?;
        }
        Ok(())
    }

    fn OnPropertyValueChanged(&self, _: &PCWSTR, key: &PROPERTYKEY) -> Result<()> {
        if *key == PKEY_Device_FriendlyName {
            self.post()?;
        }
        Ok(())
    }
}

impl DeviceEvents {
    fn post(&self) -> Result<()> {
        post(self.0, DEVICES_CHANGED)
    }
}

#[implement(IAudioEndpointVolumeCallback)]
struct MasterEvents(isize);

impl IAudioEndpointVolumeCallback_Impl for MasterEvents_Impl {
    fn OnNotify(&self, _: *mut AUDIO_VOLUME_NOTIFICATION_DATA) -> Result<()> {
        post(self.0, MASTER_CHANGED)
    }
}

fn post(window: isize, message: u32) -> Result<()> {
    let _ = unsafe { PostMessageW(Some(HWND(window as _)), message, WPARAM(0), LPARAM(0)) };
    Ok(())
}

pub struct Audio {
    enumerator: IMMDeviceEnumerator,
    device_events: IMMNotificationClient,
    master_events: IAudioEndpointVolumeCallback,
    master: Option<IAudioEndpointVolume>,
    names: RefCell<BTreeMap<String, String>>,
}

impl Audio {
    pub fn new(window: HWND) -> Result<Self> {
        let enumerator: IMMDeviceEnumerator =
            unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_INPROC_SERVER)? };
        let device_events = DeviceEvents(window.0 as isize).into();
        unsafe { enumerator.RegisterEndpointNotificationCallback(&device_events)? };
        let mut audio = Self {
            enumerator,
            device_events,
            master_events: MasterEvents(window.0 as isize).into(),
            master: None,
            names: RefCell::new(BTreeMap::new()),
        };
        audio.refresh_master();
        Ok(audio)
    }

    fn default_device(&self) -> Result<IMMDevice> {
        unsafe {
            self.enumerator
                .GetDefaultAudioEndpoint(eRender, eMultimedia)
        }
    }

    pub fn refresh_master(&mut self) {
        if let Some(master) = self.master.take() {
            let _ = unsafe { master.UnregisterControlChangeNotify(&self.master_events) };
        }
        self.master = self.default_device().and_then(endpoint_volume).ok();
        if let Some(master) = &self.master {
            let _ = unsafe { master.RegisterControlChangeNotify(&self.master_events) };
        }
    }

    pub fn master(&self) -> Option<(u32, bool)> {
        let master = self.master.as_ref()?;
        let level = unsafe { master.GetMasterVolumeLevelScalar().ok()? };
        let muted = unsafe { master.GetMute().ok()?.as_bool() };
        Some((percent(level), muted))
    }

    pub fn toggle_master(&self) -> Result<()> {
        if let Some(master) = &self.master {
            unsafe { master.SetMute(!master.GetMute()?.as_bool(), &CONTEXT)? };
        }
        Ok(())
    }

    pub fn set_master(&self, value: u8) -> Result<()> {
        if let Some(master) = &self.master {
            unsafe {
                master.SetMasterVolumeLevelScalar(f32::from(value.min(100)) / 100.0, &CONTEXT)?
            };
        }
        Ok(())
    }

    pub fn devices(&self, fallback: &str) -> Result<Vec<Row>> {
        let default_id = self.default_device().and_then(device_id).ok();
        let devices = unsafe {
            self.enumerator
                .EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?
        };
        let mut rows = Vec::new();
        for index in 0..unsafe { devices.GetCount()? } {
            let Ok(device) = (unsafe { devices.Item(index) }) else {
                continue;
            };
            let Ok(id) = device_id(device.clone()) else {
                continue;
            };
            let (name, factor) = device_properties(&device, fallback);
            if let Ok(volume) = endpoint_volume(device) {
                rows.push(Row {
                    default: default_id.as_ref() == Some(&id),
                    key: format!("dev:{id}"),
                    name,
                    glyph: match factor {
                        3 | 5 => "\u{e7f6}",
                        9 => "\u{e7f4}",
                        _ => "\u{e767}",
                    },
                    icon_path: None,
                    control: Control::Device { id, volume },
                });
            }
        }
        rows.sort_by(|a, b| b.default.cmp(&a.default).then_with(|| a.name.cmp(&b.name)));
        Ok(rows)
    }

    pub fn applications(&self, system_sounds: &str, process: &str) -> Result<Vec<Row>> {
        let Ok(device) = self.default_device() else {
            return Ok(Vec::new());
        };
        let sessions = unsafe {
            device
                .Activate::<IAudioSessionManager2>(CLSCTX_INPROC_SERVER, None)?
                .GetSessionEnumerator()?
        };
        let mut groups = BTreeMap::<String, Row>::new();
        for index in 0..unsafe { sessions.GetCount()? } {
            let Ok(session) = (unsafe { sessions.GetSession(index) }) else {
                continue;
            };
            let (Ok(control), Ok(volume)) = (
                session.cast::<IAudioSessionControl2>(),
                session.cast::<ISimpleAudioVolume>(),
            ) else {
                continue;
            };
            if unsafe { control.GetState() }.ok() == Some(AudioSessionStateExpired) {
                continue;
            }
            let is_system = unsafe { control.IsSystemSoundsSession() } == S_OK;
            let pid = unsafe { control.GetProcessId() }.unwrap_or_default();
            let path = if is_system { None } else { process_path(pid) };
            let key = if is_system {
                "app:#sys".into()
            } else if let Some(path) = &path {
                format!("app:{path}")
            } else {
                format!("app:#pid{pid}")
            };
            let row = groups.entry(key.clone()).or_insert_with(|| {
                let name = if is_system {
                    system_sounds.into()
                } else {
                    unsafe {
                        control
                            .GetDisplayName()
                            .and_then(|value| take_string(value))
                    }
                    .ok()
                    .filter(|name| !name.trim().is_empty() && !name.starts_with('@'))
                    .or_else(|| path.as_deref().map(|path| self.app_name(path)))
                    .map(|name| clean_name(&name, process))
                    .unwrap_or_else(|| process.to_owned())
                };
                Row {
                    key,
                    name,
                    glyph: if is_system { "\u{ea8f}" } else { "\u{e767}" },
                    icon_path: path.filter(|path| local_executable(path)),
                    default: false,
                    control: Control::Application(Vec::new()),
                }
            });
            if let Control::Application(volumes) = &mut row.control {
                volumes.push(volume);
            }
        }
        let mut rows: Vec<_> = groups.into_values().collect();
        rows.sort_by(|a, b| {
            (a.key == "app:#sys")
                .cmp(&(b.key == "app:#sys"))
                .then_with(|| a.name.cmp(&b.name))
        });
        Ok(rows)
    }

    fn app_name(&self, path: &str) -> String {
        if let Some(name) = self.names.borrow().get(path) {
            return name.clone();
        }
        let name = local_executable(path)
            .then(|| version_name(path))
            .flatten()
            .unwrap_or_else(|| {
                Path::new(path)
                    .file_stem()
                    .and_then(|stem| stem.to_str())
                    .unwrap_or_default()
                    .into()
            });
        let mut names = self.names.borrow_mut();
        if names.len() < 256 {
            names.insert(path.to_owned(), name.clone());
        }
        name
    }
}

impl Drop for Audio {
    fn drop(&mut self) {
        if let Some(master) = &self.master {
            let _ = unsafe { master.UnregisterControlChangeNotify(&self.master_events) };
        }
        let _ = unsafe {
            self.enumerator
                .UnregisterEndpointNotificationCallback(&self.device_events)
        };
    }
}

pub struct Row {
    pub key: String,
    pub name: String,
    pub default: bool,
    pub control: Control,
    pub glyph: &'static str,
    pub icon_path: Option<String>,
}

pub enum Control {
    Device {
        id: String,
        volume: IAudioEndpointVolume,
    },
    Application(Vec<ISimpleAudioVolume>),
}

impl Control {
    pub fn state(&self) -> Option<(u32, bool)> {
        let (level, muted) = unsafe {
            match self {
                Self::Device { volume, .. } => (
                    volume.GetMasterVolumeLevelScalar().ok()?,
                    volume.GetMute().ok()?.as_bool(),
                ),
                Self::Application(volumes) => volumes.iter().find_map(|volume| {
                    Some((
                        volume.GetMasterVolume().ok()?,
                        volume.GetMute().ok()?.as_bool(),
                    ))
                })?,
            }
        };
        Some((percent(level), muted))
    }

    pub fn set_volume(&self, level: u32) -> Result<()> {
        let scalar = level.min(100) as f32 / 100.0;
        unsafe {
            match self {
                Self::Device { volume, .. } => volume.SetMasterVolumeLevelScalar(scalar, &CONTEXT),
                Self::Application(volumes) => {
                    update_sessions(volumes, |volume| volume.SetMasterVolume(scalar, &CONTEXT))
                }
            }
        }
    }

    pub fn toggle_mute(&self) -> Result<()> {
        let Some((_, muted)) = self.state() else {
            return Ok(());
        };
        unsafe {
            match self {
                Self::Device { volume, .. } => volume.SetMute(!muted, &CONTEXT),
                Self::Application(volumes) => {
                    update_sessions(volumes, |volume| volume.SetMute(!muted, &CONTEXT))
                }
            }
        }
    }

    pub fn make_default(&self) -> Result<()> {
        if let Self::Device { id, .. } = self {
            let id = HSTRING::from(id);
            // Same undocumented PolicyConfig interface used by the C# build.
            unsafe {
                let policy: PolicyConfig =
                    CoCreateInstance(&POLICY_CONFIG, None, CLSCTX_INPROC_SERVER)?;
                for role in [eConsole, eMultimedia, eCommunications] {
                    (policy.vtable().set_default_endpoint)(
                        policy.as_raw(),
                        PCWSTR(id.as_ptr()),
                        role,
                    )
                    .ok()?;
                }
            }
        }
        Ok(())
    }
}

fn update_sessions(
    volumes: &[ISimpleAudioVolume],
    update: impl Fn(&ISimpleAudioVolume) -> Result<()>,
) -> Result<()> {
    let mut result = Ok(());
    for session in volumes {
        if let Err(error) = update(session) {
            result = Err(error);
        }
    }
    result
}

fn endpoint_volume(device: IMMDevice) -> Result<IAudioEndpointVolume> {
    unsafe { device.Activate(CLSCTX_INPROC_SERVER, None) }
}

fn device_id(device: IMMDevice) -> Result<String> {
    unsafe { take_string(device.GetId()?) }
}

fn device_properties(device: &IMMDevice, fallback: &str) -> (String, u32) {
    unsafe {
        let Ok(store) = device.OpenPropertyStore(STGM_READ) else {
            return (fallback.into(), 0);
        };
        let name = store
            .GetValue(&PKEY_Device_FriendlyName)
            .and_then(|mut value| {
                let result = PropVariantToStringAlloc(&value).and_then(|value| take_string(value));
                let _ = PropVariantClear(&mut value);
                result
            })
            .unwrap_or_default();
        let factor = store
            .GetValue(&PKEY_AudioEndpoint_FormFactor)
            .and_then(|mut value| {
                let result = PropVariantToUInt32(&value);
                let _ = PropVariantClear(&mut value);
                result
            })
            .unwrap_or_default();
        (clean_name(&name, fallback), factor)
    }
}

fn clean_name(name: &str, fallback: &str) -> String {
    let clean: String = name
        .chars()
        .filter(|ch| {
            !ch.is_control() && !matches!(ch, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
        .take(256)
        .collect();
    let clean = clean.trim();
    if clean.is_empty() {
        fallback.into()
    } else {
        clean.into()
    }
}

fn local_executable(path: &str) -> bool {
    let Some(root) = path.get(..3).filter(|root| root.as_bytes()[1..] == *b":\\") else {
        return false;
    };
    if !Path::new(path)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
    {
        return false;
    }
    // DRIVE_FIXED. Do not query metadata or icons on network and removable drives.
    unsafe { GetDriveTypeW(&HSTRING::from(root)) == 3 }
}

fn version_name(path: &str) -> Option<String> {
    let path = HSTRING::from(path);
    unsafe {
        let len = GetFileVersionInfoSizeW(&path, None);
        if len == 0 || len > 4 * 1024 * 1024 {
            return None;
        }
        let mut info = vec![0_u32; (len as usize).div_ceil(4)];
        GetFileVersionInfoW(&path, None, len, info.as_mut_ptr().cast()).ok()?;
        let (mut value, mut count) = (null_mut(), 0);
        let data = info.as_ptr().cast();
        let translated = VerQueryValueW(
            data,
            w!("\\VarFileInfo\\Translation"),
            &mut value,
            &mut count,
        )
        .as_bool()
            && count >= 4;
        let mut locale = "040904b0".to_owned();
        if translated {
            let translation = value.cast::<u16>();
            locale = format!(
                "{:04x}{:04x}",
                translation.read_unaligned(),
                translation.add(1).read_unaligned()
            );
        }
        for field in ["FileDescription", "ProductName"] {
            let key = HSTRING::from(format!("\\StringFileInfo\\{locale}\\{field}"));
            if VerQueryValueW(data, &key, &mut value, &mut count).as_bool() && count > 1 {
                let name = String::from_utf16_lossy(std::slice::from_raw_parts(
                    value.cast::<u16>(),
                    count as usize - 1,
                ));
                if !name.trim().is_empty() {
                    return Some(name);
                }
            }
        }
        None
    }
}

unsafe fn take_string(value: PWSTR) -> Result<String> {
    if value.is_null() {
        return Ok(String::new());
    }
    unsafe {
        let string = value.to_string();
        CoTaskMemFree(Some(value.0.cast()));
        Ok(string?)
    }
}

fn process_path(pid: u32) -> Option<String> {
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buffer = [0_u16; 1024];
        let mut len = buffer.len() as u32;
        let result = QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(buffer.as_mut_ptr()),
            &mut len,
        );
        let _ = CloseHandle(handle);
        result.ok()?;
        String::from_utf16(&buffer[..len as usize]).ok()
    }
}

fn percent(scalar: f32) -> u32 {
    (scalar.clamp(0.0, 1.0) * 100.0).round() as u32
}

const POLICY_CONFIG: GUID = GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9);

windows_core::imp::define_interface!(
    PolicyConfig,
    PolicyConfigVtable,
    0xf8679f50_850a_41cf_9c72_430f290290c8
);
windows_core::imp::interface_hierarchy!(PolicyConfig, IUnknown);

#[repr(C)]
pub struct PolicyConfigVtable {
    base: IUnknown_Vtbl,
    unused: [usize; 10],
    set_default_endpoint:
        unsafe extern "system" fn(*mut core::ffi::c_void, PCWSTR, ERole) -> HRESULT,
}
