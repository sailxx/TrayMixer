use std::{
    cell::{Cell, RefCell},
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
            Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW},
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
    dialogs::{self, SettingsDialog},
    display::{DISPLAY_CHANGED, Display, DisplayService, GammaControl},
    flyout::{self, Entry as MenuEntry},
    frosted::{FrostedWallpaper, WALLPAPER_READY},
    media::{MediaAction, MediaTrack, WindowsMedia},
    motion::Tween,
    paint::{self, ACRYLIC, ExtractedIcon, FROSTED, GdiPlus, MICA, SOLID, Theme},
    popup::{DIM_KEY, EXTRA_DIM_KEY, Entry, MEDIA_BUTTONS, Part, Popup, Row},
    remote::{
        self, DialogEvent, PairingRequest, Remote, RemoteAudio, RemoteControls, RemoteDialog,
        RemoteDisplay, RemoteEvent, RemoteMedia, RemoteMediaAction, VolumeAction,
    },
    settings::{self, Settings},
};

const CLASS: PCWSTR = w!("TrayMixer.Rust.Window");
const STYLE: WINDOW_STYLE = WINDOW_STYLE(WS_POPUP.0 | WS_BORDER.0);
const DIM_CLASS: PCWSTR = w!("TrayMixer.ExtraDim");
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
const TRAY_FOCUS: usize = 7;
const MOTION: usize = 8;
const RESIZE_MS: u64 = 200;
const OPEN_MS: u64 = 160;
const CLOSE_MS: u64 = 125;
const TRAY_RELEASE_GRACE: Duration = Duration::from_millis(180);
const HOTKEY_ID: i32 = 1;

fn animations_enabled(preference: Option<bool>) -> bool {
    let mut contrast = HIGHCONTRASTW {
        cbSize: size_of::<HIGHCONTRASTW>() as u32,
        ..Default::default()
    };
    unsafe {
        SystemParametersInfoW(
            SPI_GETHIGHCONTRAST,
            contrast.cbSize,
            Some(std::ptr::from_mut(&mut contrast).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
        .is_ok()
            && contrast.dwFlags.0 & HCF_HIGHCONTRASTON.0 == 0
            && preference.unwrap_or_else(|| {
                let mut enabled = 0_u32;
                SystemParametersInfoW(
                    SPI_GETCLIENTAREAANIMATION,
                    0,
                    Some(std::ptr::from_mut(&mut enabled).cast()),
                    SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
                )
                .is_ok()
                    && enabled != 0
            })
    }
}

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
            style: CS_DBLCLKS,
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
    let mut app = App::new(window.0)?;
    if !open && let Ok(graphics) = GdiPlus::start() {
        app.gdiplus = Some(graphics);
        let dpi = unsafe { GetDpiForWindow(window.0) }.max(96);
        let _ = std::thread::Builder::new()
            .name("TrayMixer font warmup".into())
            .spawn(move || {
                let _ = paint::warm_popup_fonts(dpi);
            });
    }
    APP.with_borrow_mut(|state| *state = Some(app));
    if open {
        unsafe { PostMessageW(Some(window.0), OPEN, WPARAM(0), LPARAM(0))? };
    }
    let mut message = MSG::default();
    let result = loop {
        match unsafe { GetMessageW(&mut message, None, 0, 0) }.0 {
            0 => break Ok(()),
            -1 => break Err(Error::from_thread()),
            _ => {
                if !translate_dialog_message(&message) {
                    unsafe {
                        let _ = TranslateMessage(&message);
                        DispatchMessageW(&message);
                    }
                }
            }
        }
    };
    drop(APP.with_borrow_mut(Option::take));
    result
}

fn translate_dialog_message(message: &MSG) -> bool {
    if !(WM_KEYFIRST..=WM_KEYLAST).contains(&message.message) {
        return false;
    }
    let root = unsafe { GetAncestor(message.hwnd, GA_ROOT) };
    let dialog = APP.with_borrow(|app| {
        let app = app.as_ref()?;
        if app
            .settings_dialog
            .as_ref()
            .is_some_and(|dialog| dialog.window == root && dialog.alive())
        {
            return Some(dialogs::translate_key as fn(HWND, &MSG) -> bool);
        }
        let is_remote = app
            .android_pairing
            .as_ref()
            .map(|(dialog, _)| dialog)
            .into_iter()
            .chain(app.android_dialog.as_ref())
            .any(|dialog| dialog.window() == root);
        is_remote.then_some(RemoteDialog::translate_key)
    });
    dialog.is_some_and(|translate| translate(root, message))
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
    Icons(Vec<(String, Option<ExtractedIcon>)>),
    Headsets(HashMap<String, u8>),
    Wireless(HashMap<GUID, WirelessCharge>),
    Placement(Option<Placement>),
    RemoteAddress(Option<std::net::Ipv4Addr>),
    RemoteToggled(Remote),
}

struct TrayFocus {
    icon: RECT,
    keep_open: bool,
    started_on_icon: bool,
    released_at: Option<Instant>,
}

#[derive(Clone, Copy)]
struct PopupPlacement {
    work_left: i32,
    work_width: i32,
    horizontal_margin: i32,
    from_left: bool,
    edge: i32,
    width: i32,
    max_height: i32,
    from_top: bool,
    anchor_x: i32,
}

impl PopupPlacement {
    fn left(self) -> i32 {
        let space = self.work_width - self.width;
        let inset = self.horizontal_margin.min(space);
        self.work_left + if self.from_left { inset } else { space - inset }
    }

    fn bounds(self, height: i32) -> RECT {
        let height = height.clamp(1, self.max_height);
        let top = if self.from_top {
            self.edge
        } else {
            self.edge - height
        };
        let left = self.left();
        RECT {
            left,
            top,
            right: left + self.width,
            bottom: top + height,
        }
    }

    fn presented(self, height: i32, opacity: u8) -> RECT {
        let bounds = self.bounds(height);
        let inset = 0.05 * (1.0 - f32::from(opacity) / 255.0);
        let width_delta = (self.width as f32 * inset).round() as i32;
        let height_delta = ((bounds.bottom - bounds.top) as f32 * inset).round() as i32;
        let pivot = (self.anchor_x - bounds.left).clamp(0, self.width);
        let left = bounds.left + (pivot as f32 * inset).round() as i32;
        RECT {
            left,
            right: left + (self.width - width_delta).max(1),
            top: bounds.top + if self.from_top { 0 } else { height_delta },
            bottom: bounds.bottom - if self.from_top { height_delta } else { 0 },
        }
    }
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
    closed_popup: Option<Popup>,
    popup_placement: Option<PopupPlacement>,
    popup_height: i32,
    popup_bounds: Option<RECT>,
    popup_dirty: Cell<bool>,
    resize: Option<Tween>,
    width_resize: Option<Tween>,
    visibility: Option<Tween>,
    opacity: u8,
    motion_enabled: bool,
    motion_timer: bool,
    icons_pending: bool,
    gdiplus: Option<GdiPlus>,
    wallpaper: FrostedWallpaper,
    blur_main: bool,
    targets: Vec<Option<Target>>,
    names: Vec<(String, String, String, String)>,
    battery_tray: BatteryTray,
    battery_levels: HashMap<GUID, WirelessCharge>,
    placement: Option<Placement>,
    hotkey_registered: bool,
    tray_focus: Option<TrayFocus>,
    tray_bounds: Option<RECT>,
    tray_double_click: Option<u32>,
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
    android_pairing: Option<(RemoteDialog, PairingRequest)>,
    android_dialog: Option<RemoteDialog>,
    settings_dialog: Option<SettingsDialog>,
    remote_address_pending: bool,
    remote_reopen: bool,
    menu: Option<MenuContext>,
}

impl App {
    fn new(window: HWND) -> Result<Self> {
        let settings = Settings::load();
        let motion_enabled = animations_enabled(settings.animations);
        let mut app = Self {
            window,
            tray: TrayIcon::new(window)?,
            audio: Audio::new(window)?,
            displays: DisplayService::new(window),
            extra_dim: None,
            blur_main: settings.backdrop == FROSTED && crate::frosted::enabled(FROSTED),
            settings,
            taskbar_message: unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) },
            popup: None,
            closed_popup: None,
            popup_placement: None,
            popup_height: 1,
            popup_bounds: None,
            popup_dirty: Cell::new(true),
            resize: None,
            width_resize: None,
            visibility: None,
            opacity: 255,
            motion_enabled,
            motion_timer: false,
            icons_pending: false,
            gdiplus: None,
            wallpaper: FrostedWallpaper::new(window),
            targets: Vec::new(),
            names: Vec::new(),
            battery_tray: BatteryTray::new(window),
            battery_levels: HashMap::new(),
            placement: None,
            hotkey_registered: false,
            tray_focus: None,
            tray_bounds: None,
            tray_double_click: None,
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
            android_pairing: None,
            android_dialog: None,
            settings_dialog: None,
            remote_address_pending: false,
            remote_reopen: false,
            menu: None,
        };
        app.update_tray();
        app.warm_wallpaper();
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
        self.popup_dirty.set(true);
        let _ = unsafe { InvalidateRect(Some(self.window), None, false) };
    }

    fn sync_motion_timer(&mut self) {
        let running = self.visibility.is_some()
            || self.resize.is_some()
            || self.width_resize.is_some()
            || self.popup.as_ref().is_some_and(Popup::motion_pending);
        if self.motion_timer != running {
            self.motion_timer = running;
            self.timer(MOTION, if running { 15 } else { 0 });
        }
    }

    fn motion_frame(&mut self) {
        self.update_visibility();
        if let Some(resize) = &self.resize {
            let now = Instant::now();
            let height = resize.value(now).round() as i32;
            if !resize.active(now) {
                self.resize = None;
            }
            self.apply_popup_height(height);
        }
        if self
            .width_resize
            .as_ref()
            .is_some_and(|resize| !resize.active(Instant::now()))
        {
            self.width_resize = None;
        }
        let _ = self.sync_popup_bounds();
        if let Some(popup) = &mut self.popup
            && popup.motion_pending()
        {
            popup.finish_motion_frames();
            self.invalidate();
        }
        self.sync_motion_timer();
    }

    fn closing(&self) -> bool {
        self.visibility
            .as_ref()
            .is_some_and(|fade| fade.target() == 0.0)
    }

    fn is_open(&self) -> bool {
        self.popup.is_some() && !self.closing()
    }

    fn set_opacity(&mut self, opacity: u8, closing: bool) -> bool {
        unsafe {
            let current = GetWindowLongW(self.window, GWL_EXSTYLE) as u32;
            let base = current & !(WS_EX_LAYERED.0 | WS_EX_TRANSPARENT.0);
            let mut style = base;
            if opacity < 255 {
                style |= WS_EX_LAYERED.0;
                if closing {
                    style |= WS_EX_TRANSPARENT.0;
                }
            }
            if current != style {
                SetWindowLongW(self.window, GWL_EXSTYLE, style as i32);
            }
            if opacity < 255
                && SetLayeredWindowAttributes(self.window, COLORREF(0), opacity, LWA_ALPHA).is_err()
            {
                SetWindowLongW(self.window, GWL_EXSTYLE, base as i32);
                self.opacity = 255;
                return false;
            }
        }
        self.opacity = opacity;
        true
    }

    fn fade_to(&mut self, target: u8) {
        let from = self.opacity;
        let closing = target == 0;
        if !self.motion_enabled || from == target || !self.set_opacity(from.min(254), closing) {
            self.visibility = None;
            if closing {
                self.finish_hide();
            } else {
                self.set_opacity(255, false);
                let _ = self.sync_popup_bounds();
            }
        } else {
            let duration = if closing { CLOSE_MS } else { OPEN_MS };
            let duration = (duration * u64::from(from.abs_diff(target))).div_ceil(255);
            self.visibility = Some(Tween::new(
                Instant::now(),
                f32::from(from),
                f32::from(target),
                duration,
            ));
        }
        self.sync_motion_timer();
    }

    fn update_visibility(&mut self) {
        let Some(fade) = &self.visibility else { return };
        let now = Instant::now();
        let closing = fade.target() == 0.0;
        if self.motion_enabled && fade.active(now) {
            let opacity = (fade.value(now).round() as u8).clamp(1, 254);
            if self.set_opacity(opacity, closing) {
                return;
            }
        }
        self.visibility = None;
        if closing {
            self.finish_hide();
        } else {
            self.set_opacity(255, false);
        }
    }

    fn invalidate_timeline(&self) {
        if let Some(popup) = &self.popup
            && popup.progress_changed()
        {
            if self.opacity != 255 {
                self.invalidate();
            } else {
                self.popup_dirty.set(true);
                let _ = unsafe {
                    InvalidateRect(Some(self.window), Some(&popup.timeline_rect()), false)
                };
            }
        }
    }

    fn open(&mut self) -> Result<()> {
        if self.popup.is_some() {
            if self.closing() {
                self.fade_to(255);
            }
            let _ = unsafe { SetForegroundWindow(self.window) };
            return Ok(());
        }
        self.tray_bounds = self.tray_icon_bounds().or(self.tray_bounds);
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
        if self.gdiplus.is_none() {
            self.gdiplus = Some(GdiPlus::start()?);
        }
        let russian = self.settings.russian();
        let mut popup = if let Some(mut popup) = self.closed_popup.take() {
            popup.prepare_open(dpi, russian)?;
            popup
        } else {
            Popup::new(dpi, self.settings.backdrop, russian)?
        };
        popup.set_show_icons(self.settings.show_mixer_icons());
        self.blur_main = self.settings.backdrop == FROSTED && crate::frosted::enabled(FROSTED);
        popup.set_motion(self.motion_enabled);
        popup.apply_theme(self.window, self.settings.backdrop, self.blur_main);
        self.popup = Some(popup);
        self.refresh();
        self.opacity = if self.motion_enabled { 48 } else { 255 };
        if let Err(error) = self.place() {
            self.finish_hide();
            return Err(error);
        }
        if self.motion_enabled {
            self.fade_to(255);
        }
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
        if !self.is_open() {
            return;
        }
        flyout::close(self.window);
        self.menu = None;
        self.clear_tray_focus();
        self.clear_tooltip();
        self.media_pressed = None;
        if let Some(popup) = &mut self.popup {
            popup.drag = None;
            popup.seek = None;
            if popup.set_hover(None) {
                self.invalidate();
            }
        }
        unsafe {
            if GetCapture() == self.window {
                let _ = ReleaseCapture();
            }
        }
        self.fade_to(0);
    }

    fn finish_hide(&mut self) {
        self.visibility = None;
        let Some(mut popup) = self.popup.take() else {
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
        self.resize = None;
        self.width_resize = None;
        self.popup_placement = None;
        self.popup_bounds = None;
        self.popup_height = 1;
        self.sync_motion_timer();
        self.clear_tooltip();
        unsafe {
            let _ = ShowWindow(self.window, SW_HIDE);
        }
        self.set_opacity(255, false);
        popup.reset();
        self.closed_popup = Some(popup);
    }

    fn place(&mut self) -> Result<()> {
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
        let work_width = work.right - work.left;
        let width = popup.width().min(work_width);
        let margin_y = margin.min((work.bottom - work.top - 1).max(0) / 2);
        let from_top = work.top > info.rcMonitor.top;
        let edge = if from_top {
            work.top + margin_y
        } else {
            work.bottom - margin_y
        };
        let mut placement = PopupPlacement {
            work_left: work.left,
            work_width,
            horizontal_margin: margin,
            from_left: work.left > info.rcMonitor.left,
            edge,
            width,
            max_height: (work.bottom - work.top - margin_y * 2).max(1),
            from_top,
            anchor_x: 0,
        };
        placement.anchor_x = self
            .tray_bounds
            .map_or(placement.left() + width / 2, |icon| {
                icon.left + (icon.right - icon.left) / 2
            });
        let height = popup.content_height().clamp(1, placement.max_height);
        self.set_popup_bounds(placement.presented(height, self.opacity))?;
        self.popup_height = height;
        self.popup_dirty.set(true);
        self.resize = None;
        self.width_resize = None;
        self.popup_placement = Some(placement);
        self.scroll(0);
        Ok(())
    }

    fn resize_popup(&mut self) {
        let (Some(popup), Some(placement)) = (&self.popup, self.popup_placement) else {
            return;
        };
        let target = popup.content_height().clamp(1, placement.max_height);
        if self.motion_enabled
            && self
                .resize
                .as_ref()
                .is_some_and(|resize| resize.target() == target as f32)
        {
            return;
        }
        let current = self.popup_height;
        self.resize = None;
        if self.motion_enabled && current != target {
            self.resize = Some(Tween::new(
                Instant::now(),
                current as f32,
                target as f32,
                RESIZE_MS,
            ));
        } else {
            self.apply_popup_height(target);
            let _ = self.sync_popup_bounds();
        }
    }

    fn apply_popup_height(&mut self, height: i32) {
        if self.popup_height != height {
            self.popup_height = height;
            self.scroll(0);
            self.invalidate();
        }
    }

    fn resize_popup_width(&mut self) {
        let (Some(popup), Some(placement)) = (&self.popup, &mut self.popup_placement) else {
            return;
        };
        let target = popup.width().min(placement.work_width);
        if target != placement.width {
            let now = Instant::now();
            let current = self
                .width_resize
                .as_ref()
                .map_or(placement.width as f32, |t| t.value(now));
            let target_width = target as f32;
            placement.width = target;
            self.width_resize = self
                .motion_enabled
                .then(|| Tween::new(now, current, target_width, RESIZE_MS));
        }
        let _ = self.sync_popup_bounds();
        self.sync_motion_timer();
    }

    fn set_popup_bounds(&mut self, bounds: RECT) -> Result<()> {
        if self.popup_bounds != Some(bounds) {
            unsafe {
                SetWindowPos(
                    self.window,
                    None,
                    bounds.left,
                    bounds.top,
                    bounds.right - bounds.left,
                    bounds.bottom - bounds.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                )?;
                let _ = InvalidateRect(Some(self.window), None, false);
            }
            self.popup_bounds = Some(bounds);
        }
        Ok(())
    }

    fn sync_popup_bounds(&mut self) -> Result<()> {
        if let Some(mut placement) = self.popup_placement {
            if let Some(resize) = &self.width_resize {
                placement.width = resize.value(Instant::now()).round() as i32;
            }
            self.set_popup_bounds(placement.presented(self.popup_height, self.opacity))?;
        }
        Ok(())
    }

    fn logical_point(&self, x: i32, y: i32) -> (i32, i32) {
        if let (Some(placement), Some(bounds)) = (self.popup_placement, self.popup_bounds) {
            let width = (bounds.right - bounds.left).max(1);
            let height = (bounds.bottom - bounds.top).max(1);
            (
                (x * placement.width).div_euclid(width),
                (y * self.popup_height).div_euclid(height),
            )
        } else {
            (x, y)
        }
    }

    fn paint(&mut self, print: Option<HDC>) -> Result<()> {
        let (Some(popup), Some(placement), Some(bounds)) =
            (&mut self.popup, self.popup_placement, self.popup_bounds)
        else {
            return Ok(());
        };
        let logical_size = (placement.width, self.popup_height);
        let client_size = (bounds.right - bounds.left, bounds.bottom - bounds.top);
        let origin = placement.bounds(self.popup_height);
        let image = self
            .blur_main
            .then(|| {
                self.wallpaper
                    .prepare(origin, unsafe { GetDpiForWindow(self.window) }.max(96))
            })
            .flatten();
        let wallpaper = image.as_deref().map(|image| {
            (
                image,
                POINT {
                    x: origin.left,
                    y: origin.top,
                },
            )
        });
        if let Some(dc) = print {
            // Printing uses an opaque surface. Rebuild the layered surface on the next paint.
            self.popup_dirty.set(true);
            return popup.paint(dc, logical_size, client_size, true, wallpaper, None);
        }
        let mut ps = PAINTSTRUCT::default();
        let dc = unsafe { BeginPaint(self.window, &mut ps) };
        let result = if !self.popup_dirty.get()
            && popup.present_cached(dc, self.popup_height, client_size)
        {
            Ok(())
        } else {
            let clip = (logical_size == client_size).then_some(ps.rcPaint);
            let result = popup.paint(dc, logical_size, client_size, false, wallpaper, clip);
            self.popup_dirty.set(result.is_err());
            result
        };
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
            WM_LBUTTONDOWN | WM_MBUTTONDOWN | WM_RBUTTONDOWN => self.tray_double_click = None,
            WM_LBUTTONDBLCLK => self.tray_double_click = Some(WM_LBUTTONUP),
            WM_MBUTTONDBLCLK => self.tray_double_click = Some(WM_MBUTTONUP),
            WM_RBUTTONDBLCLK => self.tray_double_click = Some(WM_RBUTTONUP),
            WM_LBUTTONUP => {
                let double_click = self.tray_double_click == Some(WM_LBUTTONUP);
                if double_click {
                    self.tray_double_click = None;
                }
                if self.is_open() {
                    self.hide();
                } else {
                    flyout::close(self.window);
                    self.open()?;
                }
                if double_click
                    && self.is_open()
                    && let Some(icon) = self.tray_icon_at_cursor()
                {
                    // Explorer can notify us of the double-click before it takes focus.
                    self.track_tray_focus(icon, true);
                }
            }
            _ if self.tray_double_click == Some(message) => self.tray_double_click = None,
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
        let mut entries = Vec::new();
        let mut targets = Vec::new();
        if self.settings.show_player() {
            entries.push(Entry::Media);
            targets.push(None);
        }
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
                DIM_KEY,
                self.text("Dimming", "Затемнение"),
                "",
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
                glyph: "",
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
        if matches!(entries.last(), Some(Entry::Separator)) {
            entries.pop();
            targets.pop();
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
        let entries = self.build_rows();
        let popup = self.popup.as_mut().unwrap();
        if popup.entries == entries {
            return;
        }
        let old_hover = popup.hover;
        popup.update_entries(entries);
        if old_hover.is_some() && popup.hover.is_none() {
            self.clear_tooltip();
        }
        self.resize_popup();
        self.scroll(0);
        self.sync_motion_timer();
        self.invalidate();
        self.request_icons();
    }

    fn scroll(&mut self, delta: i32) {
        let height = self.popup_height;
        if let Some(popup) = &mut self.popup {
            let next = (popup.scroll + delta).clamp(0, (popup.content_height() - height).max(0));
            if popup.scroll != next {
                popup.scroll = next;
                popup.set_hover(None);
                self.invalidate();
                self.sync_motion_timer();
            }
        }
    }

    fn value(&mut self, index: usize, level: u32) -> Result<()> {
        let Some(popup) = &mut self.popup else {
            return Ok(());
        };
        let Some(Entry::Row(row)) = popup.entries.get_mut(index) else {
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
        row.level = level;
        if unmute {
            popup.set_row_muted(index, false);
            self.sync_motion_timer();
        }
        self.invalidate();
        Ok(())
    }

    fn down(&mut self, x: i32, y: i32, double_click: bool) -> Result<()> {
        self.clear_tooltip();
        let Some(popup) = &mut self.popup else {
            return Ok(());
        };
        popup.media_focus = None;
        let Some((index, part)) = popup.hit(x, y) else {
            return Ok(());
        };
        match part {
            Part::Toggle => {
                if matches!(self.targets[index], Some(Target::ExtraDim)) {
                    self.set_extra_dim(self.extra_dim.is_none())?;
                    self.refresh();
                    return Ok(());
                }
                if let Some(Entry::Row(row)) = popup.entries.get(index) {
                    let muted = !row.muted;
                    match self.targets[index].as_ref().unwrap() {
                        Target::Audio(control) => control.toggle_mute()?,
                        Target::Gamma(channel) => self.displays.set_gamma_on(*channel, row.muted),
                        Target::Display(_) | Target::ExtraDim => {}
                    }
                    popup.set_row_muted(index, muted);
                }
                self.sync_motion_timer();
                self.invalidate();
            }
            // The first click may already have moved a different output into this row.
            Part::Title if double_click => {}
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
            if popup.set_hover(hover) {
                self.sync_motion_timer();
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
        let overflow = popup.content_height() > self.popup_height;
        let over_slider = matches!(popup.hit(x, y), Some((_, Part::Slider)));
        if unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0
            || (overflow && !over_slider)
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
            let height = self.popup_height;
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
    if items
        .last()
        .is_some_and(|item| !matches!(item, Entry::Separator))
    {
        items.push(Entry::Separator);
        targets.push(None);
    }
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

    fn request_icons(&mut self) {
        if self.icons_pending {
            return;
        }
        let Some(popup) = &self.popup else { return };
        let paths = popup.pending_icons();
        if paths.is_empty() {
            return;
        }
        self.icons_pending = true;
        self.spawn(move || {
            Work::Icons(
                paths
                    .into_iter()
                    .map(|path| {
                        let icon = ExtractedIcon::extract(&path);
                        (path, icon)
                    })
                    .collect(),
            )
        });
    }

    fn request_media(&mut self) {
        if self.popup.is_none() || self.media_pending || !self.settings.show_player() {
            return;
        }
        let epoch = self.epoch;
        self.media_pending = true;
        self.spawn(move || Work::Media(epoch, WindowsMedia::new().read(false).unwrap_or_default()));
    }

    fn toggle_player(&mut self) -> Result<()> {
        let show = !self.settings.show_player();
        self.settings.set_show_player(show)?;
        if !show {
            self.epoch = self.epoch.wrapping_add(1);
            self.media_pending = false;
            self.pending_seek = None;
            self.media_track = None;
            self.media_pressed = None;
            self.timer(TIMELINE, 0);
            if let Some(popup) = &mut self.popup {
                popup.track = None;
                popup.media_focus = None;
                if popup.seek.take().is_some() && unsafe { GetCapture() } == self.window {
                    let _ = unsafe { ReleaseCapture() };
                }
            }
        }
        self.refresh();
        self.request_media();
        Ok(())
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
            self.update_system_battery();
            self.scan_battery();
        } else {
            self.timer(BATTERY, 0);
            self.timer(PLACEMENT, 0);
            self.battery_tray.clear();
            self.battery_levels.clear();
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
        if self.placement_pending || self.battery_levels.is_empty() {
            return;
        }
        self.placement_pending = true;
        self.spawn(|| Work::Placement(battery::find_placement()));
    }

    fn update_system_battery(&mut self) {
        if !self.settings.show_battery() {
            return;
        }
        let charge = battery::read_system(self.settings.russian());
        if let Some(charge) = charge {
            self.battery_levels.insert(battery::SYSTEM_BATTERY, charge);
        } else {
            self.battery_levels.remove(&battery::SYSTEM_BATTERY);
        }
        self.update_battery_placement();
        self.apply_battery();
    }

    fn update_battery_placement(&mut self) {
        if self.battery_levels.is_empty() {
            self.timer(PLACEMENT, 0);
        } else {
            self.timer(PLACEMENT, 1000);
            self.query_placement();
        }
    }

    fn apply_battery(&mut self) {
        self.battery_tray.apply(
            &self.battery_levels,
            self.placement,
            Theme::load(true).light,
        );
    }

    fn finished_work(&mut self) -> Result<()> {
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
                Work::Icons(icons) => {
                    self.icons_pending = false;
                    if let Some(popup) = self.popup.as_mut().or(self.closed_popup.as_mut()) {
                        for (path, icon) in icons {
                            popup.cache_icon(path, icon.and_then(ExtractedIcon::into_bitmap));
                        }
                    }
                    if self.popup.is_some() {
                        self.invalidate();
                        self.request_icons();
                    }
                }
                Work::Headsets(levels) => {
                    self.headsets = levels;
                    self.refresh();
                }
                Work::Wireless(levels) => {
                    self.battery_pending = false;
                    if self.settings.show_battery() {
                        self.battery_levels = levels;
                        self.update_system_battery();
                    }
                }
                Work::RemoteAddress(address) => {
                    self.remote_address_pending = false;
                    if let Some(dialog) = &self.android_dialog {
                        dialog.update_address(address);
                    }
                }
                Work::RemoteToggled(remote) => {
                    if let Some(dialog) = &self.android_dialog {
                        dialog.update(&remote);
                    }
                    self.remote = Some(remote);
                    self.remote_events()?;
                    if std::mem::take(&mut self.remote_reopen) {
                        self.android_settings()?;
                    } else {
                        self.request_remote_address();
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
        Ok(())
    }

    fn warm_wallpaper(&self) {
        if !self.blur_main {
            return;
        }
        let taskbar =
            unsafe { FindWindowW(w!("Shell_TrayWnd"), PCWSTR::null()) }.unwrap_or(self.window);
        let mut bounds = RECT::default();
        if let Some(icon) = self.tray_icon_bounds() {
            bounds = icon;
        } else if unsafe { GetWindowRect(taskbar, &mut bounds) }.is_err() {
            return;
        }
        let point = POINT {
            x: bounds.left + (bounds.right - bounds.left) / 2,
            y: bounds.top + (bounds.bottom - bounds.top) / 2,
        };
        let window = unsafe { WindowFromPoint(point) };
        let dpi = unsafe { GetDpiForWindow(window) }.max(96);
        self.wallpaper.prepare(bounds, dpi);
    }

    fn tray_icon_bounds(&self) -> Option<RECT> {
        let id = NOTIFYICONIDENTIFIER {
            cbSize: size_of::<NOTIFYICONIDENTIFIER>() as u32,
            hWnd: self.window,
            uID: TRAY_ID,
            ..Default::default()
        };
        unsafe { Shell_NotifyIconGetRect(&id) }.ok()
    }

    fn tray_icon_at_cursor(&self) -> Option<RECT> {
        let point = cursor();
        let contains = |icon: &RECT| unsafe { PtInRect(icon, point) }.as_bool();
        // Explorer can still be processing the click that caused deactivation.
        // Use the bounds captured when opening before asking Explorer again.
        self.tray_bounds
            .filter(contains)
            .or_else(|| self.tray_icon_bounds().filter(contains))
    }

    fn defer_tray_focus_loss(&mut self, next: HWND) -> bool {
        if !self.is_open() {
            return false;
        }
        if let Some(focus) = &self.tray_focus
            && focus.keep_open
            && unsafe { PtInRect(&focus.icon, cursor()) }.as_bool()
        {
            return true;
        }
        let icon = self.tray_icon_at_cursor().or_else(|| {
            // A taskbar activation can precede the tray callback, even when
            // Explorer temporarily reports a different icon position.
            let mut class = [0_u16; 64];
            let len = unsafe { GetClassNameW(next, &mut class) }.max(0) as usize;
            match String::from_utf16_lossy(&class[..len]).as_str() {
                "Shell_TrayWnd"
                | "Shell_SecondaryTrayWnd"
                | "NotifyIconOverflowWindow"
                | "TopLevelWindowForOverflowXamlIsland" => self.tray_bounds,
                _ => None,
            }
        });
        if let Some(icon) = icon {
            self.track_tray_focus(icon, false);
            return true;
        }
        false
    }

    fn track_tray_focus(&mut self, icon: RECT, keep_open: bool) {
        self.tray_focus = Some(TrayFocus {
            icon,
            keep_open,
            started_on_icon: unsafe { PtInRect(&icon, cursor()) }.as_bool(),
            released_at: None,
        });
        self.timer(TRAY_FOCUS, 15);
    }

    fn check_tray_focus(&mut self) {
        let Some(focus) = &mut self.tray_focus else {
            return;
        };
        let on_icon = unsafe { PtInRect(&focus.icon, cursor()) }.as_bool();
        if focus.keep_open && on_icon && unsafe { GetForegroundWindow() } != self.window {
            let _ = unsafe { SetForegroundWindow(self.window) };
        }
        if primary_button_down() {
            if on_icon || !focus.started_on_icon {
                focus.released_at = None;
            } else if unsafe { GetForegroundWindow() } == self.window {
                self.clear_tray_focus();
            } else {
                self.hide();
            }
        } else if unsafe { GetForegroundWindow() } == self.window {
            self.clear_tray_focus();
        } else {
            // Keep the intended toggle until Explorer forwards the physical release.
            if focus.released_at.get_or_insert_with(Instant::now).elapsed() >= TRAY_RELEASE_GRACE {
                self.hide();
            }
        }
    }

    fn clear_tray_focus(&mut self) {
        if self.tray_focus.take().is_some() {
            self.timer(TRAY_FOCUS, 0);
        }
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
            MenuEntry::submenu(
                self.text("Theme", "Тема"),
                vec![
                    MenuEntry::action(10, "Mica").with_check(self.settings.backdrop == MICA),
                    MenuEntry::action(11, "Acrylic").with_check(self.settings.backdrop == ACRYLIC),
                    MenuEntry::action(12, self.text("Frosted Glass", "Матовое стекло"))
                        .with_check(self.settings.backdrop == FROSTED),
                    MenuEntry::action(22, self.text("Solid", "Однотонная"))
                        .with_check(self.settings.backdrop == SOLID),
                ],
            ),
            MenuEntry::submenu(
                self.text("Advanced", "Дополнительно"),
                vec![
                    MenuEntry::action(
                        13,
                        self.text(
                            "Show battery on the taskbar",
                            "Показывать заряд на панели задач",
                        ),
                    )
                    .with_check(self.settings.show_battery()),
                    MenuEntry::action(19, self.text("Show player", "Показывать плеер"))
                        .with_check(self.settings.show_player()),
                    MenuEntry::action(
                        21,
                        self.text("Show mixer icons", "Показывать иконки в микшере"),
                    )
                    .with_check(self.settings.show_mixer_icons()),
                    MenuEntry::action(
                        20,
                        self.text("Show Extra dim", "Показывать сверхзатемнение"),
                    )
                    .with_check(!self.settings.hidden.contains_key(EXTRA_DIM_KEY)),
                    MenuEntry::action(
                        14,
                        self.text("Run at Windows startup", "Запускать вместе с Windows"),
                    )
                    .with_check(settings::autostart_enabled()),
                    MenuEntry::Separator,
                    MenuEntry::submenu(
                        self.text("Animations", "Анимации"),
                        vec![
                            MenuEntry::action(
                                16,
                                self.text("Use Windows setting", "Как в Windows"),
                            )
                            .with_check(self.settings.animations.is_none()),
                            MenuEntry::action(17, self.text("On", "Включены"))
                                .with_check(self.settings.animations == Some(true)),
                            MenuEntry::action(18, self.text("Off", "Выключены"))
                                .with_check(self.settings.animations == Some(false)),
                        ],
                    ),
                    MenuEntry::action(9, self.text("Shortcuts", "Горячие клавиши")),
                    MenuEntry::action(3, self.text("Android remote", "Пульт Android")),
                    MenuEntry::action(8, self.text("Slider names", "Названия ползунков")),
                    MenuEntry::submenu(self.text("Hidden", "Скрытые"), hidden),
                ],
            ),
            MenuEntry::Separator,
            MenuEntry::action(1, self.text("Sound settings", "Параметры звука")),
        ];
        let entries = vec![
            MenuEntry::submenu(self.text("Settings", "Настройки"), prefs),
            MenuEntry::Separator,
            MenuEntry::action(15, self.text("Exit", "Выход")),
        ];
        let point = cursor();
        if self.popup.is_none() {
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
        }
        let dpi = unsafe { GetDpiForWindow(self.window) }.max(96);
        flyout::show(
            self.window,
            flyout::Placement::Tray(self.tray_icon_bounds().unwrap_or(RECT {
                left: point.x,
                top: point.y,
                right: point.x,
                bottom: point.y,
            })),
            dpi,
            self.settings.backdrop,
            self.motion_enabled,
            entries,
            self.blur_main.then_some(&self.wallpaper),
        )?;
        self.menu = Some(MenuContext::Tray(hidden_keys));
        Ok(())
    }

    fn row_menu(&mut self, x: i32, y: i32) -> Result<()> {
        let Some(popup) = &self.popup else {
            return Ok(());
        };
        let (_, logical_y) = self.logical_point(x, y);
        let Some(Entry::Row(row)) = popup.row_at(logical_y).and_then(|i| popup.entries.get(i))
        else {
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
        let mut entries = Vec::new();
        if !self.settings.show_mixer_icons() && row.can_default && !row.default {
            entries.push(MenuEntry::action(
                2,
                self.text(
                    "Set as default output",
                    "Сделать устройством вывода по умолчанию",
                ),
            ));
        }
        entries.push(MenuEntry::action(1, title));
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
            self.motion_enabled,
            entries,
            self.blur_main.then_some(&self.wallpaper),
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
                } else if id == 2
                    && let Some(control) = self.popup.as_ref().and_then(|popup| {
                        popup
                            .entries
                            .iter()
                            .zip(&self.targets)
                            .find_map(|(entry, target)| match (entry, target) {
                                (Entry::Row(row), Some(Target::Audio(control)))
                                    if row.key == key =>
                                {
                                    Some(control)
                                }
                                _ => None,
                            })
                    })
                {
                    control.make_default()?;
                    self.refresh();
                }
            }
            Some(MenuContext::Tray(hidden_keys)) => match id {
                1 => open_settings(w!("ms-settings:sound"))?,
                3 => self.android_settings()?,
                4 => {
                    self.settings.hidden.clear();
                    self.settings.save_hidden()?;
                }
                6..=7 => {
                    self.settings.change_language(id == 6)?;
                    self.update_tray();
                }
                8 => self.slider_names()?,
                9 => self.shortcut_dialog()?,
                10..=12 | 22 => {
                    let backdrop = match id {
                        10 => MICA,
                        11 => ACRYLIC,
                        12 => FROSTED,
                        _ => SOLID,
                    };
                    self.settings.change_backdrop(backdrop)?;
                    self.blur_main = backdrop == FROSTED && crate::frosted::enabled(FROSTED);
                    if self.blur_main {
                        self.warm_wallpaper();
                    } else {
                        self.wallpaper.clear();
                    }
                    if let Some(popup) = &mut self.popup {
                        popup.apply_theme(self.window, backdrop, self.blur_main);
                        self.invalidate();
                    }
                }
                13 => {
                    self.settings
                        .set_show_battery(!self.settings.show_battery())?;
                    self.update_battery_timer();
                }
                14 => settings::toggle_autostart()?,
                15 => unsafe { PostQuitMessage(0) },
                16..=18 => {
                    let preference = [None, Some(true), Some(false)][id - 16];
                    self.settings.change_animations(preference)?;
                    self.motion_enabled = animations_enabled(preference);
                    self.update_visibility();
                    self.resize_popup();
                    if !self.motion_enabled {
                        self.width_resize = None;
                        let _ = self.sync_popup_bounds();
                    }
                    self.sync_motion_timer();
                }
                19 => self.toggle_player()?,
                21 => {
                    let show = !self.settings.show_mixer_icons();
                    self.settings.set_show_mixer_icons(show)?;
                    if let Some(popup) = &mut self.popup {
                        popup.set_show_icons(show);
                        self.resize_popup_width();
                        self.invalidate();
                        self.request_icons();
                    }
                }
                20 => {
                    let previous = self.settings.hidden.remove(EXTRA_DIM_KEY);
                    if previous.is_none() {
                        let label = self.text("Extra dim", "Сверхзатемнение").to_owned();
                        self.settings.hidden.insert(EXTRA_DIM_KEY.into(), label);
                    }
                    if let Err(error) = self.settings.save_hidden() {
                        match previous {
                            Some(label) => {
                                self.settings.hidden.insert(EXTRA_DIM_KEY.into(), label);
                            }
                            None => {
                                self.settings.hidden.remove(EXTRA_DIM_KEY);
                            }
                        }
                        return Err(error);
                    }
                    if previous.is_none() {
                        self.set_extra_dim(false)?;
                    }
                    self.refresh();
                }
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
    fn remote_events(&mut self) -> Result<()> {
        while let Some(event) = self.remote.as_ref().and_then(Remote::next_event) {
            match event {
                RemoteEvent::Command(request) => request.fulfill(self),
                RemoteEvent::Pairing(request)
                    if self.android_pairing.is_none() && request.alive() =>
                {
                    match RemoteDialog::pair(
                        self.window,
                        self.android_dialog.as_ref(),
                        self.settings.backdrop,
                        self.settings.russian(),
                        self.motion_enabled,
                        &request,
                    ) {
                        Ok(dialog) => self.android_pairing = Some((dialog, request)),
                        Err(error) => {
                            request.approve(false);
                            return Err(error);
                        }
                    }
                }
                RemoteEvent::Pairing(request) => request.approve(false),
            }
        }
        Ok(())
    }

    fn android_settings(&mut self) -> Result<()> {
        if let Some((dialog, _)) = &self.android_pairing {
            dialog.activate();
        } else if let Some(dialog) = &self.android_dialog {
            dialog.activate();
        } else if let Some(remote) = &self.remote {
            self.android_dialog = Some(RemoteDialog::settings(
                self.window,
                self.settings.backdrop,
                self.settings.russian(),
                self.motion_enabled,
                remote,
            )?);
            self.request_remote_address();
        } else {
            self.remote_reopen = true;
        }
        Ok(())
    }

    fn request_remote_address(&mut self) {
        if self.android_dialog.is_some()
            && self.remote.as_ref().is_some_and(Remote::enabled)
            && !self.remote_address_pending
        {
            self.remote_address_pending = true;
            self.spawn(|| Work::RemoteAddress(remote::first_local_address()));
        }
    }

    fn remote_dialog_event(&mut self, source: usize) {
        if let Some(event) = self
            .android_pairing
            .as_ref()
            .and_then(|(dialog, _)| dialog.take_event(source))
        {
            let decision = match event {
                DialogEvent::CheckPair => self
                    .android_pairing
                    .as_ref()
                    .and_then(|(_, request)| (!request.alive()).then_some(false)),
                DialogEvent::Close(approved) => Some(approved),
                DialogEvent::Toggle | DialogEvent::Hidden => None,
            };
            if let Some(approved) = decision
                && let Some((dialog, request)) = self.android_pairing.take()
            {
                drop(dialog);
                request.approve(approved);
            }
            return;
        }
        let Some(dialog) = &self.android_dialog else {
            return;
        };
        match dialog.take_event(source) {
            Some(DialogEvent::Close(_)) if self.android_pairing.is_none() && dialog.close() => {
                self.android_dialog = None;
            }
            Some(DialogEvent::Hidden) => {
                self.android_dialog = None;
            }
            Some(DialogEvent::Toggle) if self.android_pairing.is_none() => {
                if let Some(mut remote) = self.remote.take() {
                    dialog.set_busy(true);
                    self.spawn(move || {
                        remote.toggle();
                        Work::RemoteToggled(remote)
                    });
                }
            }
            _ => {}
        }
    }

    fn focus_settings(&self, names: bool) -> bool {
        if let Some(dialog) = &self.settings_dialog
            && dialog.alive()
            && dialog.names == names
        {
            dialog.activate();
            return true;
        }
        false
    }

    fn slider_names(&mut self) -> Result<()> {
        if self.focus_settings(true) {
            return Ok(());
        }
        let choices = if self.popup.is_some() {
            self.names.clone()
        } else {
            self.build_rows();
            self.targets.clear();
            std::mem::take(&mut self.names)
        };
        self.settings_dialog = None;
        self.settings_dialog = dialogs::slider_name_dialog(
            self.window,
            self.settings.backdrop,
            self.settings.russian(),
            self.motion_enabled,
            choices,
            |id, name| {
                APP.with_borrow_mut(|state| {
                    let Some(app) = state.as_mut() else {
                        return false;
                    };
                    if app.settings.set_row_name(id, name).is_err() {
                        return false;
                    }
                    app.refresh();
                    true
                })
            },
        )?;
        Ok(())
    }

    fn shortcut_dialog(&mut self) -> Result<()> {
        if self.focus_settings(false) {
            return Ok(());
        }
        let current = self.settings.packed_shortcut();
        self.settings_dialog = None;
        self.settings_dialog = Some(dialogs::shortcut_dialog(
            self.window,
            self.settings.backdrop,
            self.settings.russian(),
            self.motion_enabled,
            current,
            current != 0 && !self.hotkey_registered,
            |updated| {
                APP.with_borrow_mut(|state| {
                    state
                        .as_mut()
                        .ok_or_else(|| "TrayMixer is closing.".to_owned())?
                        .apply_shortcut(updated)
                })
            },
        )?);
        Ok(())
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
        self.finish_hide();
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

fn primary_button_down() -> bool {
    unsafe {
        let button = if GetSystemMetrics(SM_SWAPBUTTON) != 0 {
            VK_RBUTTON
        } else {
            VK_LBUTTON
        };
        GetAsyncKeyState(i32::from(button.0)) < 0
    }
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
                if !app.defer_tray_focus_loss(HWND(l.0 as _)) {
                    app.hide();
                }
                Ok(())
            }
            TRAY => app.tray_event(l.0 as u32),
            WM_HOTKEY if app.is_open() => {
                app.hide();
                Ok(())
            }
            WM_HOTKEY => app.open(),
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK | WM_LBUTTONUP | WM_RBUTTONDOWN
            | WM_RBUTTONDBLCLK | WM_MOUSEMOVE | WM_MOUSEWHEEL | WM_KEYDOWN
                if app.closing() =>
            {
                Ok(())
            }
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
                let (x, y) = app.logical_point(x, y);
                app.down(x, y, message == WM_LBUTTONDBLCLK)
            }
            WM_RBUTTONDOWN | WM_RBUTTONDBLCLK => app.row_menu(x, y),
            WM_MOUSEMOVE => {
                let (x, y) = app.logical_point(x, y);
                app.pointer(x, y)
            }
            WM_LBUTTONUP => {
                let (x, y) = app.logical_point(x, y);
                app.up(x, y);
                Ok(())
            }
            WM_MOUSELEAVE => {
                app.clear_tooltip();
                if let Some(popup) = &mut app.popup
                    && popup.set_hover(None)
                {
                    app.sync_motion_timer();
                    app.invalidate();
                }
                Ok(())
            }
            WM_MOUSEWHEEL => {
                let mut point = POINT { x, y };
                let _ = unsafe { ScreenToClient(window, &mut point) };
                let (x, y) = app.logical_point(point.x, point.y);
                app.wheel(x, y, (w.0 >> 16) as i16 as i32)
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
                app.update_system_battery();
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
            WM_TIMER if w.0 == TRAY_FOCUS => {
                app.check_tray_focus();
                Ok(())
            }
            WM_TIMER if w.0 == MOTION => {
                app.motion_frame();
                Ok(())
            }
            WORK_READY => app.finished_work(),
            remote::REMOTE_EVENT => app.remote_events(),
            remote::DIALOG_EVENT => {
                app.remote_dialog_event(w.0);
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
            WM_POWERBROADCAST if w.0 == PBT_APMPOWERSTATUSCHANGE as usize => {
                app.update_system_battery();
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
                app.warm_wallpaper();
                let placement = app.place();
                app.sync_motion_timer();
                app.invalidate();
                app.query_placement();
                result.and(placement)
            }
            WM_SETTINGCHANGE | WM_THEMECHANGED | WM_DWMCOLORIZATIONCOLORCHANGED => {
                app.blur_main =
                    app.settings.backdrop == FROSTED && crate::frosted::enabled(FROSTED);
                if message == WM_SETTINGCHANGE {
                    app.motion_enabled = animations_enabled(app.settings.animations);
                    app.update_visibility();
                }
                if let Some(popup) = &mut app.popup {
                    popup.set_motion(app.motion_enabled);
                    popup.apply_theme(window, app.settings.backdrop, app.blur_main);
                }
                if !app.motion_enabled {
                    app.resize_popup();
                }
                app.sync_motion_timer();
                app.wallpaper.clear();
                app.warm_wallpaper();
                app.update_tray();
                app.apply_battery();
                app.invalidate();
                Ok(())
            }
            msg if msg == app.taskbar_message && msg != 0 => {
                app.publish_tray();
                app.warm_wallpaper();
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
