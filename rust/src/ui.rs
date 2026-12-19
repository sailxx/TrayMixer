use std::{
    cell::RefCell,
    collections::HashMap,
    mem::size_of,
    sync::mpsc::{self, Receiver, Sender},
    time::{Duration, Instant},
};

use windows::{
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        System::{
            LibraryLoader::{
                GetModuleHandleW, LOAD_LIBRARY_SEARCH_SYSTEM32, SetDefaultDllDirectories,
            },
            Threading::CreateMutexW,
        },
        UI::{
            Controls::{
                TOOLTIPS_CLASSW, TTF_ABSOLUTE, TTF_TRACK, TTM_ADDTOOLW, TTM_SETTIPBKCOLOR,
                TTM_SETTIPTEXTCOLOR, TTM_TRACKACTIVATE, TTM_TRACKPOSITION, TTS_NOPREFIX,
                TTTOOLINFOW, WM_MOUSELEAVE,
            },
            HiDpi::GetDpiForWindow,
            Input::KeyboardAndMouse::*,
            Shell::*,
            WindowsAndMessaging::*,
        },
    },
    core::{Error, GUID, HSTRING, PCWSTR, Result, w},
};

use crate::{
    audio::{Audio, ComApartment, Control, DEVICES_CHANGED, MASTER_CHANGED},
    battery::{self, BatteryTray, Placement, WirelessCharge},
    display::{DISPLAY_CHANGED, Display, DisplayService, GammaControl},
    flyout::{self, Entry as MenuEntry},
    frosted::{FrostedWallpaper, WALLPAPER_READY},
    media::{MediaAction, MediaTrack, WindowsMedia},
    paint::{self, ACRYLIC, FROSTED, GdiPlus, MICA, Theme},
    popup::{Entry, MEDIA_BUTTONS, Part, Popup, Row},
    remote::{
        self, Remote, RemoteAudio, RemoteControls, RemoteDisplay, RemoteEvent, RemoteMedia,
        RemoteMediaAction, VolumeAction,
    },
    settings::{self, Settings},
};

const CLASS: PCWSTR = w!("TrayMixer.Rust.Window");
const STYLE: WINDOW_STYLE = WINDOW_STYLE(WS_POPUP.0 | WS_BORDER.0);
const DIM_CLASS: PCWSTR = w!("TrayMixer.ExtraDim");
const EXTRA_DIM_KEY: &str = "blue:extra-dim";
const EX_STYLE: WINDOW_EX_STYLE = WINDOW_EX_STYLE(WS_EX_TOOLWINDOW.0 | WS_EX_TOPMOST.0);
const TRAY: u32 = WM_APP + 3;
const OPEN: u32 = WM_APP + 4;
const WORK_READY: u32 = WM_APP + 5;
const TRAY_ID: u32 = 1;
const REFRESH: usize = 1;
const TIMELINE: usize = 2;
const BATTERY: usize = 3;
const PLACEMENT: usize = 4;
const TRAY_RETRY: usize = 5;
const MEDIA_TIP: usize = 6;
const HOTKEY_ID: i32 = 1;

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

pub fn run() -> Result<()> {
    unsafe { SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32)? };
    let open = !std::env::args_os()
        .skip(1)
        .any(|arg| arg == "--background" || arg == "--startup");
    let _instance = unsafe {
        let mutex = CreateMutexW(None, false, w!("Local\\TrayMixer.Rust.Instance"))?;
        if GetLastError() == ERROR_ALREADY_EXISTS {
            let _ = CloseHandle(mutex);
            if open && let Ok(window) = FindWindowW(CLASS, PCWSTR::null()) {
                let _ = PostMessageW(Some(window), OPEN, WPARAM(0), LPARAM(0));
            }
            return Ok(());
        }
        OwnedHandle(mutex)
    };
    let _com = ComApartment::new()?;
    if open {
        let _ = settings::initialize_autostart();
    }
    let instance = HINSTANCE(unsafe { GetModuleHandleW(None)? }.0);
    unsafe {
        let class = WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hInstance: instance,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            lpszClassName: CLASS,
            ..Default::default()
        };
        if RegisterClassW(&class) == 0 {
            return Err(Error::from_thread());
        }
    }
    unsafe {
        let class = WNDCLASSW {
            lpfnWndProc: Some(dim_window_proc),
            hInstance: instance,
            hbrBackground: HBRUSH(GetStockObject(BLACK_BRUSH).0),
            lpszClassName: DIM_CLASS,
            ..Default::default()
        };
        if RegisterClassW(&class) == 0 {
            return Err(Error::from_thread());
        }
    }
    let window = OwnedWindow(unsafe {
        CreateWindowExW(
            EX_STYLE,
            CLASS,
            w!("TrayMixer"),
            STYLE,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(instance),
            None,
        )?
    });
    let app = App::new(window.0)?;
    APP.with_borrow_mut(|state| *state = Some(app));
    if open {
        unsafe { PostMessageW(Some(window.0), OPEN, WPARAM(0), LPARAM(0))? };
    }
    let mut message = MSG::default();
    let result = loop {
        match unsafe { GetMessageW(&mut message, None, 0, 0) }.0 {
            0 => break Ok(()),
            -1 => break Err(Error::from_thread()),
            _ => unsafe {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            },
        }
    };
    drop(APP.with_borrow_mut(Option::take));
    result
}

pub fn show_error(message: &str) {
    unsafe {
        MessageBoxW(
            None,
            &HSTRING::from(message),
            w!("TrayMixer"),
            MB_OK | MB_ICONERROR,
        )
    };
}

struct OwnedHandle(HANDLE);
impl Drop for OwnedHandle {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

struct OwnedWindow(HWND);
impl Drop for OwnedWindow {
    fn drop(&mut self) {
        let _ = unsafe { DestroyWindow(self.0) };
    }
}

struct TrayIcon {
    data: NOTIFYICONDATAW,
    art: Option<(bool, bool, i32)>,
}

impl TrayIcon {
    fn new(window: HWND) -> Result<Self> {
        let icon = include_bytes!("../../TrayMixer.ico");
        let image_count = u16::from_le_bytes(icon[4..6].try_into().unwrap()) as usize;
        let (images, _) = icon[6..6 + 16 * image_count].as_chunks::<16>();
        let entry = images
            .iter()
            .find(|image| image[0] == 32)
            .unwrap_or(&images[0]);
        let length = u32::from_le_bytes(entry[8..12].try_into().unwrap()) as usize;
        let start = u32::from_le_bytes(entry[12..16].try_into().unwrap()) as usize;
        let handle = unsafe {
            CreateIconFromResourceEx(
                &icon[start..start + length],
                true,
                0x30000,
                32,
                32,
                LR_DEFAULTCOLOR,
            )?
        };
        Ok(Self {
            art: None,
            data: NOTIFYICONDATAW {
                cbSize: size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: window,
                uID: TRAY_ID,
                uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
                uCallbackMessage: TRAY,
                hIcon: handle,
                ..Default::default()
            },
        })
    }

    fn text(&mut self, text: &str) {
        self.data.szTip.fill(0);
        for (out, unit) in self.data.szTip[..127].iter_mut().zip(text.encode_utf16()) {
            *out = unit;
        }
    }

    fn add(&self) -> Result<()> {
        unsafe { Shell_NotifyIconW(NIM_ADD, &self.data).ok() }
    }

    fn modify(&self) -> bool {
        unsafe { Shell_NotifyIconW(NIM_MODIFY, &self.data) }.as_bool()
    }

    fn set_art(&mut self, dim: bool, light: bool) {
        let size = unsafe { GetSystemMetrics(SM_CXSMICON) }.max(16);
        let state = Some((dim, light, size));
        if self.art == state {
            return;
        }
        if let Ok(replacement) = paint::mixer_icon(size, dim, light) {
            let previous = std::mem::replace(&mut self.data.hIcon, replacement);
            let _ = unsafe { DestroyIcon(previous) };
            self.art = state;
        }
    }
}

impl Drop for TrayIcon {
    fn drop(&mut self) {
        unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &self.data);
            let _ = DestroyIcon(self.data.hIcon);
        }
    }
}

enum Target {
    Audio(Control),
    Display(Display),
    Gamma(GammaControl),
    ExtraDim,
}

enum Work {
    Media(u64, Option<MediaTrack>),
    Headsets(HashMap<String, u8>),
    Wireless(HashMap<GUID, WirelessCharge>),
    Placement(Option<Placement>),
}

struct App {
    window: HWND,
    tray: TrayIcon,
    audio: Audio,
    displays: DisplayService,
    extra_dim: Option<OwnedWindow>,
    settings: Settings,
    taskbar_message: u32,
    popup: Option<Popup>,
    gdiplus: Option<GdiPlus>,
    wallpaper: FrostedWallpaper,
    blur_main: bool,
    targets: Vec<Option<Target>>,
    names: Vec<(String, String, String, String)>,
    battery_tray: BatteryTray,
    wireless: HashMap<GUID, WirelessCharge>,
    placement: Option<Placement>,
    hotkey_registered: bool,
    deactivated_by_tray: Option<Instant>,
    tray_double_click: bool,
    media_pressed: Option<MediaAction>,
    tooltip: Option<(OwnedWindow, Vec<u16>)>,
    media_track: Option<MediaTrack>,
    pending_seek: Option<(MediaTrack, i64, Instant)>,
    epoch: u64,
    media_pending: bool,
    headsets: HashMap<String, u8>,
    battery_read: Option<Instant>,
    work: (Sender<Work>, Receiver<Work>),
    battery_pending: bool,
    placement_pending: bool,
    remote: Option<Remote>,
    menu: Option<MenuContext>,
}

impl App {
    fn new(window: HWND) -> Result<Self> {
        let mut app = Self {
            window,
            tray: TrayIcon::new(window)?,
            audio: Audio::new(window)?,
            displays: DisplayService::new(window),
            extra_dim: None,
            settings: Settings::load(),
            taskbar_message: unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) },
            popup: None,
            gdiplus: None,
            wallpaper: FrostedWallpaper::new(window),
            blur_main: false,
            targets: Vec::new(),
            names: Vec::new(),
            battery_tray: BatteryTray::new(window),
            wireless: HashMap::new(),
            placement: None,
            hotkey_registered: false,
            deactivated_by_tray: None,
            tray_double_click: false,
            media_pressed: None,
            tooltip: None,
            media_track: None,
            pending_seek: None,
            epoch: 0,
            media_pending: false,
            headsets: HashMap::new(),
            battery_read: None,
            work: mpsc::channel(),
            battery_pending: false,
            placement_pending: false,
            remote: Some(Remote::load(window)),
            menu: None,
        };
        app.update_tray();
        app.register_shortcut();
        app.update_battery_timer();
        Ok(app)
    }

    fn set_extra_dim(&mut self, enabled: bool) -> Result<()> {
        if !enabled {
            self.extra_dim = None;
            return Ok(());
        }
        if self.extra_dim.is_none() {
            let instance = HINSTANCE(unsafe { GetModuleHandleW(None)? }.0);
            let overlay = OwnedWindow(unsafe {
                CreateWindowExW(
                    WS_EX_LAYERED
                        | WS_EX_TRANSPARENT
                        | WS_EX_NOACTIVATE
                        | WS_EX_TOOLWINDOW
                        | WS_EX_TOPMOST,
                    DIM_CLASS,
                    PCWSTR::null(),
                    WS_POPUP,
                    0,
                    0,
                    0,
                    0,
                    None,
                    None,
                    Some(instance),
                    None,
                )?
            });
            // Black at 60% opacity, independent of the monitor's gamma ramp.
            unsafe { SetLayeredWindowAttributes(overlay.0, COLORREF(0), 153, LWA_ALPHA)? };
            self.extra_dim = Some(overlay);
        }
        if let Err(error) = self.position_extra_dim() {
            self.extra_dim = None;
            return Err(error);
        }
        Ok(())
    }

    fn position_extra_dim(&self) -> Result<()> {
        let Some(overlay) = &self.extra_dim else {
            return Ok(());
        };
        unsafe {
            SetWindowPos(
                overlay.0,
                Some(HWND_TOPMOST),
                GetSystemMetrics(SM_XVIRTUALSCREEN),
                GetSystemMetrics(SM_YVIRTUALSCREEN),
                GetSystemMetrics(SM_CXVIRTUALSCREEN),
                GetSystemMetrics(SM_CYVIRTUALSCREEN),
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            )?;
            // Keep the mixer controls readable and accessible above the overlay.
            SetWindowPos(
                self.window,
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            )?;
        }
        Ok(())
    }

    fn register_shortcut(&mut self) {
        if self.hotkey_registered {
            let _ = unsafe { UnregisterHotKey(Some(self.window), HOTKEY_ID) };
        }
        self.hotkey_registered = self.settings.shortcut.is_some_and(|(mods, key)| unsafe {
            RegisterHotKey(Some(self.window), HOTKEY_ID, mods, key).is_ok()
        });
    }

    fn text<'a>(&self, en: &'a str, ru: &'a str) -> &'a str {
        self.settings.text(en, ru)
    }

    fn timer(&self, id: usize, ms: u32) {
        unsafe {
            if ms == 0 {
                let _ = KillTimer(Some(self.window), id);
            } else {
                SetTimer(Some(self.window), id, ms, None);
            }
        }
    }

    fn invalidate(&self) {
        let _ = unsafe { InvalidateRect(Some(self.window), None, false) };
    }

    fn invalidate_timeline(&self) {
        if let Some(popup) = &self.popup
            && popup.progress_changed()
        {
            let _ =
                unsafe { InvalidateRect(Some(self.window), Some(&popup.timeline_rect()), false) };
        }
    }

    fn open(&mut self) -> Result<()> {
        if self.popup.is_some() {
            let _ = unsafe { SetForegroundWindow(self.window) };
            return Ok(());
        }
        let point = cursor();
        if self.extra_dim.is_some() {
            self.position_extra_dim()?;
        }
        unsafe {
            SetWindowPos(
                self.window,
                None,
                point.x,
                point.y,
                0,
                0,
                SWP_NOZORDER | SWP_NOSIZE | SWP_NOACTIVATE,
            )?;
        }
        let dpi = unsafe { GetDpiForWindow(self.window) }.max(96);
        let graphics = GdiPlus::start()?;
        let mut popup = Popup::new(dpi, self.settings.backdrop, self.settings.russian())?;
        self.blur_main = self.settings.backdrop == FROSTED && crate::frosted::enabled(FROSTED);
        popup.apply_theme(self.window, self.settings.backdrop, self.blur_main);
        self.gdiplus = Some(graphics);
        self.popup = Some(popup);
        self.refresh();
        self.place()?;
        unsafe {
            let _ = ShowWindow(self.window, SW_SHOW);
            let _ = SetForegroundWindow(self.window);
        }
        self.timer(REFRESH, 1000);
        self.displays.scan();
        self.request_media();
        self.invalidate();
        Ok(())
    }

    fn hide(&mut self) {
        flyout::close(self.window);
        self.menu = None;
        let Some(popup) = self.popup.take() else {
            return;
        };
        self.epoch = self.epoch.wrapping_add(1);
        self.media_pending = false;
        self.media_pressed = None;
        self.pending_seek = None;
        self.targets.clear();
        self.names.clear();
        self.timer(REFRESH, 0);
        self.timer(TIMELINE, 0);
        self.clear_tooltip();
        self.wallpaper.clear();
        unsafe {
            let _ = ShowWindow(self.window, SW_HIDE);
            if GetCapture() == self.window {
                let _ = ReleaseCapture();
            }
        }
        drop(popup);
        self.gdiplus = None;
    }

    fn place(&self) -> Result<()> {
        let Some(popup) = &self.popup else {
            return Ok(());
        };
        let monitor = unsafe { MonitorFromWindow(self.window, MONITOR_DEFAULTTONEAREST) };
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        unsafe { GetMonitorInfoW(monitor, &mut info).ok()? };
        let work = info.rcWork;
        let margin = paint::s(12.0, unsafe { GetDpiForWindow(self.window) }.max(96)) as i32;
        let width = popup.width().min(work.right - work.left);
        let height = popup
            .content_height()
            .min((work.bottom - work.top - margin * 2).max(1));
        let x = if work.left > info.rcMonitor.left {
            work.left + margin
        } else {
            work.right - width - margin
        };
        let y = if work.top > info.rcMonitor.top {
            work.top + margin
        } else {
            work.bottom - height - margin
        };
        unsafe {
            SetWindowPos(
                self.window,
                None,
                x.clamp(work.left, work.right - width),
                y.max(work.top),
                width,
                height,
                SWP_NOZORDER | SWP_NOACTIVATE,
            )
        }
    }

    fn paint(&mut self, print: Option<HDC>) -> Result<()> {
        let Some(popup) = &mut self.popup else {
            return Ok(());
        };
        let mut bounds = RECT::default();
        unsafe { GetClientRect(self.window, &mut bounds)? };
        let image = if self.blur_main {
            let mut screen = RECT::default();
            let _ = unsafe { GetWindowRect(self.window, &mut screen) };
            self.wallpaper
                .prepare(screen, unsafe { GetDpiForWindow(self.window) })
        } else {
            None
        };
        if let Some(dc) = print {
            return popup.paint(
                dc,
                bounds.right,
                bounds.bottom,
                true,
                image.as_deref(),
                None,
            );
        }
        let mut ps = PAINTSTRUCT::default();
        let dc = unsafe { BeginPaint(self.window, &mut ps) };
        let result = popup.paint(
            dc,
            bounds.right,
            bounds.bottom,
            false,
            image.as_deref(),
            Some(ps.rcPaint),
        );
        let _ = unsafe { EndPaint(self.window, &ps) };
        result
    }

    fn update_tray(&mut self) {
        let state = self.audio.master();
        let name = match state {
            Some((_, true)) => self.text("Volume: muted", "Громкость: выкл.").into(),
            Some((level, false)) => format!("{}{level}%", self.text("Volume: ", "Громкость: ")),
            None => self
                .text("No output device", "Нет устройства вывода")
                .into(),
        };
        self.tray.text(&name);
        self.tray.set_art(
            state.is_none_or(|(_, muted)| muted),
            Theme::load(true).light,
        );
        self.publish_tray();
    }

    fn publish_tray(&self) {
        let visible = self.tray.modify() || self.tray.add().is_ok();
        self.timer(TRAY_RETRY, if visible { 0 } else { 1000 });
    }

    fn tray_event(&mut self, message: u32) -> Result<()> {
        match message {
            WM_LBUTTONDBLCLK | WM_MBUTTONDBLCLK | WM_RBUTTONDBLCLK => {
                self.tray_double_click = true;
            }
            WM_LBUTTONUP | WM_MBUTTONUP | WM_RBUTTONUP
                if std::mem::take(&mut self.tray_double_click) => {}
            WM_LBUTTONUP => {
                let already_closed = self
                    .deactivated_by_tray
                    .take()
                    .is_some_and(|at| at.elapsed() < Duration::from_millis(300));
                if self.popup.is_some() {
                    self.hide();
                } else if !already_closed {
                    flyout::close(self.window);
                    return self.open();
                }
            }
            WM_MBUTTONUP => {
                flyout::close(self.window);
                return self.audio.toggle_master();
            }
            WM_RBUTTONUP => return self.tray_menu(),
            _ => {}
        }
        Ok(())
    }

    fn build_rows(&mut self) -> Vec<Entry> {
        let devices = self
            .audio
            .devices(self.text("Device", "Устройство"))
            .unwrap_or_default();
        let apps = self
            .audio
            .applications(
                self.text("System sounds", "Системные звуки"),
                self.text("Application", "Приложение"),
            )
            .unwrap_or_default();
        if self.popup.is_some()
            && self
                .battery_read
                .is_none_or(|last| last.elapsed() > Duration::from_secs(8))
        {
            self.battery_read = Some(Instant::now());
            let ids: Vec<_> = devices
                .iter()
                .filter(|row| row.glyph == "\u{e7f6}")
                .filter_map(|row| row.key.strip_prefix("dev:").map(str::to_owned))
                .collect();
            if ids.is_empty() {
                self.headsets.clear();
            } else {
                self.spawn(move || {
                    Work::Headsets(battery::read_headsets(ids.iter().map(String::as_str)))
                });
            }
        }
        let mut entries = vec![Entry::Media];
        let mut targets = vec![None];
        let mut names = Vec::new();
        for (index, group) in [devices, apps].into_iter().enumerate() {
            if index == 1 {
                separator(&mut entries, &mut targets);
            }
            if group.is_empty() {
                let note = if index == 0 {
                    self.text("No output devices", "Нет устройств вывода")
                } else {
                    self.text(
                        "No apps are playing audio",
                        "Сейчас ничего не воспроизводит звук",
                    )
                };
                entries.push(Entry::Note(note.into()));
                targets.push(None);
            }
            for data in group {
                let alias = self.settings.row_name(&data.key, String::new());
                names.push((
                    data.key.clone(),
                    data.name.clone(),
                    self.text("Volume", "Громкость").into(),
                    alias.clone(),
                ));
                if self.settings.hidden.contains_key(&data.key) {
                    continue;
                }
                let (level, muted) = data.control.state().unwrap_or_default();
                entries.push(Entry::Row(Row {
                    battery: self.headsets.get(&data.key).copied(),
                    key: data.key,
                    title: if alias.is_empty() { data.name } else { alias },
                    glyph: data.glyph,
                    icon_path: data.icon_path,
                    default: data.default,
                    toggle: false,
                    can_mute: true,
                    can_default: matches!(data.control, Control::Device { .. }),
                    level,
                    muted,
                }));
                targets.push(Some(Target::Audio(data.control)));
            }
        }
        let mut started = false;
        for display in self.displays.displays() {
            let key = format!("disp:{}", display.key);
            let original = display.label(self.settings.russian());
            let alias = self.settings.row_name(&key, String::new());
            names.push((
                key.clone(),
                original.clone(),
                self.text("Brightness", "Яркость").into(),
                alias.clone(),
            ));
            if self.settings.hidden.contains_key(&key) {
                continue;
            }
            if !started {
                separator(&mut entries, &mut targets);
                started = true;
            }
            entries.push(Entry::Row(Row {
                key,
                title: if alias.is_empty() { original } else { alias },
                glyph: "\u{e706}",
                icon_path: None,
                default: false,
                can_default: false,
                toggle: false,
                can_mute: false,
                level: display.percent(),
                muted: false,
                battery: None,
            }));
            targets.push(Some(Target::Display(display)));
        }
        let mut started = false;
        for (control, key, label, glyph) in [
            (
                GammaControl::Filter,
                "blue:filter",
                self.text("Blue light filter", "Фильтр синего света"),
                "\u{e708}",
            ),
            (
                GammaControl::Dim,
                "blue:dim",
                self.text("Dimming", "Затемнение"),
                "\u{ec8a}",
            ),
        ] {
            let alias = self.settings.row_name(key, String::new());
            names.push((
                key.into(),
                label.into(),
                self.text("Brightness", "Яркость").into(),
                alias.clone(),
            ));
            if self.settings.hidden.contains_key(key) {
                continue;
            }
            if !started {
                separator(&mut entries, &mut targets);
                started = true;
            }
            let (level, on) = self.displays.gamma_state(control);
            entries.push(Entry::Row(Row {
                key: key.into(),
                title: if alias.is_empty() {
                    label.into()
                } else {
                    alias
                },
                glyph,
                icon_path: None,
                default: false,
                can_default: false,
                toggle: false,
                can_mute: true,
                level,
                muted: !on,
                battery: None,
            }));
            targets.push(Some(Target::Gamma(control)));
        }
        let label = self.text("Extra dim", "Сверхзатемнение");
        let alias = self.settings.row_name(EXTRA_DIM_KEY, String::new());
        names.push((
            EXTRA_DIM_KEY.into(),
            label.into(),
            self.text("Brightness", "Яркость").into(),
            alias.clone(),
        ));
        if !self.settings.hidden.contains_key(EXTRA_DIM_KEY) {
            if !started {
                separator(&mut entries, &mut targets);
            }
            entries.push(Entry::Row(Row {
                key: EXTRA_DIM_KEY.into(),
                title: if alias.is_empty() {
                    label.into()
                } else {
                    alias
                },
                glyph: "\u{ec8a}",
                icon_path: None,
                default: false,
                can_default: false,
                can_mute: true,
                toggle: true,
                level: 0,
                muted: self.extra_dim.is_none(),
                battery: None,
            }));
            targets.push(Some(Target::ExtraDim));
        }
        self.names = names;
        self.targets = targets;
        entries
    }

    fn refresh(&mut self) {
        let Some(popup) = &self.popup else { return };
        if popup.drag.is_some() || popup.seek.is_some() {
            return;
        }
        let previous = popup.content_height();
        let entries = self.build_rows();
        let popup = self.popup.as_mut().unwrap();
        if popup.entries == entries {
            return;
        }
        popup.replace_entries(entries);
        if previous != popup.content_height() && unsafe { IsWindowVisible(self.window) }.as_bool() {
            let _ = self.place();
        }
        self.scroll(0);
        self.invalidate();
    }

    fn client_height(&self) -> i32 {
        let mut rect = RECT::default();
        let _ = unsafe { GetClientRect(self.window, &mut rect) };
        rect.bottom.max(1)
    }

    fn scroll(&mut self, delta: i32) {
        let height = self.client_height();
        if let Some(popup) = &mut self.popup {
            let next = (popup.scroll + delta).clamp(0, (popup.content_height() - height).max(0));
            if popup.scroll != next {
                popup.scroll = next;
                popup.hover = None;
                self.invalidate();
            }
        }
    }

    fn value(&mut self, index: usize, level: u32) -> Result<()> {
        let Some(Entry::Row(row)) = self
            .popup
            .as_mut()
            .and_then(|popup| popup.entries.get_mut(index))
        else {
            return Ok(());
        };
        if row.level == level {
            return Ok(());
        }
        let unmute = row.muted && level > 0;
        match self.targets[index].as_ref().unwrap() {
            Target::Audio(control) => {
                control.set_volume(level)?;
                if unmute {
                    control.toggle_mute()?;
                }
            }
            Target::Display(display) => self.displays.set_brightness(display, level),
            Target::ExtraDim => return Ok(()),
            Target::Gamma(channel) => {
                self.displays.set_gamma(*channel, level);
                if unmute {
                    self.displays.set_gamma_on(*channel, true);
                }
            }
        }
        if unmute {
            row.muted = false;
        }
        row.level = level;
        self.invalidate();
        Ok(())
    }

    fn down(&mut self, x: i32, y: i32) -> Result<()> {
        self.clear_tooltip();
        let height = self.client_height();
        let Some(popup) = &mut self.popup else {
            return Ok(());
        };
        popup.media_focus = None;
        if x >= popup.width() - popup.width_scrollbar() && popup.content_height() > height {
            let delta = y * (popup.content_height() - height) / height - popup.scroll;
            self.scroll(delta);
            return Ok(());
        }
        let Some((index, part)) = popup.hit(x, y) else {
            return Ok(());
        };
        match part {
            Part::Icon => {
                if matches!(self.targets[index], Some(Target::ExtraDim)) {
                    self.set_extra_dim(self.extra_dim.is_none())?;
                    self.refresh();
                    return Ok(());
                }
                if let Some(Entry::Row(row)) = popup.entries.get_mut(index) {
                    match self.targets[index].as_ref().unwrap() {
                        Target::Audio(control) => control.toggle_mute()?,
                        Target::Gamma(channel) => self.displays.set_gamma_on(*channel, row.muted),
                        Target::Display(_) | Target::ExtraDim => {}
                    }
                    row.muted = !row.muted;
                }
                self.invalidate();
            }
            Part::Title => {
                if let Some(Target::Audio(control)) = self.targets[index].as_ref() {
                    control.make_default()?;
                }
                self.refresh();
            }
            Part::Slider => {
                popup.drag = Some(index);
                let value = popup.slider_value(x);
                unsafe { SetCapture(self.window) };
                self.value(index, value)?;
            }
            Part::Media(action) => self.media_pressed = Some(action),
            Part::Timeline => {
                popup.seek = popup.seek_value(x);
                unsafe { SetCapture(self.window) };
                self.invalidate();
            }
        }
        Ok(())
    }

    fn pointer(&mut self, x: i32, y: i32) -> Result<()> {
        let Some(popup) = &mut self.popup else {
            return Ok(());
        };
        if popup.seek.is_some() {
            popup.seek = popup.seek_value(x);
            self.invalidate();
        } else if let Some(index) = popup.drag {
            let target = popup.slider_value(x);
            self.value(index, target)?;
        } else {
            let hover = popup.hit(x, y);
            if popup.hover != hover {
                popup.hover = hover;
                self.invalidate();
                self.clear_tooltip();
                if matches!(hover, Some((_, Part::Media(_) | Part::Timeline))) {
                    self.timer(MEDIA_TIP, 500);
                }
            }
            unsafe {
                if let Ok(cursor) =
                    LoadCursorW(None, if hover.is_some() { IDC_HAND } else { IDC_ARROW })
                {
                    SetCursor(Some(cursor));
                }
                let mut event = TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: self.window,
                    dwHoverTime: 0,
                };
                let _ = TrackMouseEvent(&mut event);
            }
        }
        Ok(())
    }

    fn clear_tooltip(&mut self) {
        self.timer(MEDIA_TIP, 0);
        self.tooltip = None;
    }

    fn show_tooltip(&mut self) -> Result<()> {
        self.clear_tooltip();
        let Some(popup) = &self.popup else {
            return Ok(());
        };
        let Some((_, part)) = popup.hover else {
            return Ok(());
        };
        let Some(track) = &popup.track else {
            return Ok(());
        };
        if popup.seek.is_some() {
            return Ok(());
        }
        let label = match part {
            Part::Media(MediaAction::Previous) if track.can_execute(MediaAction::Previous) => {
                self.text("Previous track", "Предыдущий трек")
            }
            Part::Media(MediaAction::Next) if track.can_execute(MediaAction::Next) => {
                self.text("Next track", "Следующий трек")
            }
            Part::Media(MediaAction::PlayPause) if track.can_execute(MediaAction::PlayPause) => {
                if track.playing {
                    self.text("Pause", "Пауза")
                } else {
                    self.text("Play", "Воспроизвести")
                }
            }
            Part::Timeline if track.can_seek() => self.text("Seek playback", "Перемотка"),
            _ => return Ok(()),
        };
        let theme = Theme::load(self.settings.backdrop == FROSTED);
        let color =
            |argb: u32| ((argb & 0xff) << 16 | (argb & 0xff00) | ((argb >> 16) & 0xff)) as usize;
        let tip = OwnedWindow(unsafe {
            CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                TOOLTIPS_CLASSW,
                PCWSTR::null(),
                WS_POPUP | WINDOW_STYLE(TTS_NOPREFIX),
                0,
                0,
                0,
                0,
                Some(self.window),
                None,
                None,
                None,
            )?
        });
        let mut label: Vec<_> = label.encode_utf16().chain([0]).collect();
        let tool = TTTOOLINFOW {
            cbSize: size_of::<TTTOOLINFOW>() as u32,
            hwnd: self.window,
            uFlags: TTF_TRACK | TTF_ABSOLUTE,
            uId: 1,
            lpszText: windows::core::PWSTR(label.as_mut_ptr()),
            ..Default::default()
        };
        let pointer = LPARAM((&raw const tool) as isize);
        let point = cursor();
        let position = (point.x as u16 as u32) | ((point.y.saturating_add(19) as u16 as u32) << 16);
        unsafe {
            SendMessageW(
                tip.0,
                TTM_SETTIPBKCOLOR,
                Some(WPARAM(color(theme.base(self.settings.backdrop)))),
                None,
            );
            SendMessageW(
                tip.0,
                TTM_SETTIPTEXTCOLOR,
                Some(WPARAM(color(theme.fg))),
                None,
            );
            SendMessageW(tip.0, TTM_ADDTOOLW, None, Some(pointer));
            SendMessageW(
                tip.0,
                TTM_TRACKPOSITION,
                None,
                Some(LPARAM(position as isize)),
            );
            SendMessageW(tip.0, TTM_TRACKACTIVATE, Some(WPARAM(1)), Some(pointer));
        }
        self.tooltip = Some((tip, label));
        Ok(())
    }

    fn up(&mut self, x: i32, y: i32) {
        let Some(popup) = &mut self.popup else { return };
        if popup.seek.is_some() {
            let target = popup.seek_value(x);
            popup.seek = None;
            let _ = unsafe { ReleaseCapture() };
            if let Some(target) = target {
                self.execute_media(None, Some(target));
            }
        } else if popup.drag.take().is_some() {
            let _ = unsafe { ReleaseCapture() };
            self.invalidate();
        } else if let Some(action) = self.media_pressed.take()
            && popup.hit(x, y) == Some((0, Part::Media(action)))
        {
            self.execute_media(Some(action), None);
        }
    }

    fn wheel(&mut self, x: i32, y: i32, delta: i32) -> Result<()> {
        let Some(popup) = &self.popup else {
            return Ok(());
        };
        if popup.seek.is_some() {
            return Ok(());
        }
        let index = popup.row_at(y);
        let entry = index.and_then(|i| popup.entries.get(i));
        if unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0
            || x < popup.side_margin()
            || x >= popup.width() - popup.side_margin()
            || matches!(
                entry,
                Some(Entry::Media | Entry::Row(Row { toggle: true, .. }))
            )
        {
            self.scroll(-delta.signum() * popup.scroll_step());
        } else if let (Some(i), Some(Entry::Row(row))) = (index, entry) {
            self.value(
                i,
                (row.level as i32 + delta.signum() * 2).clamp(0, 100) as u32,
            )?;
        }
        Ok(())
    }

    fn keyboard(&mut self, key: u16) {
        if key == VK_ESCAPE.0 {
            self.hide();
            return;
        }
        if matches!(VIRTUAL_KEY(key), VK_PRIOR | VK_NEXT) {
            let height = self.client_height();
            if let Some(popup) = &mut self.popup {
                popup.media_focus = None;
            }
            self.scroll(if key == VK_PRIOR.0 { -height } else { height });
            return;
        }
        let Some(popup) = &mut self.popup else { return };
        let Some(track) = popup.track.as_ref() else {
            return;
        };
        let mut enabled = MEDIA_BUTTONS
            .into_iter()
            .filter(|action| track.can_execute(*action))
            .map(Part::Media)
            .collect::<Vec<_>>();
        if track.can_seek() {
            enabled.push(Part::Timeline);
        }
        if enabled.is_empty() {
            return;
        }
        let focus = popup
            .media_focus
            .and_then(|focus| enabled.iter().position(|part| *part == focus));
        match VIRTUAL_KEY(key) {
            VK_TAB => {
                let backwards = (unsafe { GetKeyState(VK_SHIFT.0 as i32) }) < 0;
                let next = match (focus, backwards) {
                    (Some(i), false) => (i + 1) % enabled.len(),
                    (Some(i), true) => (i + enabled.len() - 1) % enabled.len(),
                    (None, false) => 0,
                    (None, true) => enabled.len() - 1,
                };
                popup.media_focus = Some(enabled[next]);
                popup.scroll = 0;
            }
            VK_SPACE | VK_RETURN => {
                if let Some(Part::Media(action)) = popup.media_focus {
                    self.execute_media(Some(action), None);
                }
            }
            VK_LEFT | VK_RIGHT | VK_HOME | VK_END if popup.media_focus == Some(Part::Timeline) => {
                let target = match VIRTUAL_KEY(key) {
                    VK_HOME => track.start,
                    VK_END => track.end,
                    VK_LEFT => track.position().saturating_sub(50_000_000),
                    _ => track.position().saturating_add(50_000_000),
                };
                let target = track.clamp_seek(target);
                self.execute_media(None, Some(target));
            }
            _ => {}
        }
        self.invalidate();
    }
}

fn separator(items: &mut Vec<Entry>, targets: &mut Vec<Option<Target>>) {
    items.push(Entry::Separator);
    targets.push(None);
}

impl App {
    fn spawn(&self, task: impl FnOnce() -> Work + Send + 'static) {
        let tx = self.work.0.clone();
        let handle = self.window.0 as isize;
        std::thread::spawn(move || {
            let _com = ComApartment::new().ok();
            if tx.send(task()).is_ok() {
                let _ = unsafe {
                    PostMessageW(Some(HWND(handle as _)), WORK_READY, WPARAM(0), LPARAM(0))
                };
            }
        });
    }

    fn request_media(&mut self) {
        if self.popup.is_none() || self.media_pending {
            return;
        }
        let epoch = self.epoch;
        self.media_pending = true;
        self.spawn(move || Work::Media(epoch, WindowsMedia::new().read(false).unwrap_or_default()));
    }

    fn execute_media(&mut self, action: Option<MediaAction>, seek: Option<i64>) {
        let Some(track) = self.media_track.clone() else {
            return;
        };
        if let Some(target) = seek {
            self.pending_seek = Some((track.clone(), target, Instant::now()));
            if let Some(popup) = &mut self.popup {
                popup.track = Some(track.with_projected_position(target));
            }
            self.invalidate();
        }
        let epoch = self.epoch;
        self.media_pending = true;
        self.spawn(move || {
            if let Some(action) = action {
                let _ = track.execute(action);
            }
            if let Some(target) = seek {
                let _ = track.seek(target);
            }
            Work::Media(epoch, WindowsMedia::new().read(false).unwrap_or_default())
        });
    }

    fn update_battery_timer(&mut self) {
        if self.settings.show_battery() {
            self.timer(BATTERY, 5000);
            self.scan_battery();
        } else {
            self.timer(BATTERY, 0);
            self.timer(PLACEMENT, 0);
            self.battery_tray.clear();
            self.wireless.clear();
            self.placement = None;
        }
    }

    fn scan_battery(&mut self) {
        if self.battery_pending {
            return;
        }
        self.battery_pending = true;
        self.spawn(|| Work::Wireless(battery::read_connected().unwrap_or_default()));
    }

    fn query_placement(&mut self) {
        if self.placement_pending || self.wireless.is_empty() {
            return;
        }
        self.placement_pending = true;
        self.spawn(|| Work::Placement(battery::find_placement()));
    }

    fn apply_battery(&mut self) {
        self.battery_tray
            .apply(&self.wireless, self.placement, Theme::load(true).light);
    }

    fn finished_work(&mut self) {
        while let Ok(result) = self.work.1.try_recv() {
            match result {
                Work::Media(epoch, track) if epoch == self.epoch => {
                    self.media_pending = false;
                    if let Some(popup) = &mut self.popup {
                        let changed = match (&popup.track, &track) {
                            (Some(previous), Some(next)) => !previous.same_appearance(next),
                            (None, None) => false,
                            _ => true,
                        };
                        let keep =
                            self.pending_seek
                                .as_ref()
                                .is_some_and(|(previous, target, sent)| {
                                    sent.elapsed() < Duration::from_secs(3)
                                        && track.as_ref().is_some_and(|fresh| {
                                            fresh.same_track(previous)
                                                && fresh.reported_position.abs_diff(*target)
                                                    > 10_000_000
                                        })
                                });
                        if !keep {
                            self.pending_seek = None;
                            popup.track = track.clone();
                        }
                        let moving = track
                            .as_ref()
                            .is_some_and(|track| track.playing && track.has_timeline());
                        self.timer(TIMELINE, if moving { 33 } else { 0 });
                        if changed {
                            self.invalidate();
                        } else {
                            self.invalidate_timeline();
                        }
                    }
                    self.media_track = track;
                }
                Work::Media(..) => {}
                Work::Headsets(levels) => {
                    self.headsets = levels;
                    self.refresh();
                }
                Work::Wireless(levels) => {
                    self.battery_pending = false;
                    if self.settings.show_battery() {
                        self.wireless = levels;
                        self.timer(PLACEMENT, if self.wireless.is_empty() { 0 } else { 1000 });
                        self.query_placement();
                        self.apply_battery();
                    }
                }
                Work::Placement(placement) => {
                    self.placement_pending = false;
                    self.placement = placement;
                    if self.settings.show_battery() {
                        self.apply_battery();
                    }
                }
            }
        }
    }

    fn tray_icon_contains(&self, point: POINT) -> bool {
        let id = NOTIFYICONIDENTIFIER {
            cbSize: size_of::<NOTIFYICONIDENTIFIER>() as u32,
            hWnd: self.window,
            uID: TRAY_ID,
            ..Default::default()
        };
        unsafe { Shell_NotifyIconGetRect(&id) }.is_ok_and(|r| {
            point.x >= r.left && point.x < r.right && point.y >= r.top && point.y < r.bottom
        })
    }

    fn tray_menu(&mut self) -> Result<()> {
        self.hide();
        let hidden_keys: Vec<_> = self
            .settings
            .hidden
            .iter()
            .map(|(key, name)| (key.clone(), name.clone()))
            .collect();
        let mut hidden: Vec<_> = hidden_keys
            .iter()
            .enumerate()
            .map(|(index, (key, name))| {
                let name = self.settings.row_name(key, name.clone());
                let (prefix, suffix) = (self.text("Show “", "Показать «"), self.text("”", "»"));
                MenuEntry::action(100 + index as u32, format!("{prefix}{name}{suffix}"))
            })
            .collect();
        if hidden.is_empty() {
            hidden.push(
                MenuEntry::action(0, self.text("No hidden sliders", "Нет скрытых"))
                    .with_enabled(false),
            );
        } else {
            hidden.extend([
                MenuEntry::Separator,
                MenuEntry::action(4, self.text("Show all", "Показать все")),
            ]);
        }
        let prefs = vec![
            MenuEntry::submenu(
                self.text("Language", "Язык"),
                vec![
                    MenuEntry::action(6, "Русский").with_check(self.settings.russian()),
                    MenuEntry::action(7, "English").with_check(!self.settings.russian()),
                ],
            ),
            MenuEntry::action(8, self.text("Slider names…", "Названия ползунков…")),
            MenuEntry::action(9, self.text("Keyboard shortcut…", "Горячая клавиша…")),
            MenuEntry::Separator,
            MenuEntry::action(10, self.text("Background: Mica", "Фон: Mica"))
                .with_check(self.settings.backdrop == MICA),
            MenuEntry::action(11, self.text("Background: Acrylic", "Фон: Acrylic"))
                .with_check(self.settings.backdrop == ACRYLIC),
            MenuEntry::action(
                12,
                self.text("Background: Frosted Glass", "Фон: Матовое стекло"),
            )
            .with_check(self.settings.backdrop == FROSTED),
            MenuEntry::Separator,
            MenuEntry::action(
                13,
                self.text(
                    "Show battery on the taskbar",
                    "Показывать заряд на панели задач",
                ),
            )
            .with_check(self.settings.show_battery()),
            MenuEntry::action(
                14,
                self.text("Run at Windows startup", "Запускать вместе с Windows"),
            )
            .with_check(settings::autostart_enabled()),
        ];
        let entries = vec![
            MenuEntry::action(1, self.text("Sound settings", "Параметры звука")),
            MenuEntry::action(
                2,
                self.text("Windows volume mixer", "Микшер громкости Windows"),
            ),
            MenuEntry::action(3, self.text("Android remote…", "Пульт Android…")),
            MenuEntry::Separator,
            MenuEntry::submenu(self.text("Hidden", "Скрытые"), hidden),
            MenuEntry::submenu(self.text("Settings", "Настройки"), prefs),
            MenuEntry::Separator,
            MenuEntry::action(15, self.text("Exit", "Выход")),
        ];
        let point = cursor();
        unsafe {
            SetWindowPos(
                self.window,
                None,
                point.x,
                point.y,
                0,
                0,
                SWP_NOZORDER | SWP_NOSIZE | SWP_NOACTIVATE,
            )?;
        }
        let dpi = unsafe { GetDpiForWindow(self.window) }.max(96);
        flyout::show(
            self.window,
            flyout::Placement::Tray(point),
            dpi,
            self.settings.backdrop,
            entries,
        )?;
        self.menu = Some(MenuContext::Tray(hidden_keys));
        Ok(())
    }

    fn row_menu(&mut self, x: i32, y: i32) -> Result<()> {
        let Some(popup) = &self.popup else {
            return Ok(());
        };
        let Some(Entry::Row(row)) = popup.row_at(y).and_then(|i| popup.entries.get(i)) else {
            return Ok(());
        };
        let key = row.key.clone();
        let original = self
            .names
            .iter()
            .find(|item| item.0 == key)
            .map_or_else(|| row.title.clone(), |item| item.1.clone());
        let title = format!(
            "{}{}{}",
            self.text("Hide “", "Скрыть «"),
            row.title,
            self.text("”", "»")
        );
        let mut point = POINT { x, y };
        unsafe {
            let _ = ClientToScreen(self.window, &mut point);
        }
        let dpi = unsafe { GetDpiForWindow(self.window) }.max(96);
        flyout::show(
            self.window,
            flyout::Placement::At(point),
            dpi,
            self.settings.backdrop,
            vec![MenuEntry::action(1, title)],
        )?;
        self.menu = Some(MenuContext::Row(key, original));
        Ok(())
    }

    fn menu_closed(&mut self, id: usize, lost_focus: bool) -> Result<()> {
        match self.menu.take() {
            Some(MenuContext::Row(key, original)) => {
                if lost_focus {
                    self.hide();
                } else if id == 1 {
                    self.settings.hidden.insert(key.clone(), original);
                    if let Err(error) = self.settings.save_hidden() {
                        self.settings.hidden.remove(&key);
                        return Err(error);
                    }
                    if key == EXTRA_DIM_KEY {
                        self.set_extra_dim(false)?;
                    }
                    self.refresh();
                }
            }
            Some(MenuContext::Tray(hidden_keys)) => match id {
                1 => open_settings(w!("ms-settings:sound"))?,
                2 => open_settings(w!("ms-settings:apps-volume"))?,
                3 => self.android_settings(),
                4 => {
                    self.settings.hidden.clear();
                    self.settings.save_hidden()?;
                }
                6..=7 => {
                    self.settings.change_language(id == 6)?;
                    self.update_tray();
                }
                8 => self.slider_names(),
                9 => self.shortcut_dialog(),
                10..=12 => self
                    .settings
                    .change_backdrop([MICA, ACRYLIC, FROSTED][id - 10])?,
                13 => {
                    self.settings
                        .set_show_battery(!self.settings.show_battery())?;
                    self.update_battery_timer();
                }
                14 => settings::toggle_autostart()?,
                15 => unsafe { PostQuitMessage(0) },
                _ if id >= 100 && id - 100 < hidden_keys.len() => {
                    self.settings.hidden.remove(&hidden_keys[id - 100].0);
                    self.settings.save_hidden()?;
                }
                _ => {}
            },
            None => {}
        }
        Ok(())
    }
    fn remote_events(&mut self) {
        while let Some(event) = self.remote.as_ref().and_then(Remote::next_event) {
            match event {
                RemoteEvent::Command(request) => request.fulfill(self),
                RemoteEvent::Pairing(request) if request.alive() => {
                    let accept = remote::pair_dialog(
                        self.window,
                        self.settings.backdrop,
                        self.settings.russian(),
                        &request,
                    );
                    request.approve(accept);
                }
                RemoteEvent::Pairing(request) => request.approve(false),
            }
        }
    }

    fn android_settings(&mut self) {
        if let Some(mut remote) = self.remote.take() {
            remote::settings_dialog(
                self.window,
                self.settings.backdrop,
                self.settings.russian(),
                &mut remote,
                |request| request.fulfill(self),
            );
            self.remote = Some(remote);
        }
    }

    fn slider_names(&mut self) {
        self.build_rows();
        let choices = std::mem::take(&mut self.names);
        self.targets.clear();
        crate::dialogs::slider_name_dialog(
            self.window,
            self.settings.backdrop,
            self.settings.russian(),
            &choices,
            |id, name| self.settings.set_row_name(id, name).is_ok(),
        );
    }

    fn shortcut_dialog(&mut self) {
        let current = self.settings.packed_shortcut();
        crate::dialogs::shortcut_dialog(
            self.window,
            self.settings.backdrop,
            self.settings.russian(),
            current,
            current != 0 && !self.hotkey_registered,
            |updated| self.apply_shortcut(updated),
        );
    }

    fn apply_shortcut(&mut self, packed: u32) -> std::result::Result<(), String> {
        if packed == self.settings.packed_shortcut() && self.hotkey_registered {
            return Ok(());
        }
        let save_error = self
            .text(
                "Could not save the shortcut.",
                "Не удалось сохранить горячую клавишу.",
            )
            .to_owned();
        let unavailable = self
            .text(
                "This shortcut is already in use.",
                "Эта комбинация уже используется.",
            )
            .to_owned();
        if self.hotkey_registered {
            let _ = unsafe { UnregisterHotKey(Some(self.window), HOTKEY_ID) };
            self.hotkey_registered = false;
        }
        if let Some((mods, key)) = settings::shortcut(packed) {
            if unsafe { RegisterHotKey(Some(self.window), HOTKEY_ID, mods, key) }.is_err() {
                self.register_shortcut();
                return Err(unavailable);
            }
            self.hotkey_registered = true;
        }
        if self.settings.set_shortcut(packed).is_err() {
            self.register_shortcut();
            return Err(save_error);
        }
        Ok(())
    }
}

impl RemoteControls for App {
    fn audio(&mut self, action: VolumeAction) -> Option<RemoteAudio> {
        match action {
            VolumeAction::Read => {}
            VolumeAction::Set(value) => self.audio.set_master(value).ok()?,
            VolumeAction::ToggleMute => self.audio.toggle_master().ok()?,
        }
        let (value, muted) = self.audio.master()?;
        Some(RemoteAudio { value, muted })
    }

    fn set_brightness(&mut self, id: &str, value: u8) -> bool {
        let Some(display) = self
            .displays
            .displays()
            .into_iter()
            .find(|display| display.key == id)
        else {
            return false;
        };
        self.displays.set_brightness(&display, u32::from(value));
        true
    }

    fn displays(&mut self) -> Vec<RemoteDisplay> {
        self.displays.scan();
        self.displays
            .displays()
            .into_iter()
            .map(|display| RemoteDisplay {
                value: display.percent() as i32,
                name: display.label(self.settings.russian()),
                id: display.key,
            })
            .collect()
    }

    fn media(&mut self, action: Option<RemoteMediaAction>) -> (Option<RemoteMedia>, bool) {
        let reader = WindowsMedia::new();
        let Some(mut track) = reader.read(true).unwrap_or_default() else {
            return (None, false);
        };
        let performed = match action {
            None => true,
            Some(RemoteMediaAction::Previous) => {
                track.execute(MediaAction::Previous).unwrap_or(false)
            }
            Some(RemoteMediaAction::Next) => track.execute(MediaAction::Next).unwrap_or(false),
            Some(RemoteMediaAction::Toggle) => {
                track.execute(MediaAction::PlayPause).unwrap_or(false)
            }
            Some(RemoteMediaAction::Play) => track.set_playing(true).unwrap_or(false),
            Some(RemoteMediaAction::Pause) => track.set_playing(false).unwrap_or(false),
            Some(RemoteMediaAction::Seek(position)) if position >= 0 => track
                .seek(track.start.saturating_add(position.saturating_mul(10_000)))
                .unwrap_or(false),
            Some(RemoteMediaAction::Seek(_)) => false,
        };
        if action.is_some()
            && let Some(fresh) = reader.read(true).unwrap_or_default()
        {
            track = fresh;
        }
        if !track.playing && !track.paused {
            return (None, performed);
        }
        let media = RemoteMedia {
            playing: track.playing,
            duration: (track.end - track.start).max(0) / 10_000,
            position: (track.position() - track.start).max(0) / 10_000,
            seek: track.can_seek(),
            toggle: track.can_execute(MediaAction::PlayPause),
            previous: track.can_execute(MediaAction::Previous),
            next: track.can_execute(MediaAction::Next),
            title: track.title,
            artist: track.artist,
        };
        (Some(media), performed)
    }
}

impl Drop for App {
    fn drop(&mut self) {
        self.hide();
        let _ = unsafe { UnregisterHotKey(Some(self.window), HOTKEY_ID) };
    }
}

enum MenuContext {
    Tray(Vec<(String, String)>),
    Row(String, String),
}
fn open_settings(uri: PCWSTR) -> Result<()> {
    let result = unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            uri,
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    if result.0 as isize <= 32 {
        return Err(Error::from_thread());
    }
    Ok(())
}

fn cursor() -> POINT {
    let mut point = POINT::default();
    let _ = unsafe { GetCursorPos(&mut point) };
    point
}

unsafe extern "system" fn dim_window_proc(
    window: HWND,
    message: u32,
    w: WPARAM,
    l: LPARAM,
) -> LRESULT {
    unsafe { DefWindowProcW(window, message, w, l) }
}

unsafe extern "system" fn window_proc(window: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if message == WM_NCCALCSIZE && w.0 != 0 {
        return LRESULT(0);
    }
    if message == WM_NCHITTEST {
        return LRESULT(HTCLIENT as isize);
    }
    if message == WM_ERASEBKGND {
        return LRESULT(1);
    }
    let response = APP.with(|app| {
        let mut state = app.try_borrow_mut().ok()?;
        let app = state.as_mut()?;
        if app.window != window {
            return None;
        }
        let (x, y) = (l.0 as i16 as i32, (l.0 >> 16) as i16 as i32);
        Some(match message {
            OPEN => app.open(),
            WM_CLOSE => {
                app.hide();
                Ok(())
            }
            WM_PRINT | WM_PRINTCLIENT if w.0 != 0 => app.paint(Some(HDC(w.0 as _))),
            WM_PAINT if app.popup.is_some() => app.paint(None),
            flyout::FLYOUT_CLOSED => app.menu_closed(w.0, l.0 != 0),
            WM_ACTIVATE if w.0 & 0xffff == WA_INACTIVE as usize && !flyout::is_open(window) => {
                if app.popup.is_some() && app.tray_icon_contains(cursor()) {
                    app.deactivated_by_tray = Some(Instant::now());
                }
                app.hide();
                Ok(())
            }
            TRAY => app.tray_event(l.0 as u32),
            WM_HOTKEY if app.popup.is_some() => {
                app.hide();
                Ok(())
            }
            WM_HOTKEY => app.open(),
            WM_LBUTTONDOWN => app.down(x, y),
            WM_RBUTTONDOWN => app.row_menu(x, y),
            WM_MOUSEMOVE => app.pointer(x, y),
            WM_LBUTTONUP => {
                app.up(x, y);
                Ok(())
            }
            WM_MOUSELEAVE => {
                app.clear_tooltip();
                if let Some(popup) = &mut app.popup {
                    popup.hover = None;
                    app.invalidate();
                }
                Ok(())
            }
            WM_MOUSEWHEEL => {
                let mut point = POINT { x, y };
                let _ = unsafe { ScreenToClient(window, &mut point) };
                app.wheel(point.x, point.y, (w.0 >> 16) as i16 as i32)
            }
            WM_KEYDOWN => {
                app.keyboard(w.0 as u16);
                Ok(())
            }
            WM_CAPTURECHANGED => {
                if let Some(popup) = &mut app.popup {
                    popup.drag = None;
                    popup.seek = None;
                }
                Ok(())
            }
            WM_TIMER if w.0 == REFRESH => {
                app.refresh();
                app.request_media();
                Ok(())
            }
            WM_TIMER if w.0 == TIMELINE => {
                app.invalidate_timeline();
                Ok(())
            }
            WM_TIMER if w.0 == BATTERY => {
                app.scan_battery();
                Ok(())
            }
            WM_TIMER if w.0 == PLACEMENT => {
                app.query_placement();
                Ok(())
            }
            WM_TIMER if w.0 == TRAY_RETRY => {
                app.publish_tray();
                Ok(())
            }
            WM_TIMER if w.0 == MEDIA_TIP => app.show_tooltip(),
            WORK_READY => {
                app.finished_work();
                Ok(())
            }
            remote::REMOTE_EVENT => {
                app.remote_events();
                Ok(())
            }
            MASTER_CHANGED => {
                app.update_tray();
                app.refresh();
                Ok(())
            }
            DEVICES_CHANGED => {
                app.audio.refresh_master();
                app.update_tray();
                app.refresh();
                Ok(())
            }
            DISPLAY_CHANGED => {
                app.refresh();
                Ok(())
            }
            WALLPAPER_READY => {
                app.invalidate();
                Ok(())
            }
            WM_POWERBROADCAST
                if w.0 == PBT_APMRESUMEAUTOMATIC as usize
                    || w.0 == PBT_APMRESUMESUSPEND as usize =>
            {
                app.displays.invalidate();
                Ok(())
            }
            WM_DISPLAYCHANGE => {
                app.displays.invalidate();
                let result = app.position_extra_dim();
                app.wallpaper.clear();
                app.query_placement();
                result
            }
            WM_SETTINGCHANGE | WM_THEMECHANGED | WM_DWMCOLORIZATIONCOLORCHANGED => {
                app.blur_main =
                    app.settings.backdrop == FROSTED && crate::frosted::enabled(FROSTED);
                if let Some(popup) = &mut app.popup {
                    popup.apply_theme(window, app.settings.backdrop, app.blur_main);
                }
                app.wallpaper.clear();
                app.update_tray();
                app.apply_battery();
                app.invalidate();
                Ok(())
            }
            msg if msg == app.taskbar_message && msg != 0 => {
                app.publish_tray();
                app.battery_tray.taskbar_created();
                app.query_placement();
                Ok(())
            }
            _ => return None,
        })
    });
    if let Some(result) = response {
        if let Err(error) = result {
            show_error(&error.to_string());
        }
        LRESULT(0)
    } else {
        unsafe { DefWindowProcW(window, message, w, l) }
    }
}
