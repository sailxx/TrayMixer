use std::{cell::RefCell, mem::size_of, net::Ipv4Addr};

use windows::{
    Win32::{
        Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
        Graphics::{
            Dwm::{
                DWMWA_CAPTION_COLOR, DWMWA_TEXT_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE,
                DWMWA_WINDOW_CORNER_PREFERENCE, DwmSetWindowAttribute,
            },
            Gdi::{
                BeginPaint, COLOR_BTNTEXT, COLOR_HIGHLIGHT, COLOR_HIGHLIGHTTEXT, COLOR_WINDOW,
                COLOR_WINDOWTEXT, EndPaint, GetMonitorInfoW, GetSysColor, HDC, InvalidateRect,
                MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint, PAINTSTRUCT,
            },
            GdiPlus::StringAlignmentNear,
        },
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW},
            Controls::{DRAWITEMSTRUCT, ODS_DISABLED},
            HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI},
            Input::KeyboardAndMouse::{
                EnableWindow, GetFocus, SetFocus, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
                VK_ESCAPE, VK_RETURN,
            },
            Shell::{DefSubclassProc, SetWindowSubclass},
            WindowsAndMessaging::*,
        },
    },
    core::{Error, HSTRING, PCWSTR, Result, w},
};

use crate::{
    dialogs::{FooterButtonColors, draw_footer_button, footer_button_bounds},
    motion::{WINDOW_MOTION_TIMER, WindowMotion},
    paint::{Face, GdiPlus, SOLID, Surface, SystemDpi, Text, Theme, WindowIcons, rect, s},
};

use super::{PairingRequest, Remote};

const CLASS: PCWSTR = w!("TrayMixer.Rust.AndroidRemoteDialog");
pub const DIALOG_EVENT: u32 = WM_APP + 29;
const PAIR_TIMER: usize = 1;
const MOUSE_LEAVE: u32 = 0x02a3;
const WIDTH: f32 = 392.0;
const HEIGHT: f32 = 240.0;
const PADDING: f32 = 22.0;
const BUTTON_Y: f32 = 190.0;
const STYLE: WINDOW_STYLE =
    WINDOW_STYLE(WS_CAPTION.0 | WS_SYSMENU.0 | WS_CLIPCHILDREN.0 | WS_CLIPSIBLINGS.0);

fn local(russian: bool, english: &'static str, translated: &'static str) -> &'static str {
    if russian { translated } else { english }
}

struct SettingsBody {
    computer: String,
    ip: Option<Ipv4Addr>,
    enabled: bool,
    error: Option<String>,
    busy: bool,
}

impl From<&Remote> for SettingsBody {
    fn from(remote: &Remote) -> Self {
        Self {
            computer: remote.computer().to_owned(),
            ip: None,
            enabled: remote.enabled(),
            error: remote.startup_error().map(str::to_owned),
            busy: false,
        }
    }
}

enum Body {
    Settings(SettingsBody),
    Pair { code: String, address: String },
}

#[derive(Clone, Copy)]
pub enum DialogEvent {
    Toggle,
    Close(bool),
    CheckPair,
    Hidden,
}

struct Button {
    handle: HWND,
    text: &'static str,
    hovered: bool,
    surface: Surface,
}

struct Palette {
    base: u32,
    foreground: u32,
    muted: u32,
    card: u32,
    border: u32,
    accent: u32,
    accent_ink: u32,
    button: u32,
    high_contrast: bool,
    light: bool,
}

impl Palette {
    fn load(backdrop: u32) -> Self {
        let theme = Theme::load(false);
        let mut contrast = HIGHCONTRASTW {
            cbSize: size_of::<HIGHCONTRASTW>() as u32,
            ..Default::default()
        };
        let high_contrast = unsafe {
            SystemParametersInfoW(
                SPI_GETHIGHCONTRAST,
                contrast.cbSize,
                Some(std::ptr::from_mut(&mut contrast).cast()),
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
            )
        }
        .is_ok()
            && contrast.dwFlags.0 & HCF_HIGHCONTRASTON.0 != 0;
        if high_contrast {
            let color = |index| 0xff00_0000 | (unsafe { GetSysColor(index) }).swap_bytes() >> 8;
            return Self {
                base: color(COLOR_WINDOW),
                foreground: color(COLOR_WINDOWTEXT),
                muted: color(COLOR_WINDOWTEXT),
                card: color(COLOR_WINDOW),
                border: color(COLOR_WINDOWTEXT),
                accent: color(COLOR_HIGHLIGHT),
                accent_ink: color(COLOR_HIGHLIGHTTEXT),
                button: color(COLOR_BTNTEXT),
                high_contrast,
                light: theme.light,
            };
        }
        let (base, foreground, muted, card, border, button) = if theme.light {
            (
                0xfff8f8f8, 0xff191919, 0xff535353, 0xffeeeeee, 0xffcecece, 0xff1a1a1a,
            )
        } else {
            (
                0xff202020, 0xfff5f5f5, 0xffbdbdbd, 0xff292929, 0xff464646, 0xfff5f5f5,
            )
        };
        let [_, r, g, b] = theme.accent.to_be_bytes();
        let luma = u32::from(r) * 299 + u32::from(g) * 587 + u32::from(b) * 114;
        Self {
            base: if backdrop == SOLID {
                theme.base(backdrop)
            } else {
                base
            },
            foreground,
            muted,
            card,
            border,
            accent: theme.accent,
            accent_ink: if luma >= 145_000 {
                0xff161616
            } else {
                0xffffffff
            },
            button,
            high_contrast,
            light: theme.light,
        }
    }
}

struct DialogState {
    owner: HWND,
    russian: bool,
    dpi: u32,
    palette: Palette,
    body: Body,
    surface: Surface,
    text: Text,
    buttons: Vec<Button>,
    dirty: bool,
    action: Option<DialogEvent>,
    motion: WindowMotion,
}

impl DialogState {
    fn labels(&self) -> [&'static str; 2] {
        let l = |english, translated| local(self.russian, english, translated);
        match &self.body {
            Body::Settings(settings) => [
                if settings.busy {
                    l("Applying…", "Применение…")
                } else if settings.enabled {
                    l("Disable and reset", "Отключить и сбросить")
                } else {
                    l("Enable remote", "Включить пульт")
                },
                l("Close", "Закрыть"),
            ],
            Body::Pair { .. } => [l("Approve", "Принять"), l("Decline", "Отклонить")],
        }
    }

    fn paint(&mut self, hdc: HDC) {
        if self.dirty {
            self.render();
            self.dirty = false;
        }
        self.surface.blit(hdc);
    }

    fn render(&mut self) {
        let dp = |value| s(value, self.dpi);
        let area = |left, top, width, height| rect(dp(left), dp(top), dp(width), dp(height));
        let full = WIDTH - 2.0 * PADDING;
        let line = |top, height| area(PADDING, top, full, height);
        let p = &self.palette;
        let canvas = self.surface.canvas(p.base);
        let l = |english, translated| local(self.russian, english, translated);
        let (heading, instructions) = match &self.body {
            Body::Settings(settings) if settings.enabled => (
                l("Link your phone", "Подключите телефон"),
                l(
                    "Open TrayMixer on your phone and select this PC. Confirm the request here.",
                    "Откройте TrayMixer на телефоне, выберите этот ПК и подтвердите запрос здесь.",
                ),
            ),
            Body::Settings(_) => (
                l("Control TrayMixer from Android", "Управление с Android"),
                l(
                    "Enable the remote and connect your phone to the same local network.",
                    "Включите пульт и подключите телефон к той же локальной сети.",
                ),
            ),
            Body::Pair { .. } => (
                l("Connect Android?", "Подключить Android?"),
                l(
                    "Compare this code with the one on your phone.",
                    "Сверьте этот код с кодом на телефоне.",
                ),
            ),
        };
        self.text.draw(
            &canvas,
            heading,
            Face::DialogHeading,
            p.foreground,
            line(12.0, 32.0),
            StringAlignmentNear,
            0,
        );
        self.text
            .draw_wrapped(&canvas, instructions, Face::Text, p.muted, line(50.0, 43.0));

        let panel = line(101.0, 72.0);
        canvas.round(panel, dp(9.0), p.card);
        canvas.outline(panel, dp(9.0), 1.0, p.border);
        let left = PADDING + 13.0;
        let detail = |top, height| area(left, top, full - 26.0, height);
        match &self.body {
            Body::Settings(settings) => {
                let ready = settings.enabled && !settings.busy && settings.error.is_none();
                let status = if settings.busy {
                    l("Applying changes…", "Применение изменений…")
                } else if settings.error.is_some() {
                    l(
                        "Couldn’t update the remote",
                        "Не удалось изменить состояние пульта",
                    )
                } else if ready {
                    l("Ready to connect", "Готов к подключению")
                } else {
                    l("Remote is off", "Пульт выключен")
                };
                canvas.ellipse(
                    area(left, 120.0, 7.0, 7.0),
                    if ready { p.accent } else { p.muted },
                );
                self.text.draw(
                    &canvas,
                    status,
                    Face::Text,
                    p.foreground,
                    area(left + 15.0, 112.0, full - 41.0, 23.0),
                    StringAlignmentNear,
                    0,
                );
                let address = match settings.ip {
                    Some(ip) => format!("{}  ·  {ip}", settings.computer),
                    None => settings.computer.clone(),
                };
                let secondary = settings.error.as_deref().unwrap_or(&address);
                self.text.draw_wrapped(
                    &canvas,
                    secondary,
                    Face::Text,
                    p.muted,
                    detail(137.0, 34.0),
                );
            }
            Body::Pair { code, address } => {
                self.text.draw(
                    &canvas,
                    code,
                    Face::DialogCode,
                    p.foreground,
                    detail(105.0, 41.0),
                    StringAlignmentNear,
                    0,
                );
                self.text.draw(
                    &canvas,
                    address,
                    Face::Text,
                    p.muted,
                    detail(145.0, 20.0),
                    StringAlignmentNear,
                    0,
                );
            }
        }
        canvas.fill(line(182.0, 1.0), p.border);
    }

    fn paint_button(&mut self, item: &DRAWITEMSTRUCT) {
        let index = item.CtlID.wrapping_sub(1) as usize;
        let Some(button) = self.buttons.get(index) else {
            return;
        };
        let p = &self.palette;
        let primary = index == 0
            && !matches!(&self.body, Body::Settings(settings) if settings.enabled || settings.busy);
        let disabled = item.itemState.0 & ODS_DISABLED.0 != 0;
        let (fill, ink) = if disabled {
            (p.card, p.muted)
        } else if primary {
            (p.accent, p.accent_ink)
        } else {
            (p.card, p.button)
        };
        let part = button.surface.canvas(p.base);
        let accent_fill = primary && !disabled;
        draw_footer_button(
            &part,
            &mut self.text,
            button.text,
            item,
            self.dpi,
            FooterButtonColors {
                fill,
                ink,
                border: (!accent_fill).then_some(p.border),
                focus: if accent_fill { ink } else { p.accent },
            },
            button.hovered,
        );
        button.surface.blit(item.hDC);
    }

    fn post(&mut self, window: HWND, event: DialogEvent) {
        if matches!(event, DialogEvent::CheckPair) && self.action.is_some() {
            return;
        }
        self.action = Some(event);
        let _ = unsafe {
            PostMessageW(
                Some(self.owner),
                DIALOG_EVENT,
                WPARAM(window.0 as _),
                LPARAM(0),
            )
        };
    }
}

pub struct RemoteDialog {
    window: HWND,
    parent: Option<HWND>,
    state: Box<RefCell<DialogState>>,
    _icons: WindowIcons,
    _graphics: GdiPlus,
}

impl Drop for RemoteDialog {
    fn drop(&mut self) {
        unsafe {
            // The owned settings window must be enabled before Windows restores focus to it.
            if let Some(parent) = self.parent {
                let _ = EnableWindow(parent, true);
            }
            let _ = DestroyWindow(self.window);
        }
    }
}

impl RemoteDialog {
    pub fn settings(
        owner: HWND,
        backdrop: u32,
        russian: bool,
        motion: bool,
        remote: &Remote,
    ) -> Result<Self> {
        Self::new(
            owner,
            None,
            backdrop,
            russian,
            motion,
            Body::Settings(remote.into()),
        )
    }

    pub fn pair(
        owner: HWND,
        parent: Option<&Self>,
        backdrop: u32,
        russian: bool,
        motion: bool,
        request: &PairingRequest,
    ) -> Result<Self> {
        Self::new(
            owner,
            parent.map(|dialog| dialog.window),
            backdrop,
            russian,
            motion,
            Body::Pair {
                code: format!("{} {}", &request.code[..3], &request.code[3..]),
                address: request.address.clone(),
            },
        )
    }

    fn new(
        owner: HWND,
        parent: Option<HWND>,
        backdrop: u32,
        russian: bool,
        motion: bool,
        body: Body,
    ) -> Result<Self> {
        let _dpi = SystemDpi::enter();
        let graphics = GdiPlus::start()?;
        let (dpi, work) = screen_bounds();
        let pairing = matches!(body, Body::Pair { .. });
        let (width, height) = (s(WIDTH, dpi) as i32, s(HEIGHT, dpi) as i32);
        let state = Box::new(RefCell::new(DialogState {
            owner,
            russian,
            dpi,
            palette: Palette::load(backdrop),
            body,
            surface: Surface::new(width, height)?,
            text: Text::new(dpi)?,
            buttons: Vec::with_capacity(2),
            dirty: true,
            action: None,
            motion: WindowMotion::new(motion),
        }));
        let title = if pairing {
            local(russian, "Connection request", "Запрос на подключение")
        } else {
            local(russian, "Android remote", "Пульт Android")
        };
        let (frame_width, frame_height) = crate::dialogs::fixed_window_size(width, height, dpi);
        let instance = HINSTANCE(unsafe { GetModuleHandleW(None)? }.0);
        register(instance)?;
        let ex_style = crate::dialogs::FIXED_DIALOG_EX_STYLE
            | if pairing {
                WS_EX_TOPMOST
            } else {
                WINDOW_EX_STYLE(0)
            };
        let window = unsafe {
            CreateWindowExW(
                ex_style,
                CLASS,
                &HSTRING::from(title),
                STYLE,
                work.left + (work.right - work.left - frame_width).max(0) / 2,
                work.top + (work.bottom - work.top - frame_height).max(0) / 2,
                frame_width,
                frame_height,
                parent,
                None,
                Some(instance),
                Some(std::ptr::from_ref(state.as_ref()).cast()),
            )?
        };
        let dialog = Self {
            window,
            parent,
            state,
            _icons: WindowIcons::set(window, dpi),
            _graphics: graphics,
        };
        apply_frame(window, &dialog.state.borrow().palette);
        dialog.build_buttons(instance)?;
        unsafe {
            if let Some(parent) = parent {
                let _ = EnableWindow(parent, false);
            }
            if pairing {
                SetTimer(Some(window), PAIR_TIMER, 400, None);
            }
        }
        dialog.activate();
        let focus = dialog.state.borrow().buttons[1].handle;
        let _ = unsafe { SetFocus(Some(focus)) };
        Ok(dialog)
    }

    fn build_buttons(&self, instance: HINSTANCE) -> Result<()> {
        let (dpi, labels, left_width) = {
            let state = self.state.borrow();
            let left_width = if matches!(state.body, Body::Pair { .. }) {
                112.0
            } else {
                180.0
            };
            (state.dpi, state.labels(), left_width)
        };
        for (index, (bounds, text)) in footer_button_bounds(WIDTH - PADDING, BUTTON_Y, left_width)
            .into_iter()
            .zip(labels)
            .enumerate()
        {
            let [left, top, width, height] = bounds.map(|value| s(value, dpi) as i32);
            let surface = Surface::new(width, height)?;
            let handle = unsafe {
                let button = CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    w!("BUTTON"),
                    &HSTRING::from(text),
                    WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(BS_OWNERDRAW as u32),
                    left,
                    top,
                    width,
                    height,
                    Some(self.window),
                    Some(HMENU((index + 1) as _)),
                    Some(instance),
                    None,
                )?;
                let _ = SetWindowSubclass(button, Some(button_proc), 1, index);
                button
            };
            self.state.borrow_mut().buttons.push(Button {
                handle,
                text,
                hovered: false,
                surface,
            });
        }
        Ok(())
    }

    pub fn close(&self) -> bool {
        self.state.borrow_mut().motion.close(self.window)
    }

    pub fn activate(&self) {
        {
            let mut state = self.state.borrow_mut();
            if state.motion.closing() {
                state.action = None;
            }
            state.motion.show(self.window);
        }
        unsafe {
            let _ = ShowWindow(self.window, SW_SHOW);
            let _ = SetForegroundWindow(self.window);
        }
    }

    pub fn take_event(&self, source: usize) -> Option<DialogEvent> {
        if self.window.0 as usize != source {
            return None;
        }
        self.state.borrow_mut().action.take()
    }

    pub fn window(&self) -> HWND {
        self.window
    }

    pub fn translate_key(window: HWND, message: &MSG) -> bool {
        if !(WM_KEYFIRST..=WM_KEYLAST).contains(&message.message)
            || (message.hwnd != window && !unsafe { IsChild(window, message.hwnd) }.as_bool())
        {
            return false;
        }
        unsafe {
            if message.message == WM_KEYDOWN && message.wParam.0 == VK_ESCAPE.0 as usize {
                let _ = PostMessageW(Some(window), WM_CLOSE, WPARAM(0), LPARAM(0));
                true
            } else if message.message == WM_KEYDOWN && message.wParam.0 == VK_RETURN.0 as usize {
                let focused = GetFocus();
                if !focused.0.is_null() && IsChild(window, focused).as_bool() {
                    SendMessageW(focused, BM_CLICK, None, None);
                }
                true
            } else {
                IsDialogMessageW(window, message).as_bool()
            }
        }
    }

    pub fn set_busy(&self, busy: bool) {
        let mut state = self.state.borrow_mut();
        if let Body::Settings(settings) = &mut state.body {
            settings.busy = busy;
        }
        drop(state);
        self.update_buttons(busy);
    }

    pub fn update(&self, remote: &Remote) {
        self.state.borrow_mut().body = Body::Settings(remote.into());
        self.update_buttons(false);
    }

    pub fn update_address(&self, ip: Option<Ipv4Addr>) {
        let mut state = self.state.borrow_mut();
        if let Body::Settings(settings) = &mut state.body {
            if !settings.enabled || settings.ip == ip {
                return;
            }
            settings.ip = ip;
            state.dirty = true;
        }
        drop(state);
        let _ = unsafe { InvalidateRect(Some(self.window), None, false) };
    }

    fn update_buttons(&self, busy: bool) {
        let (primary, close, label) = {
            let mut state = self.state.borrow_mut();
            let [label, _] = state.labels();
            state.buttons[0].text = label;
            state.dirty = true;
            (state.buttons[0].handle, state.buttons[1].handle, label)
        };
        unsafe {
            if busy && GetFocus() == primary {
                let _ = SetFocus(Some(close));
            }
            let _ = SetWindowTextW(primary, &HSTRING::from(label));
            let _ = EnableWindow(primary, !busy);
            let _ = InvalidateRect(Some(primary), None, false);
            let _ = InvalidateRect(Some(self.window), None, false);
        }
    }
}

fn register(instance: HINSTANCE) -> Result<()> {
    unsafe {
        let mut known = WNDCLASSW::default();
        if GetClassInfoW(Some(instance), CLASS, &mut known).is_err() {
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
    }
    Ok(())
}

fn screen_bounds() -> (u32, RECT) {
    let mut cursor = POINT::default();
    let _ = unsafe { GetCursorPos(&mut cursor) };
    let monitor = unsafe { MonitorFromPoint(cursor, MONITOR_DEFAULTTONEAREST) };
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let _ = unsafe { GetMonitorInfoW(monitor, &mut info) };
    let (mut width, mut height) = (96, 96);
    let _ = unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut width, &mut height) };
    (width.max(1), info.rcWork)
}

fn apply_frame(window: HWND, palette: &Palette) {
    if palette.high_contrast {
        return;
    }
    for (attr, value) in [
        (DWMWA_USE_IMMERSIVE_DARK_MODE, u32::from(!palette.light)),
        (DWMWA_WINDOW_CORNER_PREFERENCE, 2),
        (DWMWA_CAPTION_COLOR, palette.base.swap_bytes() >> 8),
        (DWMWA_TEXT_COLOR, palette.foreground.swap_bytes() >> 8),
    ] {
        let _ =
            unsafe { DwmSetWindowAttribute(window, attr, std::ptr::from_ref(&value).cast(), 4) };
    }
}

fn dialog_state(window: HWND) -> *const RefCell<DialogState> {
    unsafe { GetWindowLongPtrW(window, GWLP_USERDATA) as _ }
}

unsafe extern "system" fn window_proc(window: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if message == WM_NCCALCSIZE {
        return unsafe { crate::dialogs::fixed_client(window, w, l) };
    }
    if message == WM_NCCREATE {
        let info = unsafe { &*(l.0 as *const CREATESTRUCTW) };
        unsafe { SetWindowLongPtrW(window, GWLP_USERDATA, info.lpCreateParams as isize) };
    }
    if message == WM_NCDESTROY {
        unsafe { SetWindowLongPtrW(window, GWLP_USERDATA, 0) };
    }
    if let Some(mut state) =
        unsafe { dialog_state(window).as_ref() }.and_then(|state| state.try_borrow_mut().ok())
    {
        match message {
            WM_PAINT => {
                let mut paint = PAINTSTRUCT::default();
                let dc = unsafe { BeginPaint(window, &mut paint) };
                state.paint(dc);
                let _ = unsafe { EndPaint(window, &paint) };
                return LRESULT(0);
            }
            WM_PRINTCLIENT => {
                state.paint(HDC(w.0 as _));
                return LRESULT(0);
            }
            WM_ERASEBKGND => return LRESULT(1),
            WM_ENTERSIZEMOVE => state.motion.stop_opening(window),
            WM_DRAWITEM => {
                if let Some(item) = unsafe { (l.0 as *const DRAWITEMSTRUCT).as_ref() } {
                    state.paint_button(item);
                    return LRESULT(1);
                }
            }
            WM_TIMER if w.0 == WINDOW_MOTION_TIMER => {
                if state.motion.tick(window) {
                    state.post(window, DialogEvent::Hidden);
                }
                return LRESULT(0);
            }
            WM_COMMAND if (w.0 >> 16) as u32 == BN_CLICKED && !state.motion.closing() => {
                let event = match (&state.body, w.0 & 0xffff) {
                    (Body::Settings(settings), 1) if !settings.busy => Some(DialogEvent::Toggle),
                    (Body::Pair { .. }, 1) => Some(DialogEvent::Close(true)),
                    (_, 2) => Some(DialogEvent::Close(false)),
                    _ => None,
                };
                if let Some(event) = event {
                    state.post(window, event);
                }
                return LRESULT(0);
            }
            WM_CLOSE if !state.motion.closing() => {
                state.post(window, DialogEvent::Close(false));
                return LRESULT(0);
            }
            WM_CLOSE => return LRESULT(0),
            WM_TIMER if w.0 == PAIR_TIMER => {
                state.post(window, DialogEvent::CheckPair);
                return LRESULT(0);
            }
            _ => {}
        }
    }
    unsafe { DefWindowProcW(window, message, w, l) }
}

unsafe extern "system" fn button_proc(
    window: HWND,
    message: u32,
    w: WPARAM,
    l: LPARAM,
    index: usize,
    _data: usize,
) -> LRESULT {
    if matches!(message, WM_MOUSEMOVE | MOUSE_LEAVE)
        && let Ok(parent) = unsafe { GetParent(window) }
        && let Some(state) = unsafe { dialog_state(parent).as_ref() }
        && let Ok(mut state) = state.try_borrow_mut()
        && let Some(button) = state.buttons.get_mut(index)
    {
        let hovered = message == WM_MOUSEMOVE;
        if button.hovered != hovered {
            button.hovered = hovered;
            if hovered {
                let mut track = TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: window,
                    dwHoverTime: 0,
                };
                let _ = unsafe { TrackMouseEvent(&mut track) };
            }
            let _ = unsafe { InvalidateRect(Some(window), None, false) };
        }
    }
    unsafe { DefSubclassProc(window, message, w, l) }
}
