use std::{cell::RefCell, mem::size_of};

use windows::{
    Win32::{
        Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
        Graphics::{
            Dwm::{
                DWMWA_CAPTION_COLOR, DWMWA_TEXT_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE,
                DWMWA_WINDOW_CORNER_PREFERENCE, DwmSetWindowAttribute,
            },
            Gdi::*,
            GdiPlus::{StringAlignmentCenter, StringAlignmentNear},
        },
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            Controls::*,
            HiDpi::{GetDpiForMonitor, GetDpiForWindow, GetSystemMetricsForDpi, MDT_EFFECTIVE_DPI},
            Input::KeyboardAndMouse::*,
            Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
            WindowsAndMessaging::*,
        },
    },
    core::{HSTRING, PCWSTR, Result, w},
};

use crate::{
    flyout::{self, Entry as MenuEntry, Placement},
    frosted::{self, FrostedWallpaper, WALLPAPER_READY},
    paint::{Canvas, FROSTED, Face, GdiPlus, Surface, SystemDpi, Text, Theme, alpha, rect, s},
};

const CLASS: PCWSTR = w!("TrayMixer.Rust.SettingsDialog");
const FIRST: usize = 200;
const EDIT: usize = 201;
const RESET: usize = 202;
const SAVE: usize = 203;
const RUN_COMMAND: u32 = WM_APP + 55;
const STYLE: WINDOW_STYLE =
    WINDOW_STYLE(WS_CAPTION.0 | WS_SYSMENU.0 | WS_CLIPCHILDREN.0 | WS_CLIPSIBLINGS.0);
const EX_STYLE: WINDOW_EX_STYLE =
    WINDOW_EX_STYLE(WS_EX_DLGMODALFRAME.0 | WS_EX_WINDOWEDGE.0 | WS_EX_CONTROLPARENT.0);
const KEY_SHIFT: u32 = 0x10000;
const KEY_CTRL: u32 = 0x20000;
const KEY_ALT: u32 = 0x40000;
pub type SliderChoice = (String, String, String, String);

pub(crate) fn fixed_frame(dpi: u32) -> (i32, i32, i32) {
    let metric = |key| unsafe { GetSystemMetricsForDpi(key, dpi) };
    let horizontal = metric(SM_CXFIXEDFRAME);
    let vertical = metric(SM_CYFIXEDFRAME);
    (horizontal, vertical, metric(SM_CYCAPTION))
}

pub(crate) fn fixed_window_size(width: i32, height: i32, dpi: u32) -> (i32, i32) {
    let (horizontal, vertical, caption) = fixed_frame(dpi);
    (width + 2 * horizontal, height + 2 * vertical + caption)
}

pub(crate) unsafe fn fixed_client(window: HWND, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let bounds = if wparam.0 == 0 {
        unsafe { &mut *(lparam.0 as *mut RECT) }
    } else {
        unsafe { &mut (*(lparam.0 as *mut NCCALCSIZE_PARAMS)).rgrc[0] }
    };
    let (horizontal, vertical, caption) = fixed_frame(unsafe { GetDpiForWindow(window) }.max(96));
    bounds.left += horizontal;
    bounds.right -= horizontal;
    bounds.top += vertical + caption;
    bounds.bottom -= vertical;
    LRESULT(0)
}
type NameApply<'a> = dyn FnMut(&str, Option<&str>) -> bool + 'a;
type ShortcutApply<'a> = dyn FnMut(u32) -> std::result::Result<(), String> + 'a;

pub fn slider_name_dialog(
    owner: HWND,
    backdrop: u32,
    russian: bool,
    choices: &[SliderChoice],
    apply: impl FnMut(&str, Option<&str>) -> bool,
) {
    if !choices.is_empty() {
        open(
            owner,
            backdrop,
            russian,
            Model::Names {
                choices: choices.to_vec(),
                selected: 0,
                apply: Box::new(apply),
            },
        );
    }
}

pub fn shortcut_dialog(
    owner: HWND,
    backdrop: u32,
    russian: bool,
    current: u32,
    unavailable: bool,
    apply: impl FnMut(u32) -> std::result::Result<(), String>,
) {
    open(
        owner,
        backdrop,
        russian,
        Model::Shortcut {
            original: current,
            pending: current,
            unavailable,
            apply: Box::new(apply),
        },
    );
}

enum Model<'a> {
    Names {
        choices: Vec<SliderChoice>,
        selected: usize,
        apply: Box<NameApply<'a>>,
    },
    Shortcut {
        original: u32,
        pending: u32,
        unavailable: bool,
        apply: Box<ShortcutApply<'a>>,
    },
}

struct Dialog<'a> {
    model: Model<'a>,
    window: HWND,
    first: HWND,
    edit: HWND,
    reset: HWND,
    save: HWND,
    dpi: u32,
    russian: bool,
    expanded: bool,
    status: String,
    theme: Theme,
    base: u32,
    foreground: u32,
    field: u32,
    border: u32,
    muted: u32,
    status_color: u32,
    backdrop: u32,
    wallpaper: Option<FrostedWallpaper>,
    brush: HBRUSH,
    edit_font: HFONT,
    painter: Text,
}

impl Drop for Dialog<'_> {
    fn drop(&mut self) {
        unsafe {
            if !self.edit_font.is_invalid() {
                let _ = DeleteObject(self.edit_font.into());
            }
            if !self.brush.is_invalid() {
                let _ = DeleteObject(self.brush.into());
            }
        }
    }
}

fn open(owner: HWND, backdrop: u32, russian: bool, model: Model<'_>) {
    let owner = (!owner.0.is_null()).then_some(owner);
    if let Err(error) = show(owner, backdrop, russian, model) {
        let error = HSTRING::from(error.to_string());
        unsafe { MessageBoxW(owner, &error, w!("TrayMixer"), MB_OK | MB_ICONERROR) };
    }
}

fn show(owner: Option<HWND>, backdrop: u32, russian: bool, model: Model<'_>) -> Result<()> {
    let _dpi = SystemDpi::enter();
    let _gdiplus = GdiPlus::start()?;
    let names = matches!(model, Model::Names { .. });
    let title = if names {
        text(russian, "Slider names", "Названия ползунков")
    } else {
        text(russian, "Keyboard shortcut", "Горячая клавиша")
    };
    let title = HSTRING::from(title);
    let dimensions = if names {
        (416.0, 193.0)
    } else {
        (396.0, 174.0)
    };
    let mut cursor = POINT::default();
    unsafe { GetCursorPos(&mut cursor)? };
    let monitor = unsafe { MonitorFromPoint(cursor, MONITOR_DEFAULTTONEAREST) };
    let mut monitor_info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    unsafe { GetMonitorInfoW(monitor, &mut monitor_info).ok()? };
    let mut dpi = owner
        .map_or(96, |owner| unsafe { GetDpiForWindow(owner) })
        .max(96);
    let mut monitor_y = dpi;
    let _ = unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut monitor_y) };
    let theme = Theme::load(backdrop == FROSTED);
    let light = theme.light;
    let field = match (light, backdrop == FROSTED) {
        (true, _) => 0xffff_ffff,
        (false, true) => 0xff23_1717,
        (false, false) => 0xff2b_2b2b,
    };
    let painter = Text::new(dpi)?;
    let dialog = RefCell::new(Dialog {
        model,
        window: HWND::default(),
        first: HWND::default(),
        edit: HWND::default(),
        reset: HWND::default(),
        save: HWND::default(),
        dpi,
        russian,
        expanded: false,
        status: String::new(),
        base: theme.base(backdrop),
        foreground: if light { 0xff1b_1b1b } else { 0xfff4_f4f4 },
        border: if light { 0xffc1_c1c1 } else { 0xff4b_4b4b },
        muted: if light { 0xff55_5555 } else { 0xffb5_b5b5 },
        status_color: if light { 0xff91_2825 } else { 0xffff_aa9f },
        backdrop,
        wallpaper: None,
        field,
        theme,
        brush: unsafe { CreateSolidBrush(colorref(field)) },
        edit_font: HFONT::default(),
        painter,
    });
    let instance = HINSTANCE(unsafe { GetModuleHandleW(None)? }.0);
    let class = WNDCLASSW {
        lpszClassName: CLASS,
        lpfnWndProc: Some(window_proc),
        hInstance: instance,
        hCursor: unsafe { LoadCursorW(None, IDC_ARROW)? },
        ..Default::default()
    };
    unsafe { RegisterClassW(&class) };
    let work = monitor_info.rcWork;
    let (width, height) = fixed_window_size(
        s(dimensions.0, dpi) as i32,
        s(dimensions.1, dpi) as i32,
        dpi,
    );
    let window = unsafe {
        CreateWindowExW(
            EX_STYLE,
            CLASS,
            &title,
            STYLE,
            work.left + (work.right - work.left - width) / 2,
            work.top + (work.bottom - work.top - height) / 2,
            width,
            height,
            None,
            None,
            Some(instance),
            Some((&raw const dialog).cast()),
        )?
    };
    let window_guard = DialogWindow(window);
    {
        let mut dialog = dialog.borrow_mut();
        dialog.window = window;
        if frosted::enabled(backdrop) {
            dialog.wallpaper = Some(FrostedWallpaper::new(window));
        }
        dialog.apply_caption();
        dialog.controls()?;
    }
    let original_owner_enabled =
        owner.is_some_and(|owner| unsafe { IsWindowEnabled(owner) }.as_bool());
    if let Some(owner) = owner.filter(|_| original_owner_enabled) {
        let _ = unsafe { EnableWindow(owner, false) };
    }
    unsafe {
        let _ = ShowWindow(window, SW_SHOW);
        let _ = SetForegroundWindow(window);
        let _ = SetFocus(Some(dialog.borrow().first));
    }
    let result = modal_loop(window, &dialog);
    flyout::close(window);
    if let Some(owner) = owner.filter(|_| original_owner_enabled) {
        unsafe {
            let _ = EnableWindow(owner, true);
            if IsWindowVisible(owner).as_bool() {
                let _ = SetForegroundWindow(owner);
            }
        }
    }
    drop(window_guard);
    result
}

struct DialogWindow(HWND);

impl Drop for DialogWindow {
    fn drop(&mut self) {
        if unsafe { IsWindow(Some(self.0)) }.as_bool() {
            let _ = unsafe { DestroyWindow(self.0) };
        }
    }
}

fn modal_loop(window: HWND, dialog: &RefCell<Dialog<'_>>) -> Result<()> {
    let mut message = MSG::default();
    while unsafe { IsWindow(Some(window)) }.as_bool() {
        match unsafe { GetMessageW(&mut message, None, 0, 0) }.0 {
            -1 => return Err(windows::core::Error::from_thread()),
            0 => {
                unsafe { PostQuitMessage(message.wParam.0 as i32) };
                break;
            }
            _ => {}
        }
        if message.hwnd == window && message.message == RUN_COMMAND {
            let command = message.wParam.0;
            if command == FIRST {
                pick_name(dialog);
            } else {
                dialog.borrow_mut().commit(command);
            }
            continue;
        }
        if message.hwnd == window && message.message == flyout::FLYOUT_CLOSED {
            let mut state = dialog.borrow_mut();
            state.expanded = false;
            if let Model::Names {
                choices, selected, ..
            } = &mut state.model
                && let Some(index) = message
                    .wParam
                    .0
                    .checked_sub(1)
                    .filter(|&index| index < choices.len())
            {
                *selected = index;
                state.load_choice();
            }
            let _ = unsafe { InvalidateRect(Some(state.first), None, false) };
            continue;
        }
        if flyout::is_open(window) {
            unsafe {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
            continue;
        }
        if matches!(message.message, WM_KEYDOWN | WM_SYSKEYDOWN) {
            let vk = message.wParam.0 as u32;
            if vk == VK_ESCAPE.0 as u32 {
                break;
            }
            let focused = unsafe { GetFocus() };
            let mut state = dialog.borrow_mut();
            if focused == state.first {
                if matches!(state.model, Model::Names { .. })
                    && [VK_RETURN, VK_SPACE, VK_DOWN, VK_F4]
                        .iter()
                        .any(|key| u32::from(key.0) == vk)
                {
                    state.schedule(FIRST);
                    continue;
                }
                if let Model::Shortcut { pending, .. } = &mut state.model {
                    let mods = keyboard_modifiers();
                    if mods & (KEY_CTRL | KEY_ALT) != 0 {
                        if crate::settings::valid_shortcut(vk | mods) {
                            *pending = vk | mods;
                            state.sync_shortcut();
                        }
                        continue;
                    }
                }
            }
            if vk == VK_RETURN.0 as u32 {
                state.schedule(if focused == state.reset { RESET } else { SAVE });
                continue;
            }
        }
        unsafe {
            if !IsDialogMessageW(window, &message).as_bool() {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
    }
    Ok(())
}

impl Dialog<'_> {
    fn t<'a>(&self, en: &'a str, ru: &'a str) -> &'a str {
        text(self.russian, en, ru)
    }

    fn n(&self, value: f32) -> i32 {
        s(value, self.dpi) as i32
    }

    fn apply_caption(&self) {
        let caption = colorref(self.base).0;
        let foreground = colorref(self.foreground).0;
        for (attr, value) in [
            (DWMWA_CAPTION_COLOR, caption),
            (DWMWA_TEXT_COLOR, foreground),
            (DWMWA_USE_IMMERSIVE_DARK_MODE, u32::from(!self.theme.light)),
            (DWMWA_WINDOW_CORNER_PREFERENCE, 2),
        ] {
            let _ =
                unsafe { DwmSetWindowAttribute(self.window, attr, (&raw const value).cast(), 4) };
        }
    }

    fn child(
        &self,
        kind: PCWSTR,
        caption: &str,
        id: usize,
        style: WINDOW_STYLE,
        bounds: [f32; 4],
    ) -> Result<HWND> {
        let caption = HSTRING::from(caption);
        let [x, y, width, height] = bounds.map(|value| self.n(value));
        let child = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                kind,
                &caption,
                WS_CHILD | WS_VISIBLE | WS_TABSTOP | style,
                x,
                y,
                width,
                height,
                Some(self.window),
                Some(HMENU(id as _)),
                None,
                None,
            )?
        };
        unsafe { SetWindowSubclass(child, Some(child_proc), 1, 0).ok()? };
        if id != EDIT {
            let diameter = self.n(if id == FIRST { 7.0 } else { 8.0 }) * 2;
            unsafe {
                let region = CreateRoundRectRgn(0, 0, width + 1, height + 1, diameter, diameter);
                if !region.is_invalid() && SetWindowRgn(child, Some(region), false) == 0 {
                    let _ = DeleteObject(region.into());
                }
            }
        }
        Ok(child)
    }

    fn controls(&mut self) -> Result<()> {
        let name_dialog = matches!(self.model, Model::Names { .. });
        let borderless = WINDOW_STYLE(BS_OWNERDRAW as u32);
        let field_bounds = if name_dialog {
            [18.0, 35.0, 380.0, 32.0]
        } else {
            [18.0, 40.0, 360.0, 34.0]
        };
        self.first = self.child(w!("BUTTON"), "", FIRST, borderless, field_bounds)?;
        if name_dialog {
            self.edit = self.child(
                w!("EDIT"),
                "",
                EDIT,
                WINDOW_STYLE(ES_AUTOHSCROLL as u32),
                [28.0, 101.0, 360.0, 20.0],
            )?;
            self.edit_font = unsafe {
                let font_face = if self.has_inter() {
                    w!("Inter")
                } else {
                    w!("Segoe UI")
                };
                CreateFontW(
                    -self.n(14.0),
                    0,
                    0,
                    0,
                    FW_NORMAL.0 as i32,
                    0,
                    0,
                    0,
                    DEFAULT_CHARSET,
                    OUT_DEFAULT_PRECIS,
                    CLIP_DEFAULT_PRECIS,
                    CLEARTYPE_QUALITY,
                    0,
                    font_face,
                )
            };
            unsafe {
                SendMessageW(
                    self.edit,
                    WM_SETFONT,
                    Some(WPARAM(self.edit_font.0 as usize)),
                    None,
                );
                SendMessageW(self.edit, EM_SETLIMITTEXT, Some(WPARAM(120)), None);
            }
        }
        let (reset_text, reset_bounds, save_bounds) = if name_dialog {
            (
                self.t("Reset", "Сбросить"),
                [18.0, 143.0, 96.0, 32.0],
                [286.0, 143.0, 112.0, 32.0],
            )
        } else {
            (
                self.t("Disable", "Отключить"),
                [18.0, 124.0, 106.0, 32.0],
                [266.0, 124.0, 112.0, 32.0],
            )
        };
        self.reset = self.child(w!("BUTTON"), reset_text, RESET, borderless, reset_bounds)?;
        self.save = self.child(
            w!("BUTTON"),
            self.t("Save", "Сохранить"),
            SAVE,
            borderless,
            save_bounds,
        )?;
        if name_dialog {
            self.load_choice();
        } else {
            self.sync_shortcut();
        }
        Ok(())
    }

    fn has_inter(&self) -> bool {
        // The popup text uses Inter when available. Resolve the edit font the same way.
        extern "system" fn found(
            _: *const LOGFONTW,
            _: *const TEXTMETRICW,
            _: u32,
            state: LPARAM,
        ) -> i32 {
            unsafe { *(state.0 as *mut bool) = true };
            0
        }
        let dc = unsafe { GetDC(Some(self.window)) };
        if dc.is_invalid() {
            return false;
        }
        let mut face = LOGFONTW {
            lfCharSet: DEFAULT_CHARSET,
            ..Default::default()
        };
        face.lfFaceName[..5].copy_from_slice(&[73, 110, 116, 101, 114]);
        let mut found_face = false;
        unsafe {
            EnumFontFamiliesExW(
                dc,
                &face,
                Some(found),
                LPARAM((&raw mut found_face) as isize),
                0,
            );
            ReleaseDC(Some(self.window), dc);
        }
        found_face
    }

    fn schedule(&self, command: usize) {
        let _ = unsafe { PostMessageW(Some(self.window), RUN_COMMAND, WPARAM(command), LPARAM(0)) };
    }

    fn load_choice(&mut self) {
        let Model::Names {
            choices, selected, ..
        } = &self.model
        else {
            return;
        };
        let choice = &choices[*selected];
        set_text(self.first, &format!("{} · {}", choice.2, choice.1));
        set_text(self.edit, current_name(choice));
        self.sync_names();
        let _ = unsafe { InvalidateRect(Some(self.first), None, false) };
    }

    fn sync_names(&self) {
        let Model::Names {
            choices, selected, ..
        } = &self.model
        else {
            return;
        };
        let choice = &choices[*selected];
        let name = window_text(self.edit);
        let edited = name.trim();
        let _ = unsafe {
            EnableWindow(
                self.save,
                !edited.is_empty() && edited != current_name(choice),
            )
        };
        let _ = unsafe { EnableWindow(self.reset, !choice.3.is_empty()) };
    }

    fn sync_shortcut(&mut self) {
        let Model::Shortcut {
            original,
            pending,
            unavailable,
            ..
        } = self.model
        else {
            return;
        };
        set_text(self.first, &format_shortcut(pending, self.russian));
        let _ = unsafe { EnableWindow(self.save, pending != original || unavailable) };
        let _ = unsafe { EnableWindow(self.reset, original != 0) };
        self.status = if pending == original && unavailable {
            self.t(
                "This shortcut is unavailable. Choose another.",
                "Сочетание недоступно. Выберите другое.",
            )
            .into()
        } else {
            String::new()
        };
        unsafe {
            let _ = InvalidateRect(Some(self.window), None, false);
            let _ = InvalidateRect(Some(self.first), None, false);
        }
    }

    fn commit(&mut self, command: usize) {
        let control = if command == RESET {
            self.reset
        } else {
            self.save
        };
        if !matches!(command, RESET | SAVE) || !unsafe { IsWindowEnabled(control) }.as_bool() {
            return;
        }
        match &mut self.model {
            Model::Names {
                choices,
                selected,
                apply,
            } => {
                let choice = &mut choices[*selected];
                let edited = window_text(self.edit);
                let edited = edited.trim();
                let next = if command == RESET || edited == choice.1 {
                    None
                } else {
                    Some(edited)
                };
                if apply(&choice.0, next) {
                    choice.3 = next.unwrap_or_default().into();
                    self.load_choice();
                } else {
                    let caption = HSTRING::from(self.t("Slider names", "Названия ползунков"));
                    let message = HSTRING::from(
                        self.t("Could not save the name.", "Не удалось сохранить название."),
                    );
                    unsafe {
                        MessageBoxW(Some(self.window), &message, &caption, MB_OK | MB_ICONERROR)
                    };
                }
            }
            Model::Shortcut { pending, apply, .. } => {
                match apply(if command == RESET { 0 } else { *pending }) {
                    Ok(()) => {
                        let _ = unsafe { DestroyWindow(self.window) };
                    }
                    Err(error) => {
                        self.status = error;
                        let _ = unsafe { InvalidateRect(Some(self.window), None, false) };
                    }
                }
            }
        }
    }

    fn draw(&mut self, target: HDC) {
        let mut bounds = RECT::default();
        if unsafe { GetClientRect(self.window, &mut bounds) }.is_err()
            || bounds.right <= 0
            || bounds.bottom <= 0
        {
            return;
        }
        let Ok(surface) = Surface::new(bounds.right, bounds.bottom) else {
            return;
        };
        let canvas = surface.canvas(self.base);
        if let Some(wallpaper) = &self.wallpaper {
            let mut origin = POINT::default();
            if unsafe { ClientToScreen(self.window, &mut origin) }.as_bool() {
                let area = RECT {
                    left: origin.x,
                    top: origin.y,
                    right: origin.x + bounds.right,
                    bottom: origin.y + bounds.bottom,
                };
                if let Some(image) = wallpaper.prepare(area, self.dpi) {
                    let tint = if self.backdrop == FROSTED {
                        alpha(self.base, if self.theme.light { 200 } else { 104 })
                    } else {
                        frosted::surface_tint(self.base, self.backdrop)
                    };
                    canvas.wallpaper(
                        &image,
                        rect(0.0, 0.0, bounds.right as f32, bounds.bottom as f32),
                        tint,
                    );
                }
            }
        }
        let box_at = |values: [f32; 4]| {
            let [x, y, w, h] = values.map(|value| s(value, self.dpi));
            rect(x, y, w, h)
        };
        if matches!(self.model, Model::Names { .. }) {
            let slider = self.t("Slider", "Ползунок");
            let name = self.t("Name", "Название");
            self.painter.draw(
                &canvas,
                slider,
                Face::Text,
                self.muted,
                box_at([20.0, 13.0, 378.0, 19.0]),
                StringAlignmentNear,
                0,
            );
            self.painter.draw(
                &canvas,
                name,
                Face::Text,
                self.muted,
                box_at([20.0, 73.0, 378.0, 19.0]),
                StringAlignmentNear,
                0,
            );
            let mut field = box_at([18.0, 94.0, 380.0, 32.0]);
            field.X += 0.5;
            field.Y += 0.5;
            field.Width -= 1.0;
            field.Height -= 1.0;
            let r = s(7.0, self.dpi);
            canvas.round(field, r, self.field);
            let border = if unsafe { GetFocus() } == self.edit {
                self.theme.accent
            } else {
                self.border
            };
            canvas.outline(field, r, 1.0, border);
        } else {
            let prompt = self.t(
                "Press a combination with Ctrl or Alt",
                "Нажмите сочетание с Ctrl или Alt",
            );
            self.painter.draw(
                &canvas,
                prompt,
                Face::Text,
                self.muted,
                box_at([20.0, 17.0, 358.0, 19.0]),
                StringAlignmentNear,
                0,
            );
            self.painter.draw_wrapped(
                &canvas,
                &self.status,
                Face::Text,
                self.status_color,
                box_at([18.0, 83.0, 360.0, 36.0]),
            );
        }
        surface.blit(target);
    }

    fn draw_item(&mut self, item: &DRAWITEMSTRUCT) {
        let width = item.rcItem.right - item.rcItem.left;
        let height = item.rcItem.bottom - item.rcItem.top;
        if width <= 0 || height <= 0 {
            return;
        }
        let Ok(surface) = Surface::new(width, height) else {
            return;
        };
        let canvas = surface.canvas(self.base);
        let focused = item.itemState.0 & ODS_FOCUS.0 != 0;
        let disabled = item.itemState.0 & (ODS_DISABLED.0 | ODS_GRAYED.0) != 0;
        let pressed = item.itemState.0 & ODS_SELECTED.0 != 0;
        let round = |value| s(value, self.dpi);
        let w = width as f32;
        let h = height as f32;
        let field = item.CtlID as usize == FIRST;
        let primary = item.CtlID as usize == SAVE;
        let picker = field && matches!(self.model, Model::Names { .. });
        let fill = if primary && !disabled {
            self.theme.accent
        } else {
            self.field
        };
        let fg = if disabled {
            self.muted
        } else if primary {
            let [_, r, g, b] = fill.to_be_bytes();
            if u32::from(r) * 299 + u32::from(g) * 587 + u32::from(b) * 114 >= 145_000 {
                0xff16_1616
            } else {
                0xffff_ffff
            }
        } else {
            self.foreground
        };
        let r = round(if field { 7.0 } else { 8.0 });
        let frame = rect(0.5, 0.5, w - 1.0, h - 1.0);
        canvas.round(frame, r, fill);
        if !field && !disabled && cursor_in(item.hwndItem) {
            canvas.round(frame, r, alpha(fg, if pressed { 35 } else { 17 }));
        }
        if !primary || disabled || focused {
            let edge = if focused || (picker && self.expanded) {
                self.theme.accent
            } else {
                self.border
            };
            canvas.outline(frame, r, 1.0, edge);
        }
        if focused && primary && !disabled {
            let inset = round(2.0);
            canvas.outline(
                rect(
                    0.5 + inset,
                    0.5 + inset,
                    w - 1.0 - 2.0 * inset,
                    h - 1.0 - 2.0 * inset,
                ),
                round(4.0),
                1.0,
                fg,
            );
        }
        let text = window_text(item.hwndItem);
        let text_rect = if field {
            rect(
                round(10.0),
                0.0,
                w - round(if picker { 37.0 } else { 20.0 }),
                h,
            )
        } else {
            rect(0.0, 0.0, w, h)
        };
        self.painter.draw(
            &canvas,
            &text,
            Face::Text,
            fg,
            text_rect,
            if field {
                StringAlignmentNear
            } else {
                StringAlignmentCenter
            },
            0,
        );
        if picker {
            let x = w - round(16.0);
            let y = h / 2.0;
            let offset = round(2.5) * if self.expanded { -1.0 } else { 1.0 };
            line(
                &canvas,
                [x - round(4.0), y - offset / 2.0],
                [x, y + offset],
                fg,
            );
            line(
                &canvas,
                [x, y + offset],
                [x + round(4.0), y - offset / 2.0],
                fg,
            );
        }
        unsafe {
            let saved = SaveDC(item.hDC);
            let _ = SetViewportOrgEx(item.hDC, item.rcItem.left, item.rcItem.top, None);
            surface.blit(item.hDC);
            let _ = RestoreDC(item.hDC, saved);
        }
    }
}

fn pick_name(dialog: &RefCell<Dialog<'_>>) {
    let mut state = dialog.borrow_mut();
    let Model::Names {
        choices, selected, ..
    } = &state.model
    else {
        return;
    };
    let entries = choices
        .iter()
        .enumerate()
        .map(|(index, choice)| {
            MenuEntry::action(index as u32 + 1, format!("{} · {}", choice.2, choice.1))
                .with_check(index == *selected)
        })
        .collect();
    let mut bounds = RECT::default();
    if unsafe { GetWindowRect(state.first, &mut bounds) }.is_err() {
        return;
    }
    bounds.bottom += state.n(4.0);
    if flyout::show(
        state.window,
        Placement::Below(bounds),
        state.dpi,
        state.backdrop,
        entries,
    )
    .is_ok()
    {
        state.expanded = true;
        let _ = unsafe { InvalidateRect(Some(state.first), None, false) };
    }
}
unsafe extern "system" fn window_proc(window: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if msg == WM_NCCALCSIZE {
        return unsafe { fixed_client(window, w, l) };
    }
    if msg == WM_NCCREATE {
        let creation = unsafe { &*(l.0 as *const CREATESTRUCTW) };
        unsafe { SetWindowLongPtrW(window, GWLP_USERDATA, creation.lpCreateParams as isize) };
        return unsafe { DefWindowProcW(window, msg, w, l) };
    }
    let state = unsafe { GetWindowLongPtrW(window, GWLP_USERDATA) } as *const RefCell<Dialog<'_>>;
    if msg == WM_NCDESTROY {
        unsafe { SetWindowLongPtrW(window, GWLP_USERDATA, 0) };
    } else if !state.is_null() {
        let dialog = unsafe { &*state };
        if msg == WM_ERASEBKGND {
            return LRESULT(1);
        }
        if msg == WM_CLOSE {
            let _ = unsafe { DestroyWindow(window) };
            return LRESULT(0);
        }
        if let Ok(mut state) = dialog.try_borrow_mut() {
            match msg {
                WM_PAINT => {
                    let mut paint = PAINTSTRUCT::default();
                    let dc = unsafe { BeginPaint(window, &mut paint) };
                    state.draw(dc);
                    let _ = unsafe { EndPaint(window, &paint) };
                    return LRESULT(0);
                }
                WM_PRINTCLIENT => {
                    state.draw(HDC(w.0 as _));
                    return LRESULT(0);
                }
                WM_MOVE | WALLPAPER_READY => {
                    let _ = unsafe { InvalidateRect(Some(window), None, false) };
                }
                WM_CTLCOLOREDIT => {
                    let dc = HDC(w.0 as _);
                    unsafe {
                        SetBkColor(dc, colorref(state.field));
                        SetTextColor(dc, colorref(state.foreground));
                    }
                    return LRESULT(state.brush.0 as isize);
                }
                WM_DRAWITEM => {
                    state.draw_item(unsafe { &*(l.0 as *const DRAWITEMSTRUCT) });
                    return LRESULT(1);
                }
                WM_COMMAND => {
                    let id = w.0 & 0xffff;
                    let action = (w.0 >> 16) as u32;
                    if action == BN_CLICKED && matches!(id, FIRST | RESET | SAVE) {
                        if id != FIRST || matches!(state.model, Model::Names { .. }) {
                            state.schedule(id);
                        }
                    } else if id == EDIT && action == EN_CHANGE {
                        state.sync_names();
                    } else if id == EDIT && matches!(action, EN_SETFOCUS | EN_KILLFOCUS) {
                        let _ = unsafe { InvalidateRect(Some(window), None, false) };
                    }
                    return LRESULT(0);
                }
                WM_LBUTTONDOWN if !state.edit.0.is_null() => {
                    let x = l.0 as i16 as i32;
                    let y = (l.0 >> 16) as i16 as i32;
                    if (state.n(18.0)..state.n(398.0)).contains(&x)
                        && (state.n(94.0)..state.n(126.0)).contains(&y)
                    {
                        let _ = unsafe { SetFocus(Some(state.edit)) };
                    }
                }
                _ => {}
            }
        }
    }
    unsafe { DefWindowProcW(window, msg, w, l) }
}

unsafe extern "system" fn child_proc(
    window: HWND,
    msg: u32,
    w: WPARAM,
    l: LPARAM,
    id: usize,
    _: usize,
) -> LRESULT {
    if msg == WM_MOUSEMOVE {
        let mut tracking = TRACKMOUSEEVENT {
            cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
            dwFlags: TME_LEAVE,
            hwndTrack: window,
            dwHoverTime: 0,
        };
        let _ = unsafe { TrackMouseEvent(&mut tracking) };
    } else if msg == WM_NCDESTROY {
        let _ = unsafe { RemoveWindowSubclass(window, Some(child_proc), id) };
    }
    if matches!(
        msg,
        WM_MOUSEMOVE | WM_MOUSELEAVE | WM_SETFOCUS | WM_KILLFOCUS
    ) {
        let _ = unsafe { InvalidateRect(Some(window), None, false) };
    }
    unsafe { DefSubclassProc(window, msg, w, l) }
}

fn current_name(choice: &SliderChoice) -> &str {
    if choice.3.is_empty() {
        &choice.1
    } else {
        &choice.3
    }
}

fn keyboard_modifiers() -> u32 {
    let down = |key: VIRTUAL_KEY| unsafe { GetKeyState(i32::from(key.0)) } < 0;
    (u32::from(down(VK_SHIFT)) * KEY_SHIFT)
        | (u32::from(down(VK_CONTROL)) * KEY_CTRL)
        | (u32::from(down(VK_MENU)) * KEY_ALT)
}

fn format_shortcut(packed: u32, russian: bool) -> String {
    if packed == 0 {
        return text(russian, "Disabled", "Отключено").into();
    }
    let mut result = String::new();
    for (flag, label) in [
        (KEY_CTRL, "Ctrl+"),
        (KEY_ALT, "Alt+"),
        (KEY_SHIFT, "Shift+"),
    ] {
        if packed & flag != 0 {
            result.push_str(label);
        }
    }
    let key = packed & 0xffff;
    match key {
        0x30..=0x39 | 0x41..=0x5a => result.push(char::from(key as u8)),
        0x60..=0x69 => result.push_str(&format!("NumPad{}", key - 0x60)),
        0x70..=0x87 => result.push_str(&format!("F{}", key - 0x70 + 1)),
        0x20..=0x28 => result.push_str(
            [
                "Space", "PgUp", "PgDn", "End", "Home", "Left", "Up", "Right", "Down",
            ][(key - 0x20) as usize],
        ),
        0x6a..=0x6f => result.push_str(
            [
                "Multiply",
                "Add",
                "Separator",
                "Subtract",
                "Decimal",
                "Divide",
            ][(key - 0x6a) as usize],
        ),
        0x2d => result.push_str("Insert"),
        0x2e => result.push_str("Delete"),
        _ => result.push_str(&key.to_string()),
    }
    result
}

fn cursor_in(window: HWND) -> bool {
    let mut position = POINT::default();
    let mut bounds = RECT::default();
    unsafe {
        GetCursorPos(&mut position).is_ok()
            && GetWindowRect(window, &mut bounds).is_ok()
            && position.x >= bounds.left
            && position.x < bounds.right
            && position.y >= bounds.top
            && position.y < bounds.bottom
    }
}

fn line(canvas: &Canvas, from: [f32; 2], to: [f32; 2], color: u32) {
    let steps = ((to[0] - from[0]).abs().max((to[1] - from[1]).abs()))
        .ceil()
        .max(1.0) as i32;
    for index in 0..=steps {
        let fraction = index as f32 / steps as f32;
        let [x, y] = [
            from[0] + (to[0] - from[0]) * fraction,
            from[1] + (to[1] - from[1]) * fraction,
        ];
        canvas.ellipse(rect(x - 0.65, y - 0.65, 1.3, 1.3), color);
    }
}

fn window_text(window: HWND) -> String {
    let length = unsafe { GetWindowTextLengthW(window) }.max(0);
    let mut value = vec![0_u16; length as usize + 1];
    let copied = unsafe { GetWindowTextW(window, &mut value) }.max(0);
    String::from_utf16_lossy(&value[..copied as usize])
}

fn set_text(window: HWND, text: &str) {
    let _ = unsafe { SetWindowTextW(window, &HSTRING::from(text)) };
}

fn text<'a>(russian: bool, en: &'a str, ru: &'a str) -> &'a str {
    if russian { ru } else { en }
}

fn colorref(rgb: u32) -> COLORREF {
    COLORREF((rgb >> 16 & 255) | (rgb & 0xff00) | ((rgb & 255) << 16))
}
