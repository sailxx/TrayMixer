use std::{collections::HashMap, ffi::c_void, mem::size_of, ptr, slice};

use windows::{
    Win32::{
        Foundation::{COLORREF, HWND, POINT, RECT, SIZE},
        Graphics::{Gdi::*, GdiPlus as gp},
        System::{
            Com::{CLSCTX_INPROC_SERVER, CoCreateInstance},
            Variant::VARIANT,
        },
        UI::{
            Accessibility::*,
            HiDpi::GetDpiForWindow,
            Shell::{
                NIF_GUID, NIF_ICON, NIF_SHOWTIP, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY,
                NIM_SETVERSION, NOTIFYICON_VERSION_4, NOTIFYICONDATAW, NOTIFYICONDATAW_0,
                Shell_NotifyIconW,
            },
            WindowsAndMessaging::*,
        },
    },
    core::{GUID, PCWSTR, w},
};

use super::{WirelessCharge, WirelessKind};

const STRIP_HEIGHT: i32 = 23;
const ICON_NAMESPACE: u128 = 0x90bd5df4_f228_4f08_8b4d_1cb3d83c652a;

#[derive(Clone, Copy)]
pub struct Placement {
    taskbar: isize,
    gap: RECT,
    monitor: RECT,
    dpi: i32,
}

/// Examines visible Windows 11 task buttons. Call from a COM MTA worker.
pub fn find_placement() -> Option<Placement> {
    unsafe {
        let taskbar = FindWindowW(w!("Shell_TrayWnd"), PCWSTR::null()).ok()?;
        if !IsWindowVisible(taskbar).as_bool() {
            return None;
        }
        let tray = FindWindowExW(Some(taskbar), None, w!("TrayNotifyWnd"), PCWSTR::null()).ok()?;
        let bar_rect = window_rect(taskbar)?;
        let tray_rect = window_rect(tray)?;
        let monitor = MonitorFromWindow(taskbar, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(monitor, &mut info).as_bool() {
            return None;
        }
        let dpi = GetDpiForWindow(taskbar) as i32;
        let height = bar_rect.bottom - bar_rect.top;
        if dpi == 0
            || bar_rect.right - bar_rect.left < height * 3
            || height < scale(STRIP_HEIGHT, dpi)
            || !contains(info.rcMonitor, bar_rect)
        {
            return None;
        }

        let automation: IUIAutomation =
            CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).ok()?;
        let root = automation.ElementFromHandle(taskbar).ok()?;
        let frame_id = automation
            .CreatePropertyCondition(UIA_AutomationIdPropertyId, &VARIANT::from("TaskbarFrame"))
            .ok()?;
        let frame = root.FindFirst(TreeScope_Descendants, &frame_id).ok()?;
        let request = automation.CreateCacheRequest().ok()?;
        request
            .SetAutomationElementMode(AutomationElementMode_None)
            .ok()?;
        request.AddProperty(UIA_BoundingRectanglePropertyId).ok()?;
        request.AddProperty(UIA_IsOffscreenPropertyId).ok()?;
        let button_type = automation
            .CreatePropertyCondition(
                UIA_ControlTypePropertyId,
                &VARIANT::from(UIA_ButtonControlTypeId.0),
            )
            .ok()?;
        let buttons = frame
            .FindAllBuildCache(TreeScope_Descendants, &button_type, &request)
            .ok()?;
        let count = buttons.Length().ok()?;
        if count == 0 {
            return None;
        }
        let mut left = bar_rect.left;
        for index in 0..count {
            let button = buttons.GetElement(index).ok()?;
            let bounds = button.CachedBoundingRectangle().ok()?;
            if !button.CachedIsOffscreen().ok()?.as_bool()
                && bounds.right > bounds.left
                && bounds.left < tray_rect.left
                && bounds.top < bar_rect.bottom
                && bounds.bottom > bar_rect.top
            {
                left = left.max(bounds.right);
            }
        }
        let padding = scale(10, dpi);
        Some(Placement {
            taskbar: taskbar.0 as isize,
            gap: RECT {
                left: left + padding,
                top: bar_rect.top,
                right: tray_rect.left - padding,
                bottom: bar_rect.bottom,
            },
            monitor: info.rcMonitor,
            dpi,
        })
    }
}

pub struct BatteryTray {
    window: HWND,
    icons: HashMap<GUID, Indicator>,
    strip: BatteryStrip,
}

impl BatteryTray {
    pub fn new(window: HWND) -> Self {
        Self {
            window,
            icons: HashMap::new(),
            strip: BatteryStrip::default(),
        }
    }

    pub fn apply(
        &mut self,
        charges: &HashMap<GUID, WirelessCharge>,
        placement: Option<Placement>,
        light: bool,
    ) {
        if !charges.is_empty()
            && placement.is_some_and(|placement| self.strip.show(placement, charges, light))
        {
            self.icons.clear();
            return;
        }
        self.strip.hide();
        self.icons.retain(|guid, _| charges.contains_key(guid));
        if charges.is_empty() {
            return;
        }
        let size = unsafe { GetSystemMetrics(SM_CXSMICON) }.max(1);
        for (&guid, charge) in charges {
            let indicator = self.icons.entry(guid).or_insert_with(|| Indicator {
                data: NOTIFYICONDATAW {
                    cbSize: size_of::<NOTIFYICONDATAW>() as u32,
                    hWnd: self.window,
                    uFlags: NIF_GUID | NIF_ICON | NIF_TIP | NIF_SHOWTIP,
                    guidItem: GUID::from_u128(guid.to_u128() ^ ICON_NAMESPACE),
                    ..Default::default()
                },
                visual: None,
                charge: None,
                registered: false,
            });
            indicator.apply(charge, size, light);
        }
    }

    pub fn clear(&mut self) {
        self.strip.hide();
        self.strip.image = None;
        self.icons.clear();
    }

    pub fn taskbar_created(&mut self) {
        for indicator in self.icons.values_mut() {
            indicator.registered = false;
            indicator.register();
        }
    }
}

struct Indicator {
    data: NOTIFYICONDATAW,
    visual: Option<(WirelessKind, u8, i32, bool)>,
    charge: Option<WirelessCharge>,
    registered: bool,
}

impl Indicator {
    fn apply(&mut self, charge: &WirelessCharge, size: i32, light: bool) {
        let next = (charge.kind, charge.percent, size, light);
        let redraw = self.visual != Some(next);
        let renamed = self.charge.as_ref() != Some(charge);
        let mut retired = HICON::default();
        if redraw {
            let Some(icon) = draw_icon(charge, size, light) else {
                return;
            };
            retired = std::mem::replace(&mut self.data.hIcon, icon);
            self.visual = Some(next);
        }
        if renamed || redraw {
            let mut tooltip = format!("{}%", charge.percent);
            if !charge.name.trim().is_empty() {
                tooltip.push_str(" · ");
                tooltip.push_str(&charge.name);
            }
            self.data.szTip.fill(0);
            for (slot, unit) in self.data.szTip[..127]
                .iter_mut()
                .zip(tooltip.encode_utf16())
            {
                *slot = unit;
            }
            self.charge = Some(charge.clone());
        }
        if !self.registered {
            self.register();
        } else if renamed || redraw {
            self.registered = unsafe { Shell_NotifyIconW(NIM_MODIFY, &self.data) }.as_bool();
        }
        if !retired.is_invalid() {
            let _ = unsafe { DestroyIcon(retired) };
        }
    }

    fn register(&mut self) {
        if self.data.hIcon.is_invalid() {
            return;
        }
        unsafe {
            self.registered = Shell_NotifyIconW(NIM_ADD, &self.data).as_bool();
            if self.registered {
                self.data.Anonymous = NOTIFYICONDATAW_0 {
                    uVersion: NOTIFYICON_VERSION_4,
                };
                let _ = Shell_NotifyIconW(NIM_SETVERSION, &self.data);
            }
        }
    }
}

impl Drop for Indicator {
    fn drop(&mut self) {
        unsafe {
            if self.registered {
                let _ = Shell_NotifyIconW(NIM_DELETE, &self.data);
            }
            if !self.data.hIcon.is_invalid() {
                let _ = DestroyIcon(self.data.hIcon);
            }
        }
    }
}

#[derive(Default)]
struct BatteryStrip {
    window: HWND,
    owner: HWND,
    bounds: Option<RECT>,
    visual: Vec<(WirelessKind, u8)>,
    image: Option<Dib>,
    dpi: i32,
    light: bool,
}

impl BatteryStrip {
    fn show(
        &mut self,
        placement: Placement,
        charges: &HashMap<GUID, WirelessCharge>,
        light: bool,
    ) -> bool {
        let owner = HWND(placement.taskbar as *mut c_void);
        let gap = placement.gap;
        if gap.right <= gap.left || !unsafe { IsWindow(Some(owner)) }.as_bool() {
            return false;
        }
        let foreground = unsafe { GetForegroundWindow() };
        if foreground != owner
            && foreground != unsafe { GetShellWindow() }
            && window_rect(foreground).is_some_and(|active| contains(active, placement.monitor))
        {
            return false;
        }

        let mut sorted: Vec<_> = charges.values().collect();
        sorted.sort_by_cached_key(|charge| {
            let kind = if charge.kind == WirelessKind::Other {
                u8::MAX
            } else {
                charge.kind as u8
            };
            (kind, charge.name.to_lowercase(), charge.percent)
        });
        let visual: Vec<_> = sorted
            .iter()
            .map(|charge| (charge.kind, charge.percent))
            .collect();
        let redraw = self.image.is_none()
            || self.visual != visual
            || self.dpi != placement.dpi
            || self.light != light;
        if redraw {
            self.image = render_strip(&visual, placement.dpi, light);
            self.visual = visual;
            self.light = light;
            self.dpi = placement.dpi;
        }
        let Some(image) = &self.image else {
            return false;
        };
        let Some(next) = fit(gap, image.width, image.height) else {
            return false;
        };
        if self.owner != owner || !unsafe { IsWindow(Some(self.window)) }.as_bool() {
            self.destroy_window();
            self.owner = owner;
            self.window = match unsafe {
                CreateWindowExW(
                    WS_EX_NOACTIVATE | WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_TRANSPARENT,
                    w!("STATIC"),
                    w!("TrayMixer battery levels"),
                    WS_POPUP,
                    0,
                    0,
                    0,
                    0,
                    Some(owner),
                    None,
                    None,
                    None,
                )
            } {
                Ok(window) => window,
                Err(_) => return false,
            };
        }
        if !redraw && let Some(bounds) = self.bounds {
            if bounds == next {
                return true;
            }
            let result = unsafe {
                SetWindowPos(
                    self.window,
                    None,
                    next.left,
                    next.top,
                    0,
                    0,
                    SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                )
            };
            if result.is_err() {
                return false;
            }
            self.bounds = Some(next);
            return true;
        }

        let image = self.image.as_ref().expect("battery strip image");
        let bounds = next;
        unsafe {
            let origin = POINT::default();
            let position = POINT {
                x: bounds.left,
                y: bounds.top,
            };
            let size = SIZE {
                cx: image.width,
                cy: image.height,
            };
            let blend = BLENDFUNCTION {
                BlendOp: 0,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: 1,
            };
            if UpdateLayeredWindow(
                self.window,
                None,
                Some(&position),
                Some(&size),
                Some(image.dc),
                Some(&origin),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            )
            .is_err()
            {
                return false;
            }
            let _ = ShowWindow(self.window, SW_SHOWNOACTIVATE);
        }
        self.bounds = Some(bounds);
        true
    }

    fn hide(&mut self) {
        if self.bounds.take().is_some() {
            let _ = unsafe { ShowWindow(self.window, SW_HIDE) };
        }
    }

    fn destroy_window(&mut self) {
        if !self.window.0.is_null() {
            let _ = unsafe { DestroyWindow(self.window) };
            self.window = HWND::default();
        }
        self.bounds = None;
    }
}

impl Drop for BatteryStrip {
    fn drop(&mut self) {
        self.destroy_window();
    }
}

fn fit(gap: RECT, width: i32, height: i32) -> Option<RECT> {
    if width > gap.right - gap.left || height > gap.bottom - gap.top {
        return None;
    }
    let top = gap.top + (gap.bottom - gap.top - height) / 2;
    Some(RECT {
        left: gap.right - width,
        top,
        right: gap.right,
        bottom: top + height,
    })
}

fn contains(rect: RECT, inner: RECT) -> bool {
    rect.left <= inner.left
        && rect.top <= inner.top
        && rect.right >= inner.right
        && rect.bottom >= inner.bottom
}

fn window_rect(window: HWND) -> Option<RECT> {
    let mut bounds = RECT::default();
    unsafe { GetWindowRect(window, &mut bounds) }.ok()?;
    Some(bounds)
}

fn scale(pixels: i32, dpi: i32) -> i32 {
    (pixels * dpi + 48) / 96
}

struct Dib {
    width: i32,
    height: i32,
    dc: HDC,
    bitmap: HBITMAP,
    previous: HGDIOBJ,
    bits: *mut c_void,
}

impl Dib {
    fn new(width: i32, height: i32) -> Option<Self> {
        let mut surface = Self {
            width,
            height,
            dc: HDC::default(),
            bitmap: HBITMAP::default(),
            previous: HGDIOBJ::default(),
            bits: ptr::null_mut(),
        };
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                ..Default::default()
            },
            ..Default::default()
        };
        unsafe {
            surface.bitmap =
                CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut surface.bits, None, 0).ok()?;
            surface.dc = CreateCompatibleDC(None);
            if surface.dc.is_invalid() {
                return None;
            }
            surface.previous = SelectObject(surface.dc, surface.bitmap.into());
            if surface.previous.is_invalid() {
                return None;
            }
            ptr::write_bytes(surface.bits.cast::<u32>(), 0, (width * height) as usize);
        }
        Some(surface)
    }

    fn pixels_mut(&mut self) -> &mut [u32] {
        unsafe { slice::from_raw_parts_mut(self.bits.cast(), (self.width * self.height) as usize) }
    }

    fn detach(&mut self) {
        if !self.previous.is_invalid() {
            let _ = unsafe { SelectObject(self.dc, self.previous) };
            self.previous = HGDIOBJ::default();
        }
    }
}

impl Drop for Dib {
    fn drop(&mut self) {
        unsafe {
            self.detach();
            if !self.dc.is_invalid() {
                let _ = DeleteDC(self.dc);
            }
            if !self.bitmap.is_invalid() {
                let _ = DeleteObject(self.bitmap.into());
            }
        }
    }
}

fn draw_icon(charge: &WirelessCharge, size: i32, light: bool) -> Option<HICON> {
    let mut surface = Dib::new(size, size)?;
    let pixels = surface.pixels_mut();
    let ink = if light { 0xff00_0000 } else { 0xffff_ffff };
    let device = DEVICES[charge.kind as usize];
    let map = |coordinate| (coordinate * size + 8) / 16;
    let mut glyph = |rows: &[&str], x: i32, y: i32| {
        for (row, line) in rows.iter().enumerate() {
            let y = y + row as i32;
            for (column, byte) in line.bytes().enumerate() {
                if byte == b'#' {
                    let x = x + column as i32;
                    for target_y in map(y)..map(y + 1) {
                        let start = (target_y * size + map(x)) as usize;
                        let end = (target_y * size + map(x + 1)) as usize;
                        pixels[start..end].fill(ink);
                    }
                }
            }
        }
    };
    glyph(device, (16 - device[0].len() as i32) / 2, 0);
    let percent = charge.percent.min(100).to_string();
    let mut x = (17 - 5 * percent.len() as i32) / 2;
    for digit in percent.bytes() {
        glyph(DIGITS[(digit - b'0') as usize], x, 8);
        x += 5;
    }

    // A one-bit AND mask also preserves transparency with older shell paths.
    let mask_stride = (size as usize).div_ceil(16) * 2;
    let mut mask = vec![0_u8; mask_stride * size as usize];
    for (index, &pixel) in pixels.iter().enumerate() {
        if pixel == 0 {
            let x = index % size as usize;
            mask[index / size as usize * mask_stride + x / 8] |= 0x80 >> (x % 8);
        }
    }
    surface.detach();
    unsafe {
        let mask = CreateBitmap(size, size, 1, 1, Some(mask.as_ptr().cast()));
        if mask.is_invalid() {
            return None;
        }
        let info = ICONINFO {
            fIcon: true.into(),
            hbmColor: surface.bitmap,
            hbmMask: mask,
            ..Default::default()
        };
        let icon = CreateIconIndirect(&info);
        let _ = DeleteObject(mask.into());
        icon.ok()
    }
}

const DEVICES: &[&[&str]] = &[
    &[
        "............",
        ".#########..",
        ".#.......##.",
        ".#.####..##.",
        ".#.......##.",
        ".#########..",
    ],
    &[".####.", "#.##.#", "#....#", "#....#", "#....#", ".####."],
    &[
        ".##########.",
        "#..........#",
        "#.##.##.##.#",
        "#..........#",
        "#..######..#",
        ".##########.",
    ],
    &[
        "...####...",
        "..#....#..",
        ".#......#.",
        "###....###",
        "###....###",
        ".##....##.",
    ],
];
const DIGITS: &[&[&str]] = &[
    &[".##.", "#..#", "#..#", "#..#", "#..#", "#..#", ".##."],
    &["..#.", ".##.", "..#.", "..#.", "..#.", "..#.", ".###"],
    &[".##.", "#..#", "...#", "..#.", ".#..", "#...", "####"],
    &["###.", "...#", "...#", ".##.", "...#", "...#", "###."],
    &["..#.", ".##.", "#.#.", "#.#.", "####", "..#.", "..#."],
    &["####", "#...", "#...", "###.", "...#", "...#", "###."],
    &[".##.", "#...", "#...", "###.", "#..#", "#..#", ".##."],
    &["####", "...#", "...#", "..#.", "..#.", ".#..", ".#.."],
    &[".##.", "#..#", "#..#", ".##.", "#..#", "#..#", ".##."],
    &[".##.", "#..#", "#..#", ".###", "...#", "...#", ".##."],
];

struct Gdiplus(usize);

impl Gdiplus {
    fn new() -> Option<Self> {
        let input = gp::GdiplusStartupInput {
            GdiplusVersion: 1,
            ..Default::default()
        };
        let mut token = 0;
        (unsafe { gp::GdiplusStartup(&mut token, &input, ptr::null_mut()) } == gp::Ok)
            .then_some(Self(token))
    }
}

impl Drop for Gdiplus {
    fn drop(&mut self) {
        unsafe { gp::GdiplusShutdown(self.0) };
    }
}

struct GraphicsResource<T> {
    ptr: *mut T,
    delete: unsafe fn(*mut T) -> gp::Status,
}

impl<T> GraphicsResource<T> {
    fn new(
        create: impl FnOnce(*mut *mut T) -> gp::Status,
        delete: unsafe fn(*mut T) -> gp::Status,
    ) -> Option<Self> {
        let mut ptr = ptr::null_mut();
        (create(&mut ptr) == gp::Ok).then_some(Self { ptr, delete })
    }
}

impl<T> Drop for GraphicsResource<T> {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            let _ = unsafe { (self.delete)(self.ptr) };
        }
    }
}

fn render_strip(charges: &[(WirelessKind, u8)], dpi: i32, light: bool) -> Option<Dib> {
    const PARGB32: i32 = 0x000e_200b;
    let _gdiplus = Gdiplus::new()?;
    let ink = if light { 0xdc26_2b31 } else { 0xf0f9_fafc };
    let height = scale(STRIP_HEIGHT, dpi);
    let icon_width = scale(11, dpi);
    let pair_gap = scale(4, dpi);
    let device_gap = scale(12, dpi);
    let inset = scale(2, dpi);
    unsafe {
        let family = |name| {
            GraphicsResource::new(
                |out| gp::GdipCreateFontFamilyFromName(name, ptr::null_mut(), out),
                gp::GdipDeleteFontFamily,
            )
        };
        let family = family(w!("Segoe UI Variable Text Semibold"))
            .or_else(|| family(w!("Segoe UI Semibold")))?;
        let font = GraphicsResource::new(
            |out| {
                gp::GdipCreateFont(
                    family.ptr,
                    scale(14, dpi) as f32,
                    gp::FontStyleRegular.0,
                    gp::UnitPixel,
                    out,
                )
            },
            gp::GdipDeleteFont,
        )?;
        let format = GraphicsResource::new(
            |out| gp::GdipStringFormatGetGenericTypographic(out),
            gp::GdipDeleteStringFormat,
        )?;
        let _ = gp::GdipSetStringFormatLineAlign(format.ptr, gp::StringAlignmentCenter);
        let brush = GraphicsResource::new(
            |out| gp::GdipCreateSolidFill(ink, out),
            |brush| gp::GdipDeleteBrush(brush.cast()),
        )?;
        let pen = GraphicsResource::new(
            |out| gp::GdipCreatePen1(ink, 1.45, gp::UnitWorld, out),
            gp::GdipDeletePen,
        )?;
        let _ = gp::GdipSetPenStartCap(pen.ptr, gp::LineCapRound);
        let _ = gp::GdipSetPenEndCap(pen.ptr, gp::LineCapRound);
        let _ = gp::GdipSetPenLineJoin(pen.ptr, gp::LineJoinRound);

        let values: Vec<_> = charges
            .iter()
            .map(|&(_, percent)| format!("{percent}%").encode_utf16().collect::<Vec<_>>())
            .collect();
        let mut metrics = Vec::with_capacity(values.len());
        {
            let sizing = GraphicsResource::new(
                |out| gp::GdipCreateBitmapFromScan0(1, 1, 0, PARGB32, None, out),
                |bitmap| gp::GdipDisposeImage(bitmap.cast()),
            )?;
            let graphics = GraphicsResource::new(
                |out| gp::GdipGetImageGraphicsContext(sizing.ptr.cast(), out),
                gp::GdipDeleteGraphics,
            )?;
            for text in &values {
                let mut bounds = gp::RectF::default();
                let status = gp::GdipMeasureString(
                    graphics.ptr,
                    PCWSTR(text.as_ptr()),
                    text.len() as i32,
                    font.ptr,
                    &gp::RectF::default(),
                    format.ptr,
                    &mut bounds,
                    ptr::null_mut(),
                    ptr::null_mut(),
                );
                if status != gp::Ok {
                    return None;
                }
                metrics.push(bounds.Width.ceil() as i32 + 1);
            }
        }
        let width = inset * 2
            + values.len() as i32 * (icon_width + pair_gap)
            + values.len().saturating_sub(1) as i32 * device_gap
            + metrics.iter().sum::<i32>();
        let surface = Dib::new(width, height)?;
        {
            let bitmap = GraphicsResource::new(
                |out| {
                    gp::GdipCreateBitmapFromScan0(
                        width,
                        height,
                        width * 4,
                        PARGB32,
                        Some(surface.bits.cast()),
                        out,
                    )
                },
                |bitmap| gp::GdipDisposeImage(bitmap.cast()),
            )?;
            let graphics = GraphicsResource::new(
                |out| gp::GdipGetImageGraphicsContext(bitmap.ptr.cast(), out),
                gp::GdipDeleteGraphics,
            )?;
            let _ = gp::GdipSetSmoothingMode(graphics.ptr, gp::SmoothingModeAntiAlias);
            let _ =
                gp::GdipSetTextRenderingHint(graphics.ptr, gp::TextRenderingHintAntiAliasGridFit);
            let mut x = inset;
            for ((&(kind, _), text), &text_width) in
                charges.iter().zip(values.iter()).zip(metrics.iter())
            {
                let mut state = 0;
                let _ = gp::GdipSaveGraphics(graphics.ptr, &mut state);
                let _ = gp::GdipTranslateWorldTransform(
                    graphics.ptr,
                    x as f32,
                    (height - icon_width) as f32 / 2.0,
                    gp::MatrixOrderPrepend,
                );
                let icon_scale = icon_width as f32 / 18.0;
                let _ = gp::GdipScaleWorldTransform(
                    graphics.ptr,
                    icon_scale,
                    icon_scale,
                    gp::MatrixOrderPrepend,
                );
                draw_device(graphics.ptr, pen.ptr, brush.ptr.cast(), kind);
                let _ = gp::GdipRestoreGraphics(graphics.ptr, state);
                x += icon_width + pair_gap;
                let bounds = gp::RectF {
                    X: x as f32,
                    Y: 0.0,
                    Width: (text_width + 2) as f32,
                    Height: height as f32,
                };
                let _ = gp::GdipDrawString(
                    graphics.ptr,
                    PCWSTR(text.as_ptr()),
                    text.len() as i32,
                    font.ptr,
                    &bounds,
                    format.ptr,
                    brush.ptr.cast(),
                );
                x += text_width + device_gap;
            }
            gp::GdipFlush(graphics.ptr, gp::FlushIntentionSync);
        }
        Some(surface)
    }
}

fn draw_device(
    graphics: *mut gp::GpGraphics,
    pen: *mut gp::GpPen,
    brush: *mut gp::GpBrush,
    kind: WirelessKind,
) {
    unsafe {
        let line = |x1, y1, x2, y2| gp::GdipDrawLine(graphics, pen, x1, y1, x2, y2);
        let rect = |x, y, w, h| gp::GdipDrawRectangle(graphics, pen, x, y, w, h);
        let fill = |x, y, w, h| gp::GdipFillRectangle(graphics, brush, x, y, w, h);
        let path = |arcs: &[[f32; 6]]| {
            if let Some(path) = GraphicsResource::new(
                |out| gp::GdipCreatePath(gp::FillModeAlternate, out),
                gp::GdipDeletePath,
            ) {
                for &[x, y, width, height, start, sweep] in arcs {
                    let _ = gp::GdipAddPathArc(path.ptr, x, y, width, height, start, sweep);
                }
                let _ = gp::GdipClosePathFigure(path.ptr);
                let _ = gp::GdipDrawPath(graphics, pen, path.ptr);
            }
        };
        match kind {
            WirelessKind::Mouse => {
                path(&[
                    [3.5, 1.0, 11.0, 9.0, 180.0, 180.0],
                    [3.5, 8.0, 11.0, 9.0, 0.0, 180.0],
                ]);
                let _ = line(9.0, 3.5, 9.0, 7.0);
            }
            WirelessKind::Keyboard => {
                path(&[
                    [0.8, 3.0, 3.0, 3.0, 180.0, 90.0],
                    [14.2, 3.0, 3.0, 3.0, 270.0, 90.0],
                    [14.2, 12.0, 3.0, 3.0, 0.0, 90.0],
                    [0.8, 12.0, 3.0, 3.0, 90.0, 90.0],
                ]);
                for x in (4..=13).step_by(3) {
                    for y in (6..=9).step_by(3) {
                        let _ = fill(x as f32, y as f32, 1.4, 1.3);
                    }
                }
                let _ = line(6.5, 12.3, 11.5, 12.3);
            }
            WirelessKind::Headphones => {
                let _ = gp::GdipDrawArc(graphics, pen, 2.3, 2.0, 13.4, 13.0, 180.0, 180.0);
                let _ = line(2.3, 8.3, 2.3, 12.0);
                let _ = line(15.7, 8.3, 15.7, 12.0);
                let _ = rect(2.3, 9.5, 3.5, 5.5);
                let _ = rect(12.2, 9.5, 3.5, 5.5);
            }
            WirelessKind::Other => {
                let _ = rect(1.0, 4.5, 13.7, 9.0);
                let _ = line(17.0, 7.3, 17.0, 10.7);
                let _ = fill(3.5, 7.0, 7.0, 4.0);
            }
        }
    }
}
