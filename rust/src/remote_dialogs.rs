use std::{cell::RefCell, mem::size_of, time::Instant};

use windows::{
    Win32::{
        Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
        Graphics::{
            Dwm::{
                DWMWA_CAPTION_COLOR, DWMWA_TEXT_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE,
                DWMWA_WINDOW_CORNER_PREFERENCE, DwmSetWindowAttribute,
            },
            Gdi::{
                BeginPaint, ClientToScreen, CreateRoundRectRgn, DeleteObject, EndPaint,
                GetMonitorInfoW, HDC, InvalidateRect, MONITOR_DEFAULTTONEAREST, MONITORINFO,
                MonitorFromPoint, PAINTSTRUCT, SetWindowRgn,
            },
            GdiPlus::{StringAlignmentCenter, StringAlignmentNear},
        },
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW},
            Controls::{DRAWITEMSTRUCT, ODS_FOCUS, ODS_SELECTED},
            HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI},
            Input::KeyboardAndMouse::{
                EnableWindow, GetFocus, IsWindowEnabled, SetFocus, TME_LEAVE, TRACKMOUSEEVENT,
                TrackMouseEvent, VK_ESCAPE, VK_RETURN,
            },
            Shell::{DefSubclassProc, SetWindowSubclass},
            WindowsAndMessaging::*,
        },
    },
    core::{Error, HSTRING, PCWSTR, Result, w},
};

use crate::{
    frosted::{self, FrostedWallpaper, WALLPAPER_READY},
    paint::{FROSTED, Face, GdiPlus, Surface, SystemDpi, Text, Theme, alpha, rect, s},
};

use super::{CommandRequest, PairingRequest, REMOTE_EVENT, Remote, RemoteEvent};

const CLASS: PCWSTR = w!("TrayMixer.Rust.AndroidRemoteDialog");
const WIDTH: f32 = 376.0;
const SETTINGS_HEIGHT: f32 = 252.0;
const PAIR_HEIGHT: f32 = 236.0;
const REVEAL_TIMER: usize = 1;
const PAIR_TIMER: usize = 2;
const TRACK_MOUSE_LEAVE: u32 = 0x02a3;
const WS_STYLE: WINDOW_STYLE =
    WINDOW_STYLE(WS_CAPTION.0 | WS_SYSMENU.0 | WS_CLIPCHILDREN.0 | WS_CLIPSIBLINGS.0);

pub fn settings_dialog(
    owner: HWND,
    backdrop: u32,
    russian: bool,
    remote: &mut Remote,
    mut commands: impl FnMut(CommandRequest),
) {
    let title = local(russian, "Android remote", "Пульт Android");
    let body = Body::Settings(SettingsBody::read(remote, russian));
    if let Err(error) = show(
        owner,
        backdrop,
        russian,
        title,
        body,
        Some(remote),
        None,
        &mut commands,
    ) {
        show_failure(owner, title, &error);
    }
}

pub fn pair_dialog(owner: HWND, backdrop: u32, russian: bool, request: &PairingRequest) -> bool {
    pair(owner, backdrop, russian, request, None, &mut |_| {})
}

fn pair(
    owner: HWND,
    backdrop: u32,
    russian: bool,
    request: &PairingRequest,
    remote: Option<&mut Remote>,
    commands: &mut dyn FnMut(CommandRequest),
) -> bool {
    if !request.alive() {
        return false;
    }
    let title = local(russian, "Connection request", "Запрос на подключение");
    let body = Body::Pair {
        code: format!("{} {}", &request.code[..3], &request.code[3..]),
        address: request.address.clone(),
    };
    match show(
        owner,
        backdrop,
        russian,
        title,
        body,
        remote,
        Some(request),
        commands,
    ) {
        Ok(approved) => approved && request.alive(),
        Err(error) => {
            show_failure(owner, title, &error);
            false
        }
    }
}

fn local(russian: bool, english: &'static str, translated: &'static str) -> &'static str {
    if russian { translated } else { english }
}

fn show_failure(owner: HWND, title: &str, error: &Error) {
    let owner = (!owner.0.is_null()).then_some(owner);
    let _ = unsafe {
        MessageBoxW(
            owner,
            &HSTRING::from(error.to_string()),
            &HSTRING::from(title),
            MB_OK | MB_ICONERROR,
        )
    };
}

struct SettingsBody {
    note: &'static str,
    address: String,
    status: String,
    toggle: &'static str,
}

impl SettingsBody {
    fn read(remote: &Remote, russian: bool) -> Self {
        let l = |english, translated| local(russian, english, translated);
        let enabled = remote.enabled();
        let mut settings = if enabled {
            Self {
                note: l(
                    "Open TrayMixer on your phone and select this PC. The request will appear here in Windows.",
                    "Откройте TrayMixer на телефоне и выберите этот ПК. Запрос появится здесь, в Windows.",
                ),
                address: remote.address(),
                status: l("Ready to connect", "Готов к подключению").into(),
                toggle: l("Disable and reset", "Отключить и сбросить"),
            }
        } else {
            Self {
                note: l(
                    "Enable the remote to connect a phone on the same local network.",
                    "Включите пульт, чтобы подключить телефон в одной локальной сети.",
                ),
                address: String::new(),
                status: l("Remote is off", "Пульт выключен").into(),
                toggle: l("Enable remote", "Включить пульт"),
            }
        };
        if let Some(error) = remote.startup_error() {
            settings.status = error.to_owned();
        }
        settings
    }
}

enum Body {
    Settings(SettingsBody),
    Pair { code: String, address: String },
}

#[derive(Clone, Copy)]
enum Action {
    Toggle,
    Close(bool),
}

struct Button {
    handle: HWND,
    text: &'static str,
    primary: bool,
    surface: Surface,
}

struct Dialog {
    russian: bool,
    dpi: u32,
    theme: Theme,
    backdrop: u32,
    body: Body,
    surface: Surface,
    text: Text,
    buttons: Vec<Button>,
    action: Option<Action>,
    fade: Option<Instant>,
    wallpaper: Option<FrostedWallpaper>,
}

impl Dialog {
    fn button(&self, id: u32) -> Option<&Button> {
        self.buttons.get(id.saturating_sub(1) as usize)
    }

    fn paint(&mut self, window: HWND, hdc: HDC) {
        let x = s(18.0, self.dpi);
        let width = s(340.0, self.dpi);
        let baseline = |top, height| rect(x, s(top, self.dpi), width, s(height, self.dpi));
        let base = self.theme.base(self.backdrop);
        let body = self.surface.canvas(base);
        if let Some(wallpaper) = &self.wallpaper {
            let mut origin = POINT::default();
            if unsafe { ClientToScreen(window, &mut origin) }.as_bool() {
                let area = RECT {
                    left: origin.x,
                    top: origin.y,
                    right: origin.x + self.surface.width,
                    bottom: origin.y + self.surface.height,
                };
                if let Some(image) = wallpaper.prepare(area, self.dpi) {
                    let tint = if self.backdrop == FROSTED {
                        alpha(base, if self.theme.light { 200 } else { 104 })
                    } else {
                        frosted::surface_tint(base, self.backdrop)
                    };
                    body.wallpaper(
                        &image,
                        rect(
                            0.0,
                            0.0,
                            self.surface.width as f32,
                            self.surface.height as f32,
                        ),
                        tint,
                    );
                }
            }
        }
        let foreground = if self.theme.light {
            0xff1b1b1b
        } else {
            0xfff4f4f4
        };
        let muted = if self.theme.light {
            0xff555555
        } else {
            0xffc1c1c1
        };
        let field = field_color(&self.theme, self.backdrop);
        let l = |english, translated| local(self.russian, english, translated);
        match &self.body {
            Body::Settings(settings) => {
                self.text.draw(
                    &body,
                    l("Android remote", "Пульт Android"),
                    Face::DialogHeading,
                    foreground,
                    baseline(17.0, 32.0),
                    StringAlignmentNear,
                    0,
                );
                self.text.draw_wrapped(
                    &body,
                    settings.note,
                    Face::Text,
                    muted,
                    baseline(53.0, 49.0),
                );
                self.text.draw_wrapped(
                    &body,
                    &settings.address,
                    Face::Text,
                    muted,
                    baseline(124.0, 26.0),
                );
                self.text.draw_wrapped(
                    &body,
                    &settings.status,
                    Face::Text,
                    muted,
                    baseline(166.0, 29.0),
                );
            }
            Body::Pair { code, address } => {
                self.text.draw(
                    &body,
                    l("Connect Android?", "Подключить Android?"),
                    Face::DialogHeading,
                    foreground,
                    baseline(17.0, 32.0),
                    StringAlignmentNear,
                    0,
                );
                self.text.draw_wrapped(
                    &body,
                    l(
                        "Compare the code on your phone. Approve if it matches.",
                        "Сверьте код на телефоне. Если он совпадает, подтвердите подключение.",
                    ),
                    Face::Text,
                    muted,
                    baseline(50.0, 42.0),
                );
                let area = baseline(105.0, 42.0);
                let shape = rect(
                    area.X + 0.5,
                    area.Y + 0.5,
                    area.Width - 1.0,
                    area.Height - 1.0,
                );
                let radius = s(7.0, self.dpi);
                body.round(shape, radius, field);
                body.outline(shape, radius, 1.0, border_color(&self.theme));
                let padding = s(10.0, self.dpi);
                self.text.draw(
                    &body,
                    code,
                    Face::DialogCode,
                    self.theme.accent,
                    rect(
                        area.X + padding,
                        area.Y,
                        area.Width - padding * 2.0,
                        area.Height,
                    ),
                    StringAlignmentNear,
                    0,
                );
                self.text
                    .draw_wrapped(&body, address, Face::Text, muted, baseline(155.0, 20.0));
            }
        }
        self.surface.blit(hdc);
    }

    fn paint_button(&mut self, item: &DRAWITEMSTRUCT) {
        let Some(button) = self.buttons.get(item.CtlID.saturating_sub(1) as usize) else {
            return;
        };
        let foreground = if self.theme.light {
            0xff1b1b1b
        } else {
            0xfff4f4f4
        };
        let (fill, text) = if button.primary {
            (self.theme.accent, accent_ink(self.theme.accent))
        } else {
            (field_color(&self.theme, self.backdrop), foreground)
        };
        let part = button.surface.canvas(self.theme.base(self.backdrop));
        let focused = item.itemState.0 & ODS_FOCUS.0 != 0;
        let pressed = item.itemState.0 & ODS_SELECTED.0 != 0;
        let width = button.surface.width as f32;
        let height = button.surface.height as f32;
        let inset = rect(0.5, 0.5, width - 1.0, height - 1.0);
        let radius = s(8.0, self.dpi);
        part.round(inset, radius, fill);
        let mut cursor = POINT::default();
        if unsafe { GetCursorPos(&mut cursor) }.is_ok()
            && unsafe { WindowFromPoint(cursor) } == button.handle
        {
            part.round(inset, radius, alpha(text, if pressed { 35 } else { 17 }));
        }
        if !button.primary || focused {
            part.outline(
                inset,
                radius,
                1.0,
                if focused {
                    self.theme.accent
                } else {
                    border_color(&self.theme)
                },
            );
        }
        if button.primary && focused {
            let margin = s(2.0, self.dpi);
            let outline = rect(
                inset.X + margin,
                inset.Y + margin,
                inset.Width - margin * 2.0,
                inset.Height - margin * 2.0,
            );
            part.outline(outline, s(4.0, self.dpi), 1.0, text);
        }
        self.text.draw(
            &part,
            button.text,
            Face::Text,
            text,
            rect(0.0, 0.0, width, height),
            StringAlignmentCenter,
            0,
        );
        button.surface.blit(item.hDC);
    }
}

fn field_color(theme: &Theme, backdrop: u32) -> u32 {
    match (theme.light, backdrop) {
        (true, _) => 0xffffffff,
        (false, FROSTED) => 0xff231717,
        (false, _) => 0xff2b2b2b,
    }
}

fn border_color(theme: &Theme) -> u32 {
    if theme.light { 0xffc1c1c1 } else { 0xff4b4b4b }
}

fn accent_ink(accent: u32) -> u32 {
    let r = (accent >> 16) & 255;
    let g = (accent >> 8) & 255;
    let b = accent & 255;
    if r * 299 + g * 587 + b * 114 >= 145_000 {
        0xff161616
    } else {
        0xffffffff
    }
}

struct Window(HWND);

impl Drop for Window {
    fn drop(&mut self) {
        let _ = unsafe { DestroyWindow(self.0) };
    }
}

struct ModalOwner(Option<HWND>);

impl ModalOwner {
    fn disable(owner: HWND) -> Self {
        if !owner.0.is_null() && unsafe { IsWindowEnabled(owner) }.as_bool() {
            let _ = unsafe { EnableWindow(owner, false) };
            Self(Some(owner))
        } else {
            Self(None)
        }
    }
}

impl Drop for ModalOwner {
    fn drop(&mut self) {
        if let Some(owner) = self.0 {
            unsafe {
                let _ = EnableWindow(owner, true);
                if IsWindowVisible(owner).as_bool() {
                    let _ = SetForegroundWindow(owner);
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn show(
    owner: HWND,
    backdrop: u32,
    russian: bool,
    title: &str,
    body: Body,
    mut remote: Option<&mut Remote>,
    request: Option<&PairingRequest>,
    commands: &mut dyn FnMut(CommandRequest),
) -> Result<bool> {
    let _dpi = SystemDpi::enter();
    let _graphics = GdiPlus::start()?;
    let pairing = matches!(body, Body::Pair { .. });
    let (dpi, work) = screen_bounds();
    let theme = Theme::load(backdrop == FROSTED);
    let width = s(WIDTH, dpi) as i32;
    let height = s(
        if pairing {
            PAIR_HEIGHT
        } else {
            SETTINGS_HEIGHT
        },
        dpi,
    ) as i32;
    let dialog = RefCell::new(Dialog {
        russian,
        dpi,
        theme,
        backdrop,
        body,
        surface: Surface::new(width, height)?,
        text: Text::new(dpi)?,
        buttons: Vec::with_capacity(2),
        action: None,
        fade: None,
        wallpaper: None,
    });
    let fade = menu_animation();
    let ex_style = WS_EX_DLGMODALFRAME
        | WS_EX_WINDOWEDGE
        | WS_EX_CONTROLPARENT
        | if fade {
            WS_EX_LAYERED
        } else {
            WINDOW_EX_STYLE(0)
        }
        | if pairing {
            WS_EX_TOPMOST
        } else {
            WINDOW_EX_STYLE(0)
        };
    let (frame_width, frame_height) = crate::dialogs::fixed_window_size(width, height, dpi);
    let instance = HINSTANCE(unsafe { GetModuleHandleW(None)? }.0);
    register(instance)?;
    let _modal = ModalOwner::disable(owner);
    let window = Window(unsafe {
        CreateWindowExW(
            ex_style,
            CLASS,
            &HSTRING::from(title),
            WS_STYLE,
            work.left + (work.right - work.left - frame_width) / 2,
            work.top + (work.bottom - work.top - frame_height) / 2,
            frame_width,
            frame_height,
            None,
            None,
            Some(instance),
            Some(std::ptr::from_ref(&dialog).cast()),
        )?
    });
    {
        let state = dialog.borrow();
        apply_frame(window.0, &state.theme, backdrop);
    }
    if frosted::enabled(backdrop) {
        dialog.borrow_mut().wallpaper = Some(FrostedWallpaper::new(window.0));
    }
    build_buttons(window.0, instance, &dialog)?;
    unsafe {
        if fade {
            let _ = SetLayeredWindowAttributes(window.0, COLORREF(0), 153, LWA_ALPHA);
            dialog.borrow_mut().fade = Some(Instant::now());
            SetTimer(Some(window.0), REVEAL_TIMER, 15, None);
        }
        if pairing {
            SetTimer(Some(window.0), PAIR_TIMER, 500, None);
        }
        let _ = ShowWindow(window.0, SW_SHOW);
        let _ = SetForegroundWindow(window.0);
        let focus = usize::from(pairing);
        let initial_focus = dialog
            .borrow()
            .buttons
            .get(focus)
            .map(|button| button.handle);
        let _ = SetFocus(initial_focus);
    }

    let mut message = MSG::default();
    loop {
        match unsafe { GetMessageW(&mut message, None, 0, 0) }.0 {
            0 => {
                unsafe { PostQuitMessage(message.wParam.0 as i32) };
                return Ok(false);
            }
            -1 => return Err(Error::from_thread()),
            _ => {}
        }
        if request.is_some_and(|request| !request.alive()) {
            return Ok(false);
        }
        if message.message == REMOTE_EVENT
            && let Some(remote) = remote.as_deref_mut()
        {
            while let Some(event) = remote.next_event() {
                match event {
                    RemoteEvent::Command(request) => commands(request),
                    RemoteEvent::Pairing(request) if !pairing => {
                        let approved = pair(
                            window.0,
                            backdrop,
                            russian,
                            &request,
                            Some(remote),
                            commands,
                        );
                        request.approve(approved);
                    }
                    RemoteEvent::Pairing(request) => request.approve(false),
                }
            }
            continue;
        }
        if message.message == WM_KEYDOWN && message.wParam.0 == VK_ESCAPE.0 as usize {
            return Ok(false);
        }
        unsafe {
            if message.message == WM_KEYDOWN && message.wParam.0 == VK_RETURN.0 as usize {
                let focused = GetFocus();
                if message.hwnd == focused {
                    SendMessageW(focused, BM_CLICK, None, None);
                }
            } else if !IsDialogMessageW(window.0, &message).as_bool() {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
        let action = dialog.borrow_mut().action.take();
        match action {
            Some(Action::Close(result)) => return Ok(result),
            Some(Action::Toggle) => {
                let Some(remote) = remote.as_deref_mut() else {
                    continue;
                };
                remote.toggle();
                let updated = SettingsBody::read(remote, russian);
                let mut state = dialog.borrow_mut();
                let button = &mut state.buttons[0];
                button.text = updated.toggle;
                let handle = button.handle;
                state.body = Body::Settings(updated);
                drop(state);
                unsafe {
                    let _ = SetWindowTextW(handle, &HSTRING::from(dialog.borrow().buttons[0].text));
                    let _ = InvalidateRect(Some(window.0), None, false);
                    let _ = InvalidateRect(Some(handle), None, false);
                }
            }
            None => {}
        }
    }
}

fn register(instance: HINSTANCE) -> Result<()> {
    unsafe {
        let mut known = WNDCLASSW::default();
        if GetClassInfoW(Some(instance), CLASS, &mut known).is_ok() {
            return Ok(());
        }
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
    Ok(())
}

fn build_buttons(window: HWND, instance: HINSTANCE, dialog: &RefCell<Dialog>) -> Result<()> {
    let (dpi, russian, pairing, primary) = {
        let state = dialog.borrow();
        match &state.body {
            Body::Settings(settings) => (state.dpi, state.russian, false, settings.toggle),
            Body::Pair { .. } => (
                state.dpi,
                state.russian,
                true,
                local(state.russian, "Approve", "Принять"),
            ),
        }
    };
    let buttons = if pairing {
        [
            (194.0, 185.0, 164.0, primary),
            (18.0, 185.0, 164.0, local(russian, "Decline", "Отклонить")),
        ]
    } else {
        [
            (18.0, 201.0, 202.0, primary),
            (232.0, 201.0, 126.0, local(russian, "Close", "Закрыть")),
        ]
    };
    for (index, (left, top, width, text)) in buttons.into_iter().enumerate() {
        let width = s(width, dpi) as i32;
        let height = s(34.0, dpi) as i32;
        let button = unsafe {
            let button = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("BUTTON"),
                &HSTRING::from(text),
                WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(BS_OWNERDRAW as u32),
                s(left, dpi) as i32,
                s(top, dpi) as i32,
                width,
                height,
                Some(window),
                Some(HMENU((index + 1) as _)),
                Some(instance),
                None,
            )?;
            let _ = SetWindowSubclass(button, Some(button_proc), 1, 0);
            let diameter = s(8.0, dpi) as i32 * 2;
            let clipping = CreateRoundRectRgn(0, 0, width + 1, height + 1, diameter, diameter);
            if !clipping.0.is_null() && SetWindowRgn(button, Some(clipping), true) == 0 {
                let _ = DeleteObject(clipping.into());
            }
            button
        };
        let new = Button {
            handle: button,
            text,
            primary: index == 0,
            surface: Surface::new(width, height)?,
        };
        dialog.borrow_mut().buttons.push(new);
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

fn menu_animation() -> bool {
    let mut enabled = 0_u32;
    let mut contrast = HIGHCONTRASTW {
        cbSize: size_of::<HIGHCONTRASTW>() as u32,
        ..Default::default()
    };
    unsafe {
        SystemParametersInfoW(
            SPI_GETMENUANIMATION,
            0,
            Some(std::ptr::from_mut(&mut enabled).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
        .is_ok()
            && enabled != 0
            && SystemParametersInfoW(
                SPI_GETHIGHCONTRAST,
                contrast.cbSize,
                Some(std::ptr::from_mut(&mut contrast).cast()),
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
            )
            .is_ok()
            && contrast.dwFlags.0 & HCF_HIGHCONTRASTON.0 == 0
    }
}

fn apply_frame(window: HWND, theme: &Theme, backdrop: u32) {
    let foreground: u32 = if theme.light { 0xff1b1b1b } else { 0xfff4f4f4 };
    for (attr, value) in [
        (DWMWA_USE_IMMERSIVE_DARK_MODE, u32::from(!theme.light)),
        (DWMWA_WINDOW_CORNER_PREFERENCE, 2),
        (DWMWA_CAPTION_COLOR, theme.base(backdrop).swap_bytes() >> 8),
        (DWMWA_TEXT_COLOR, foreground.swap_bytes() >> 8),
    ] {
        let _ =
            unsafe { DwmSetWindowAttribute(window, attr, std::ptr::from_ref(&value).cast(), 4) };
    }
}

unsafe extern "system" fn window_proc(window: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if message == WM_NCCALCSIZE {
        return unsafe { crate::dialogs::fixed_client(window, w, l) };
    }
    if message == WM_NCCREATE {
        let info = unsafe { &*(l.0 as *const CREATESTRUCTW) };
        unsafe { SetWindowLongPtrW(window, GWLP_USERDATA, info.lpCreateParams as isize) };
    }
    let state =
        unsafe { (GetWindowLongPtrW(window, GWLP_USERDATA) as *const RefCell<Dialog>).as_ref() };
    if let Some(state) = state.and_then(|state| state.try_borrow_mut().ok()) {
        let mut state = state;
        match message {
            WM_PAINT => {
                let mut paint = PAINTSTRUCT::default();
                let dc = unsafe { BeginPaint(window, &mut paint) };
                state.paint(window, dc);
                let _ = unsafe { EndPaint(window, &paint) };
                return LRESULT(0);
            }
            WM_PRINTCLIENT => {
                state.paint(window, HDC(w.0 as _));
                return LRESULT(0);
            }
            WM_MOVE | WALLPAPER_READY => {
                let _ = unsafe { InvalidateRect(Some(window), None, false) };
                return LRESULT(0);
            }
            WM_ERASEBKGND => return LRESULT(1),
            WM_DRAWITEM => {
                if let Some(item) = unsafe { (l.0 as *const DRAWITEMSTRUCT).as_ref() } {
                    state.paint_button(item);
                    return LRESULT(1);
                }
            }
            WM_COMMAND if (w.0 >> 16) as u32 == BN_CLICKED => {
                let id = (w.0 & 0xffff) as u32;
                if state.button(id).is_some() && (1..=2).contains(&id) {
                    state.action = Some(match (&state.body, id) {
                        (Body::Settings(_), 1) => Action::Toggle,
                        (Body::Pair { .. }, 1) => Action::Close(true),
                        _ => Action::Close(false),
                    });
                    return LRESULT(0);
                }
            }
            WM_CLOSE => {
                state.action = Some(Action::Close(false));
                return LRESULT(0);
            }
            WM_TIMER if w.0 == REVEAL_TIMER => {
                if let Some(start) = state.fade {
                    let remaining = 1.0 - (start.elapsed().as_secs_f32() / 0.16).min(1.0);
                    let opacity = 1.0 - 0.4 * remaining.powi(3);
                    let _ = unsafe {
                        SetLayeredWindowAttributes(
                            window,
                            COLORREF(0),
                            (opacity * 255.0).round() as u8,
                            LWA_ALPHA,
                        )
                    };
                    if remaining <= 0.0 {
                        state.fade = None;
                        let _ = unsafe { KillTimer(Some(window), REVEAL_TIMER) };
                    }
                }
                return LRESULT(0);
            }
            WM_TIMER if w.0 == PAIR_TIMER => return LRESULT(0),
            _ => {}
        }
    }
    if message == WM_NCDESTROY {
        unsafe { SetWindowLongPtrW(window, GWLP_USERDATA, 0) };
    }
    unsafe { DefWindowProcW(window, message, w, l) }
}

unsafe extern "system" fn button_proc(
    window: HWND,
    message: u32,
    w: WPARAM,
    l: LPARAM,
    _id: usize,
    _data: usize,
) -> LRESULT {
    if message == WM_MOUSEMOVE {
        let mut track = TRACKMOUSEEVENT {
            cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
            dwFlags: TME_LEAVE,
            hwndTrack: window,
            dwHoverTime: 0,
        };
        let _ = unsafe { TrackMouseEvent(&mut track) };
    }
    if matches!(message, WM_MOUSEMOVE | TRACK_MOUSE_LEAVE) {
        let _ = unsafe { InvalidateRect(Some(window), None, false) };
    }
    unsafe { DefSubclassProc(window, message, w, l) }
}
