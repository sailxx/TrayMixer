use std::result::Result::Ok;
use std::{cell::RefCell, ptr::null_mut, sync::Arc, time::Instant};

use windows::{
    Win32::{
        Foundation::*,
        Graphics::{Dwm::*, Gdi::*, GdiPlus::*},
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            Input::KeyboardAndMouse::*,
            Shell::{DefSubclassProc, SetWindowSubclass},
            WindowsAndMessaging::*,
        },
    },
    core::{Error, HSTRING, PCWSTR, Result, w},
};

use crate::{
    frosted::{FrostedImage, FrostedWallpaper},
    motion::WINDOW_MOTION_TIMER,
    paint::{self, FROSTED, Face, GdiPlus, Surface, Text, Theme, opacity, rect},
};

pub const FLYOUT_CLOSED: u32 = WM_APP + 22;
const CLASS: PCWSTR = w!("TrayMixer.Rust.Flyout");
const HOVER_TIMER: usize = 1;

fn fade_progress(start: Instant, now: Instant) -> f32 {
    let elapsed = now.duration_since(start).as_secs_f32();
    let remaining = 1.0 - (elapsed / 0.150).min(1.0);
    1.0 - remaining * remaining
}

thread_local! {
    static MENU: RefCell<Option<Session>> = const { RefCell::new(None) };
}

#[derive(Clone)]
pub enum Entry {
    Action {
        id: u32,
        label: String,
        enabled: bool,
        checked: bool,
    },
    Submenu {
        label: String,
        enabled: bool,
        children: Vec<Entry>,
    },
    Separator,
}

impl Entry {
    pub fn action(id: u32, label: impl Into<String>) -> Self {
        Self::Action {
            id,
            label: label.into(),
            enabled: true,
            checked: false,
        }
    }

    pub fn submenu(label: impl Into<String>, children: Vec<Entry>) -> Self {
        Self::Submenu {
            label: label.into(),
            enabled: true,
            children,
        }
    }

    pub fn with_check(mut self, checked: bool) -> Self {
        if let Self::Action { checked: state, .. } = &mut self {
            *state = checked;
        }
        self
    }

    pub fn with_enabled(mut self, enabled: bool) -> Self {
        match &mut self {
            Self::Action { enabled: state, .. } | Self::Submenu { enabled: state, .. } => {
                *state = enabled
            }
            Self::Separator => {}
        }
        self
    }

    fn label(&self) -> &str {
        match self {
            Self::Action { label, .. } | Self::Submenu { label, .. } => label,
            Self::Separator => "",
        }
    }

    fn enabled(&self) -> bool {
        match self {
            Self::Action { enabled, .. } | Self::Submenu { enabled, .. } => *enabled,
            Self::Separator => false,
        }
    }
}

pub enum Placement {
    Tray(RECT),
    At(POINT),
    Below(RECT),
}

pub fn show(
    owner: HWND,
    placement: Placement,
    dpi: u32,
    backdrop: u32,
    animate: bool,
    entries: Vec<Entry>,
    wallpaper: Option<&FrostedWallpaper>,
) -> Result<()> {
    if entries.is_empty() {
        return Ok(());
    }
    if let Some(previous_owner) =
        MENU.with_borrow(|session| session.as_ref().map(|session| session.owner))
    {
        close(previous_owner);
    }
    let graphics = GdiPlus::start()?;
    let instance = register()?;
    let point = match placement {
        Placement::Tray(icon) => POINT {
            x: icon.left + (icon.right - icon.left) / 2,
            y: icon.top + (icon.bottom - icon.top) / 2,
        },
        Placement::At(point) => point,
        Placement::Below(anchor) => POINT {
            x: anchor.left,
            y: anchor.bottom,
        },
    };
    let monitor = monitor_at(point)?;
    // Keep the same wallpaper snapshot for the root and every submenu.
    let wallpaper = wallpaper.and_then(|wallpaper| wallpaper.prepare(monitor.rcMonitor, dpi));
    let theme = Theme::load(backdrop == FROSTED);
    let mut layout = Layout::measure(
        &entries,
        dpi,
        monitor.rcWork,
        matches!(placement, Placement::Tray(_)).then_some(0),
    );
    let work = monitor.rcWork;
    let bounds = match placement {
        Placement::Tray(icon) => {
            tray_bounds(work, icon, layout.width, layout.height, dip(6.0, dpi))
        }
        Placement::At(point) => point_bounds(work, point, layout.width, layout.height),
        Placement::Below(anchor) => {
            layout.width = (anchor.right - anchor.left).min(work.right - work.left);
            layout.item_width = layout.width - dip(5.0, dpi) * 2 - dip(2.0, dpi);
            let x = anchor.left.min(work.right - layout.width).max(work.left);
            let y = if anchor.bottom + layout.height <= work.bottom {
                anchor.bottom
            } else {
                (anchor.top - layout.height).max(work.top)
            };
            screen_rect(x, y, layout.width, layout.height)
        }
    };
    let mut root = Panel::create(
        instance, owner, entries, layout, bounds, &theme, backdrop, None,
    )?;
    if matches!(placement, Placement::Below(_))
        && let Some(index) = root
            .entries
            .iter()
            .position(|entry| matches!(entry, Entry::Action { checked: true, .. }))
    {
        root.reveal(index);
        root.select(Some(index), false);
    }
    let window = root.window.0;
    let mut hover_delay = 400u32;
    let _ = unsafe {
        SystemParametersInfoW(
            SPI_GETMENUSHOWDELAY,
            0,
            Some((&mut hover_delay as *mut u32).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    MENU.with_borrow_mut(|state| {
        *state = Some(Session {
            owner,
            instance,
            theme,
            backdrop,
            monitor: monitor.rcWork,
            wallpaper,
            text: Text::new(dpi)?,
            panels: vec![root],
            hover: None,
            hover_delay: hover_delay.min(180),
            animate,
            _graphics: graphics,
        });
        Ok::<(), Error>(())
    })?;
    MENU.with_borrow_mut(|state| {
        if let Some(session) = state {
            session.panels[0].fade_pending = animate;
        }
    });
    unsafe {
        let _ = ShowWindow(window, SW_SHOWNORMAL);
        let _ = UpdateWindow(window);
        let _ = SetForegroundWindow(window);
        let _ = SetFocus(Some(window));
        SetCapture(window);
    }
    Ok(())
}

pub fn is_open(owner: HWND) -> bool {
    MENU.with(|state| {
        state.try_borrow().is_ok_and(|session| {
            session
                .as_ref()
                .is_some_and(|session| session.owner == owner)
        })
    })
}

pub fn close(owner: HWND) {
    if is_open(owner) {
        finish(None, false);
    }
}

fn finish(action: Option<u32>, lost_focus: bool) {
    let Some(session) = MENU.with_borrow_mut(Option::take) else {
        return;
    };
    let owner = session.owner;
    let root = session.panels[0].window.0;
    unsafe {
        let _ = KillTimer(Some(root), HOVER_TIMER);
        if GetCapture() == root {
            let _ = ReleaseCapture();
        }
        if !lost_focus && IsWindowVisible(owner).as_bool() {
            let _ = SetForegroundWindow(owner);
        }
    }
    drop(session);
    if let Some(action) = action {
        let _ = unsafe {
            PostMessageW(
                Some(owner),
                FLYOUT_CLOSED,
                WPARAM(action as usize),
                LPARAM(lost_focus as isize),
            )
        };
    }
}

fn register() -> Result<HINSTANCE> {
    let instance = HINSTANCE(unsafe { GetModuleHandleW(None)? }.0);
    unsafe {
        let class = WNDCLASSW {
            style: CS_DROPSHADOW,
            lpfnWndProc: Some(window_proc),
            hInstance: instance,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            lpszClassName: CLASS,
            ..Default::default()
        };
        if RegisterClassW(&class) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
            return Err(Error::from_thread());
        }
    }
    Ok(instance)
}

fn monitor_at(point: POINT) -> Result<MONITORINFO> {
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    unsafe { GetMonitorInfoW(MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST), &mut info).ok()? };
    Ok(info)
}

fn tray_bounds(work: RECT, icon: RECT, width: i32, height: i32, gap: i32) -> RECT {
    let centered_x = icon.left + (icon.right - icon.left - width) / 2;
    let centered_y = icon.top + (icon.bottom - icon.top - height) / 2;
    let (x, y) = if icon.right <= work.left {
        (work.left + gap, centered_y)
    } else if icon.left >= work.right {
        (work.right - width - gap, centered_y)
    } else if icon.bottom <= work.top {
        (centered_x, work.top + gap)
    } else {
        (centered_x, icon.top.min(work.bottom) - height - gap)
    };
    screen_rect(
        x.clamp(work.left, (work.right - width).max(work.left)),
        y.clamp(work.top, (work.bottom - height).max(work.top)),
        width,
        height,
    )
}

fn point_bounds(work: RECT, point: POINT, width: i32, height: i32) -> RECT {
    let left = point.x.min(work.right - width);
    let top = if point.y + height <= work.bottom {
        point.y
    } else {
        point.y - height
    };
    screen_rect(left.max(work.left), top.max(work.top), width, height)
}

fn screen_rect(x: i32, y: i32, width: i32, height: i32) -> RECT {
    RECT {
        left: x,
        top: y,
        right: x + width,
        bottom: y + height,
    }
}

fn dip(value: f32, dpi: u32) -> i32 {
    paint::s(value, dpi) as i32
}

#[derive(Clone)]
struct Layout {
    dpi: u32,
    width: i32,
    height: i32,
    item_width: i32,
    row_heights: Vec<i32>,
    submenus: Vec<Option<Layout>>,
    label_widths: Vec<i32>,
    tray_root: bool,
    scroll_area: i32,
}

impl Layout {
    fn measure(entries: &[Entry], dpi: u32, work: RECT, tray_depth: Option<usize>) -> Self {
        let minimum = dip(
            match tray_depth {
                Some(0) => 128.0,
                Some(1) => 166.0,
                _ => 244.0,
            },
            dpi,
        );
        let tray_root = tray_depth == Some(0);
        let label_widths = measure_labels(entries, dpi);
        let measured = label_widths.iter().copied().max().unwrap_or(0)
            + dip(if tray_root { 42.0 } else { 60.0 }, dpi);
        let padding = dip(12.0, dpi).min((work.right - work.left - 1).max(0));
        let item_width = measured
            .clamp(minimum, dip(420.0, dpi))
            .min((work.right - work.left - padding).max(1));
        let row_heights: Vec<_> = entries
            .iter()
            .map(|entry| {
                dip(
                    if matches!(entry, Entry::Separator) {
                        9.0
                    } else {
                        30.0
                    },
                    dpi,
                )
            })
            .collect();
        let content_height = row_heights.iter().sum::<i32>() + 4;
        let height = content_height.min((work.bottom - work.top - dip(24.0, dpi)).max(1));
        let scroll_area = if height < content_height {
            dip(16.0, dpi)
        } else {
            0
        };
        Self {
            dpi,
            width: item_width + padding,
            height,
            item_width,
            row_heights,
            submenus: entries
                .iter()
                .map(|entry| match entry {
                    Entry::Submenu { children, .. } if !children.is_empty() => Some(Self::measure(
                        children,
                        dpi,
                        work,
                        tray_depth.map(|depth| depth + 1),
                    )),
                    _ => None,
                })
                .collect(),
            label_widths,
            tray_root,
            scroll_area,
        }
    }

    fn first_y(&self) -> i32 {
        2 + self.scroll_area
    }

    fn last_y(&self) -> i32 {
        self.height - 2 - self.scroll_area
    }

    fn rows(&self, offset: usize) -> impl Iterator<Item = (usize, i32, i32)> + '_ {
        let last_y = self.last_y();
        self.row_heights
            .iter()
            .copied()
            .enumerate()
            .skip(offset)
            .scan(self.first_y(), move |y, (index, height)| {
                let top = *y;
                *y += height;
                (*y <= last_y).then_some((index, top, height))
            })
    }

    fn last_offset(&self) -> usize {
        let mut height = 0;
        let space = self.last_y() - self.first_y();
        for (index, row_height) in self.row_heights.iter().copied().enumerate().rev() {
            height += row_height;
            if height > space {
                return (index + 1).min(self.row_heights.len() - 1);
            }
        }
        0
    }
}

fn measure_labels(entries: &[Entry], dpi: u32) -> Vec<i32> {
    unsafe {
        let mut family = null_mut();
        let name = if GdipCreateFontFamilyFromName(w!("Inter"), null_mut(), &mut family)
            == windows::Win32::Graphics::GdiPlus::Ok
        {
            GdipDeleteFontFamily(family);
            w!("Inter")
        } else {
            w!("Segoe UI")
        };
        let dc = GetDC(None);
        let height = dip(14.0, dpi);
        let font = CreateFontW(
            -height,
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
            DEFAULT_QUALITY,
            0,
            name,
        );
        let previous = SelectObject(dc, font.into());
        let mut metrics = TEXTMETRICW::default();
        let _ = GetTextMetricsW(dc, &mut metrics);
        let overhang = metrics.tmHeight as f32 / 6.0;
        let margin = overhang.ceil() as i32 + (overhang * 1.5).ceil() as i32;
        let widths = entries
            .iter()
            .map(|entry| {
                if matches!(entry, Entry::Separator) {
                    return 0;
                }
                let label = HSTRING::from(entry.label());
                let mut size = SIZE::default();
                if GetTextExtentPoint32W(dc, &label, &mut size).as_bool() {
                    size.cx + margin
                } else {
                    0
                }
            })
            .collect();
        SelectObject(dc, previous);
        let _ = DeleteObject(font.into());
        let _ = ReleaseDC(None, dc);
        widths
    }
}

struct Window(HWND);

impl Drop for Window {
    fn drop(&mut self) {
        let _ = unsafe { DestroyWindow(self.0) };
    }
}

struct Panel {
    window: Window,
    layout: Layout,
    bounds: RECT,
    entries: Vec<Entry>,
    surface: Surface,
    controls: Vec<HWND>,
    offset: usize,
    selected: Option<usize>,
    parent_row: Option<usize>,
    background: u32,
    frosted_outline: bool,
    fade_pending: bool,
    fade: Option<Instant>,
}

fn submenu_position(
    layout: &Layout,
    parent: RECT,
    row_top: i32,
    work: RECT,
    ancestors: &[Panel],
) -> (RECT, (f32, f32)) {
    let y = (row_top - 2).clamp(work.top, (work.bottom - layout.height).max(work.top));
    let left = parent.left - layout.width;
    let aligned_x = parent
        .left
        .clamp(work.left, (work.right - layout.width).max(work.left));
    [
        (left, y, (-1.0, 0.0)),
        (parent.right, y, (1.0, 0.0)),
        (aligned_x, parent.top - layout.height, (0.0, -1.0)),
        (aligned_x, parent.bottom, (0.0, 1.0)),
    ]
    .into_iter()
    .map(|(x, y, direction)| (screen_rect(x, y, layout.width, layout.height), direction))
    .find(|(candidate, _)| {
        candidate.left >= work.left
            && candidate.right <= work.right
            && candidate.top >= work.top
            && candidate.bottom <= work.bottom
            && ancestors.iter().all(|ancestor| {
                let bounds = ancestor.bounds;
                candidate.right <= bounds.left
                    || candidate.left >= bounds.right
                    || candidate.bottom <= bounds.top
                    || candidate.top >= bounds.bottom
            })
    })
    .unwrap_or_else(|| {
        (
            screen_rect(left.max(work.left), y, layout.width, layout.height),
            (-1.0, 0.0),
        )
    })
}

impl Panel {
    #[allow(clippy::too_many_arguments)]
    fn create(
        instance: HINSTANCE,
        owner: HWND,
        entries: Vec<Entry>,
        layout: Layout,
        bounds: RECT,
        theme: &Theme,
        backdrop: u32,
        parent_row: Option<usize>,
    ) -> Result<Self> {
        let window = Window(unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
                CLASS,
                w!("TrayMixer"),
                WS_POPUP,
                bounds.left,
                bounds.top,
                layout.width,
                layout.height,
                Some(owner),
                None,
                Some(instance),
                None,
            )?
        });
        let surface = Surface::new(layout.width, layout.height)?;
        let frosted_outline = backdrop == FROSTED;
        let background = theme.base(backdrop);
        unsafe {
            // Keep the same rounded frame during the fade and after it settles.
            let diameter = dip(20.0, layout.dpi);
            let region = CreateRoundRectRgn(
                0,
                0,
                layout.width + 1,
                layout.height + 1,
                diameter,
                diameter,
            );
            if !region.is_invalid() && SetWindowRgn(window.0, Some(region), false) == 0 {
                let _ = DeleteObject(region.into());
            }
            let dark = u32::from(!theme.light);
            let border = if frosted_outline {
                0xffff_fffeu32
            } else {
                0xffff_ffffu32
            };
            let round = 2u32;
            for (attribute, value) in [
                (DWMWA_USE_IMMERSIVE_DARK_MODE, dark),
                (DWMWA_WINDOW_CORNER_PREFERENCE, round),
                (DWMWA_BORDER_COLOR, border),
            ] {
                let _ =
                    DwmSetWindowAttribute(window.0, attribute, (&value as *const u32).cast(), 4);
            }
        }
        let controls = entries
            .iter()
            .enumerate()
            .map(|(index, entry)| {
                if matches!(entry, Entry::Separator) {
                    return HWND::default();
                }
                let name = HSTRING::from(entry.label().replace('&', "&&"));
                let style = WS_CHILD | WS_TABSTOP | WINDOW_STYLE(BS_OWNERDRAW as u32);
                let style = if entry.enabled() {
                    style
                } else {
                    style | WS_DISABLED
                };
                let created = unsafe {
                    CreateWindowExW(
                        WS_EX_TRANSPARENT,
                        w!("BUTTON"),
                        &name,
                        style,
                        0,
                        0,
                        0,
                        0,
                        Some(window.0),
                        Some(HMENU((index + 1) as _)),
                        Some(instance),
                        None,
                    )
                };
                let Ok(control) = created else {
                    return HWND::default();
                };
                let checked = matches!(entry, Entry::Action { checked: true, .. });
                let _ = unsafe {
                    SetWindowSubclass(control, Some(accessible_row), 1, usize::from(checked))
                };
                control
            })
            .collect();
        let mut panel = Self {
            window,
            layout,
            bounds,
            entries,
            surface,
            controls,
            offset: 0,
            selected: None,
            parent_row,
            background,
            frosted_outline,
            fade_pending: false,
            fade: None,
        };
        panel.arrange_controls();
        Ok(panel)
    }

    fn start_after_paint(&mut self) {
        if std::mem::take(&mut self.fade_pending) {
            if unsafe { SetTimer(Some(self.window.0), WINDOW_MOTION_TIMER, 15, None) } != 0 {
                self.fade = Some(Instant::now());
            } else {
                self.redraw();
            }
        }
    }

    fn animate(&mut self) {
        if self
            .fade
            .is_some_and(|start| fade_progress(start, Instant::now()) >= 1.0)
        {
            self.fade = None;
            let _ = unsafe { KillTimer(Some(self.window.0), WINDOW_MOTION_TIMER) };
        }
        self.redraw();
    }

    fn paint(
        &mut self,
        hdc: HDC,
        theme: &Theme,
        text: &mut Text,
        work: RECT,
        ancestors: &[Panel],
        wallpaper: Option<&FrostedImage>,
    ) {
        let canvas = self.surface.canvas(self.background);
        let width = self.layout.width as f32;
        let height = self.layout.height as f32;
        if let Some(image) = wallpaper {
            canvas.wallpaper_at(
                image,
                rect(0.0, 0.0, width, height),
                POINT {
                    x: self.bounds.left,
                    y: self.bounds.top,
                },
            );
        }
        // Only fade the content, keeping the wallpaper and highlights at their final colors.
        let progress = self.fade.map_or(f32::from(!self.fade_pending), |start| {
            fade_progress(start, Instant::now())
        });
        let ink = |color| opacity(color, 0.65 + 0.35 * progress);
        let s = |value| dip(value, self.layout.dpi) as f32;
        let item_width = self.layout.item_width as f32;
        let left = 0.0;
        let pt = |x, y| PointF { X: x, Y: y };
        for (index, top, row_height) in self.layout.rows(self.offset) {
            let row = &self.entries[index];
            let y = top as f32;
            let center = (top + row_height / 2) as f32;
            if matches!(row, Entry::Separator) {
                canvas.lines(
                    &[
                        pt(left + s(8.0), center),
                        pt(left + item_width - s(8.0), center),
                    ],
                    1.0,
                    theme.sep,
                );
                continue;
            }
            let row_height = row_height as f32;
            if row.enabled() && self.selected == Some(index) {
                canvas.round(
                    rect(left + s(2.0), y + 1.0, width - s(4.0), row_height - 2.0),
                    s(4.0),
                    theme.hover,
                );
            }
            if matches!(row, Entry::Action { checked: true, .. }) {
                canvas.lines(
                    &[
                        pt(left + s(9.0), center),
                        pt(left + s(12.0), center + s(3.0)),
                        pt(left + s(18.0), center - s(4.0)),
                    ],
                    s(1.5).max(1.0),
                    ink(theme.accent),
                );
            }
            if !self.layout.tray_root
                && let Some(layout) = &self.layout.submenus[index]
            {
                let (_, (dx, dy)) =
                    submenu_position(layout, self.bounds, self.bounds.top + top, work, ancestors);
                let edge = left
                    + (s(34.0) + self.layout.label_widths[index] as f32).min(item_width - s(12.0));
                let arrow = [(-1.0, -3.0), (2.0, 0.0), (-1.0, 3.0)].map(|(along, across)| {
                    pt(
                        edge + s(dx * along - dy * across),
                        center + s(dy * along + dx * across),
                    )
                });
                canvas.polygon(&arrow, theme.sub);
            }
            let color = if row.enabled() { theme.fg } else { theme.sub };
            text.draw(
                &canvas,
                row.label(),
                Face::Text,
                ink(color),
                rect(
                    left + s(28.0),
                    y,
                    item_width - s(if self.layout.tray_root { 38.0 } else { 52.0 }),
                    row_height,
                ),
                StringAlignmentNear,
                0,
            );
        }
        if self.layout.scroll_area > 0 {
            let center = width / 2.0;
            let step = s(4.0);
            let top = self.layout.first_y() as f32 - s(8.0);
            let bottom = self.layout.last_y() as f32 + s(8.0);
            canvas.polygon(
                &[
                    pt(center - step, top + step),
                    pt(center, top),
                    pt(center + step, top + step),
                ],
                ink(theme.sub),
            );
            canvas.polygon(
                &[
                    pt(center - step, bottom - step),
                    pt(center, bottom),
                    pt(center + step, bottom - step),
                ],
                ink(theme.sub),
            );
        }
        if self.frosted_outline {
            canvas.frosted_outline(
                rect(0.5, 0.5, width - 1.0, height - 1.0),
                s(10.0),
                self.layout.dpi as f32 / 96.0,
            );
        } else {
            canvas.box_outline(rect(0.0, 0.0, width - 1.0, height - 1.0), 1.0, theme.sep);
        }
        self.surface.blit(hdc);
    }

    fn arrange_controls(&mut self) {
        for &control in self.controls.iter().filter(|control| !control.0.is_null()) {
            let _ = unsafe { ShowWindow(control, SW_HIDE) };
        }
        for (index, y, height) in self.layout.rows(self.offset) {
            let control = self.controls[index];
            if !control.0.is_null() {
                let _ = unsafe {
                    SetWindowPos(
                        control,
                        None,
                        0,
                        y,
                        self.layout.width,
                        height,
                        SWP_NOZORDER | SWP_NOACTIVATE | SWP_SHOWWINDOW,
                    )
                };
            }
        }
    }

    fn redraw(&self) {
        let _ = unsafe { InvalidateRect(Some(self.window.0), None, false) };
    }

    fn select(&mut self, selected: Option<usize>, focus: bool) {
        if self.selected != selected {
            self.selected = selected;
            self.redraw();
        }
        if focus
            && let Some(control) = selected.and_then(|index| self.controls.get(index))
            && !control.0.is_null()
        {
            let _ = unsafe { SetFocus(Some(*control)) };
        }
    }

    fn scroll(&mut self, delta: i32) {
        let offset = self
            .offset
            .saturating_add_signed(delta as isize)
            .min(self.layout.last_offset());
        self.scroll_to(offset);
    }

    fn scroll_to(&mut self, offset: usize) {
        if offset != self.offset {
            self.offset = offset;
            self.arrange_controls();
            self.redraw();
        }
    }

    fn reveal(&mut self, index: usize) {
        if index < self.offset {
            self.scroll_to(index);
        } else {
            let mut offset = self.offset;
            while offset < self.layout.last_offset()
                && !self.layout.rows(offset).any(|(row, _, _)| row == index)
            {
                offset += 1;
            }
            self.scroll_to(offset);
        }
    }
}

unsafe extern "system" fn accessible_row(
    control: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _: usize,
    checked: usize,
) -> LRESULT {
    match message {
        WM_ERASEBKGND | WM_NCPAINT => LRESULT(1),
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        BM_GETCHECK => LRESULT(checked as isize),
        WM_CHAR | WM_KEYDOWN | WM_SYSKEYDOWN => {
            if let std::result::Result::Ok(parent) = unsafe { GetParent(control) } {
                let _ = unsafe { PostMessageW(Some(parent), message, wparam, lparam) };
            }
            LRESULT(0)
        }
        _ => unsafe { DefSubclassProc(control, message, wparam, lparam) },
    }
}

struct Session {
    owner: HWND,
    instance: HINSTANCE,
    theme: Theme,
    backdrop: u32,
    monitor: RECT,
    wallpaper: Option<Arc<FrostedImage>>,
    text: Text,
    panels: Vec<Panel>,
    hover: Option<(usize, usize)>,
    hover_delay: u32,
    animate: bool,
    _graphics: GdiPlus,
}

#[derive(Clone, Copy)]
enum Hit {
    Row(usize, usize),
    Scroll(usize, i32),
    Margin,
    Outside,
}

impl Session {
    fn hit(&self, point: POINT) -> Hit {
        for (index, panel) in self.panels.iter().enumerate().rev() {
            let area = panel.bounds;
            if !(area.left..area.right).contains(&point.x)
                || !(area.top..area.bottom).contains(&point.y)
            {
                continue;
            }
            let mut y = point.y - area.top;
            if panel.layout.scroll_area == 0 {
                y = y.clamp(panel.layout.first_y(), panel.layout.last_y() - 1);
            } else {
                if y < panel.layout.first_y() {
                    return Hit::Scroll(index, -1);
                }
                if y >= panel.layout.last_y() {
                    return Hit::Scroll(index, 1);
                }
            }
            if let Some((row, _, _)) = panel
                .layout
                .rows(panel.offset)
                .find(|(_, top, height)| (*top..*top + height).contains(&y))
            {
                return Hit::Row(index, row);
            }
            return Hit::Margin;
        }
        Hit::Outside
    }

    fn hover(&mut self, point: POINT) {
        let Hit::Row(panel, row) = self.hit(point) else {
            self.hover = None;
            return;
        };
        if self.hover == Some((panel, row)) {
            return;
        }
        let child = self.panels.get(panel + 1);
        let opens_submenu = matches!(
            self.panels[panel].entries[row],
            Entry::Submenu { enabled: true, .. }
        );
        let needs_update = match child {
            Some(child) => child.parent_row != Some(row),
            None => opens_submenu,
        };
        let selected = self.panels[panel].entries[row].enabled().then_some(row);
        self.panels[panel].select(selected, false);
        self.hover = needs_update.then_some((panel, row));
        if needs_update {
            let _ = unsafe {
                SetTimer(
                    Some(self.panels[0].window.0),
                    HOVER_TIMER,
                    self.hover_delay,
                    None,
                )
            };
        }
    }

    fn hover_elapsed(&mut self) {
        let _ = unsafe { KillTimer(Some(self.panels[0].window.0), HOVER_TIMER) };
        if let Some((panel, row)) = self.hover.take()
            && matches!(self.hit(cursor()), Hit::Row(current_panel, current_row) if current_panel == panel && current_row == row)
        {
            let _ = self.open_submenu(panel, row, false);
        }
    }

    fn activate(&mut self, panel: usize, row: usize, focus: bool) -> Option<u32> {
        match self.panels[panel].entries[row] {
            Entry::Action {
                id, enabled: true, ..
            } => Some(id),
            Entry::Submenu { enabled: true, .. } => {
                let _ = self.open_submenu(panel, row, focus);
                None
            }
            _ => None,
        }
    }

    fn open_submenu(&mut self, index: usize, row: usize, focus: bool) -> Result<()> {
        if self
            .panels
            .get(index + 1)
            .is_some_and(|child| child.parent_row == Some(row))
        {
            if focus {
                self.select_first(index + 1);
            }
            return Ok(());
        }
        self.panels.truncate(index + 1);
        let root = self.panels[0].window.0;
        let panel = &self.panels[index];
        let Entry::Submenu {
            enabled: true,
            children,
            ..
        } = &panel.entries[row]
        else {
            return Ok(());
        };
        if children.is_empty() {
            return Ok(());
        }
        let Some((_, top, _)) = panel
            .layout
            .rows(panel.offset)
            .find(|(candidate, _, _)| *candidate == row)
        else {
            return Ok(());
        };
        let Some(layout) = &panel.layout.submenus[row] else {
            return Ok(());
        };
        let row_top = panel.bounds.top + top;
        let (bounds, _) = submenu_position(
            layout,
            panel.bounds,
            row_top,
            self.monitor,
            &self.panels[..index],
        );
        let mut child = Panel::create(
            self.instance,
            root,
            children.clone(),
            layout.clone(),
            bounds,
            &self.theme,
            self.backdrop,
            Some(row),
        )?;
        let window = child.window.0;
        child.fade_pending = self.animate;
        self.panels.push(child);
        let _ = unsafe { ShowWindow(window, SW_SHOWNOACTIVATE) };
        let _ = unsafe { InvalidateRect(Some(window), None, false) };
        if focus {
            self.select_first(index + 1);
        }
        Ok(())
    }

    fn select_first(&mut self, panel: usize) {
        let first = self.panels[panel].entries.iter().position(Entry::enabled);
        self.panels[panel].select(first, true);
    }

    fn close_submenu(&mut self) {
        let Some(child) = self.panels.pop() else {
            return;
        };
        let parent = self.panels.last_mut().unwrap();
        if let Some(row) = child.parent_row {
            parent.select(Some(row), true);
        }
    }

    fn key(&mut self, key: u16) -> Option<u32> {
        let panel = self.panels.len() - 1;
        match VIRTUAL_KEY(key) {
            VK_ESCAPE if panel > 0 => self.close_submenu(),
            VK_ESCAPE => return Some(0),
            VK_LEFT if panel > 0 => self.close_submenu(),
            VK_RIGHT | VK_RETURN | VK_SPACE => {
                if let Some(row) = self.panels[panel].selected {
                    if key == VK_RIGHT.0 {
                        let _ = self.open_submenu(panel, row, true);
                    } else {
                        return self.activate(panel, row, true);
                    }
                }
            }
            VK_UP | VK_DOWN | VK_HOME | VK_END | VK_TAB => {
                let panel = &mut self.panels[panel];
                let up = key == VK_UP.0
                    || key == VK_END.0
                    || (key == VK_TAB.0 && unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0);
                let length = panel.entries.len();
                let edge = if up { 0 } else { length - 1 };
                let selected = if matches!(VIRTUAL_KEY(key), VK_HOME | VK_END) {
                    edge
                } else {
                    panel.selected.unwrap_or(edge)
                };
                let selection = (1..=length)
                    .map(|distance| {
                        if up {
                            (selected + length - distance) % length
                        } else {
                            (selected + distance) % length
                        }
                    })
                    .find(|&index| panel.entries[index].enabled());
                if let Some(selection) = selection {
                    panel.reveal(selection);
                    panel.select(Some(selection), true);
                }
            }
            _ => {}
        }
        None
    }

    fn character(&mut self, value: char) -> Option<u32> {
        if value.is_control() || value.is_whitespace() {
            return None;
        }
        let index = self.panels.len() - 1;
        let panel = &mut self.panels[index];
        let length = panel.entries.len();
        let start = panel.selected.unwrap_or(length - 1);
        let value: String = value.to_lowercase().collect();
        let mut matching = (1..=length)
            .map(|step| (start + step) % length)
            .filter(|&row| {
                let entry = &panel.entries[row];
                entry.enabled() && entry.label().to_lowercase().starts_with(&value)
            });
        let row = matching.next()?;
        let single = matching.next().is_none();
        panel.reveal(row);
        panel.select(Some(row), true);
        if single {
            self.activate(index, row, true)
        } else {
            None
        }
    }

    fn scroll(&mut self, panel: usize, delta: i32) {
        self.panels.truncate(panel + 1);
        self.panels[panel].scroll(delta);
        self.panels[panel].select(None, false);
    }

    fn outside_app(&self, point: POINT) -> bool {
        let window = unsafe { WindowFromPoint(point) };
        window != self.owner && unsafe { GetAncestor(window, GA_ROOT) } != self.owner
    }
}

fn cursor() -> POINT {
    let mut point = POINT::default();
    let _ = unsafe { GetCursorPos(&mut point) };
    point
}

enum Dispatch {
    Done,
    Close(u32, bool),
}

unsafe extern "system" fn window_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if matches!(message, WM_ERASEBKGND | WM_DRAWITEM) {
        return LRESULT(1);
    }
    let handled = MENU.with(|menu| {
        let mut holder = menu.try_borrow_mut().ok()?;
        let session = holder.as_mut()?;
        let panel = session
            .panels
            .iter()
            .position(|panel| panel.window.0 == window)?;
        let root = panel == 0;
        let dispatch = match message {
            WM_PAINT => {
                let mut paint = PAINTSTRUCT::default();
                let hdc = unsafe { BeginPaint(window, &mut paint) };
                let (ancestors, panels) = session.panels.split_at_mut(panel);
                panels[0].paint(
                    hdc,
                    &session.theme,
                    &mut session.text,
                    session.monitor,
                    ancestors,
                    session.wallpaper.as_deref(),
                );
                let _ = unsafe { EndPaint(window, &paint) };
                panels[0].start_after_paint();
                Dispatch::Done
            }
            WM_PRINT | WM_PRINTCLIENT if wparam.0 != 0 => {
                let (ancestors, panels) = session.panels.split_at_mut(panel);
                panels[0].paint(
                    HDC(wparam.0 as _),
                    &session.theme,
                    &mut session.text,
                    session.monitor,
                    ancestors,
                    session.wallpaper.as_deref(),
                );
                Dispatch::Done
            }
            WM_MOUSEMOVE => {
                session.hover(cursor());
                Dispatch::Done
            }
            WM_TIMER if wparam.0 == WINDOW_MOTION_TIMER => {
                session.panels[panel].animate();
                Dispatch::Done
            }
            WM_TIMER if root && wparam.0 == HOVER_TIMER => {
                session.hover_elapsed();
                Dispatch::Done
            }
            WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN => {
                let point = cursor();
                if matches!(session.hit(point), Hit::Outside) {
                    Dispatch::Close(0, session.outside_app(point))
                } else {
                    Dispatch::Done
                }
            }
            WM_LBUTTONUP | WM_RBUTTONUP => match session.hit(cursor()) {
                Hit::Row(panel, row) => session
                    .activate(panel, row, false)
                    .map_or(Dispatch::Done, |action| Dispatch::Close(action, false)),
                Hit::Scroll(panel, delta) => {
                    session.scroll(panel, delta);
                    Dispatch::Done
                }
                _ => Dispatch::Done,
            },
            WM_MOUSEWHEEL => {
                let delta = (wparam.0 >> 16) as i16 as i32;
                if delta != 0 {
                    let index = match session.hit(cursor()) {
                        Hit::Row(panel, _) | Hit::Scroll(panel, _) => panel,
                        _ => session.panels.len() - 1,
                    };
                    session.scroll(index, -delta.signum() * 3);
                }
                Dispatch::Done
            }
            WM_KEYDOWN | WM_SYSKEYDOWN => session
                .key(wparam.0 as u16)
                .map_or(Dispatch::Done, |action| Dispatch::Close(action, false)),
            WM_CHAR => char::from_u32(wparam.0 as u32)
                .and_then(|value| session.character(value))
                .map_or(Dispatch::Done, |action| Dispatch::Close(action, false)),
            WM_COMMAND if (wparam.0 >> 16) as u32 == BN_CLICKED && lparam.0 != 0 => {
                let row = (wparam.0 & 0xffff).checked_sub(1)?;
                if row >= session.panels[panel].entries.len() {
                    return None;
                }
                session
                    .activate(panel, row, true)
                    .map_or(Dispatch::Done, |action| Dispatch::Close(action, false))
            }
            WM_ACTIVATE if root && wparam.0 & 0xffff == WA_INACTIVE as usize => {
                let active = HWND(lparam.0 as _);
                if session.panels.iter().any(|panel| panel.window.0 == active) {
                    Dispatch::Done
                } else {
                    Dispatch::Close(0, active != session.owner)
                }
            }
            WM_CANCELMODE | WM_CLOSE if root => Dispatch::Close(0, false),
            WM_CAPTURECHANGED if root => {
                let point = cursor();
                Dispatch::Close(0, session.outside_app(point))
            }
            _ => return None,
        };
        Some(dispatch)
    });
    match handled {
        Some(Dispatch::Close(action, focus_lost)) => {
            finish(Some(action), focus_lost);
            LRESULT(0)
        }
        Some(Dispatch::Done) => LRESULT(0),
        None => unsafe { DefWindowProcW(window, message, wparam, lparam) },
    }
}
