use std::result::Result::Ok;
use std::{mem::size_of, ptr::null_mut};

use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, POINT, RECT, WPARAM},
        Graphics::{Dwm::*, Gdi::*, GdiPlus::*},
        UI::{
            Controls::MARGINS,
            HiDpi::{
                DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_SYSTEM_AWARE, GetSystemMetricsForDpi,
                SetThreadDpiAwarenessContext,
            },
            Shell::{ExtractIconExW, SHDefExtractIconW},
            WindowsAndMessaging::{
                DestroyIcon, HICON, ICON_BIG, ICON_SMALL, SM_CXICON, SM_CXSMICON, SendMessageW,
                WM_SETICON,
            },
        },
    },
    core::{Error, HSTRING, PCWSTR, Result, w},
};

pub struct SystemDpi(DPI_AWARENESS_CONTEXT);

impl SystemDpi {
    pub fn enter() -> Self {
        Self(unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_SYSTEM_AWARE) })
    }
}

impl Drop for SystemDpi {
    fn drop(&mut self) {
        if !self.0.0.is_null() {
            unsafe { SetThreadDpiAwarenessContext(self.0) };
        }
    }
}

use crate::settings;

const PARGB: i32 = 0x000e_200b;
const SCALE_TEXT: i32 = 3;
pub const MICA: u32 = 2;
pub const ACRYLIC: u32 = 3;
pub const FROSTED: u32 = 100;
pub const SOLID: u32 = 101;

pub fn s(value: f32, dpi: u32) -> f32 {
    (value * (dpi as f32 / 96.0)).round_ties_even()
}

pub fn rect(x: f32, y: f32, width: f32, height: f32) -> RectF {
    RectF {
        X: x,
        Y: y,
        Width: width,
        Height: height,
    }
}

pub fn contains(rect: RectF, x: f32, y: f32) -> bool {
    x >= rect.X && x < rect.X + rect.Width && y >= rect.Y && y < rect.Y + rect.Height
}

pub fn alpha(color: u32, opacity: u32) -> u32 {
    (color & 0x00ff_ffff) | (opacity << 24)
}

pub fn opacity(color: u32, fraction: f32) -> u32 {
    alpha(color, ((color >> 24) as f32 * fraction).round() as u32)
}

pub struct Theme {
    pub light: bool,
    pub fg: u32,
    pub sub: u32,
    pub track: u32,
    pub thumb: u32,
    pub thumb_border: u32,
    pub hover: u32,
    pub sep: u32,
    pub media: u32,
    pub tint: u32,
    pub accent: u32,
}

impl Theme {
    pub fn load(taskbar: bool) -> Self {
        let personalize = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize");
        let light = settings::dword(
            personalize,
            if taskbar {
                w!("SystemUsesLightTheme")
            } else {
                w!("AppsUseLightTheme")
            },
        ) == Some(1);
        let mut theme = if light {
            Self {
                light,
                fg: 0xe4000000,
                sub: 0x9e000000,
                track: 0x72000000,
                thumb: 0xffffffff,
                thumb_border: 0x29000000,
                hover: 0x0f000000,
                sep: 0x14000000,
                media: 0x0c000000,
                tint: 0x88f9f9f9,
                accent: 0xff005fb8,
            }
        } else {
            Self {
                light,
                fg: 0xffffffff,
                sub: 0xc5ffffff,
                track: 0x8bffffff,
                thumb: 0xff454545,
                thumb_border: 0x18ffffff,
                hover: 0x15ffffff,
                sep: 0x18ffffff,
                media: 0x40000000,
                tint: 0x9a202020,
                accent: 0xff4cc2ff,
            }
        };
        let accent = settings::binary(
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Accent"),
            w!("AccentPalette"),
        );
        if accent.len() >= 32 {
            let i = if light { 16 } else { 4 };
            theme.accent = u32::from_be_bytes([255, accent[i], accent[i + 1], accent[i + 2]]);
        }
        theme
    }

    pub fn base(&self, backdrop: u32) -> u32 {
        match (self.light, backdrop) {
            (true, SOLID) => 0xffffffff,
            (false, SOLID) => 0xff000000,
            (true, ACRYLIC) => 0xfff9f9f9,
            (false, ACRYLIC) => 0xff262626,
            (false, FROSTED) => 0xff130c0c,
            (true, _) => 0xfff3f3f3,
            (false, _) => 0xff202020,
        }
    }

    pub fn apply(&self, window: HWND, backdrop: u32, frosted_transparency: bool) {
        let margins = MARGINS {
            cxLeftWidth: -1,
            cxRightWidth: -1,
            cyTopHeight: -1,
            cyBottomHeight: -1,
        };
        attribute(
            window,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            u32::from(!self.light),
        );
        attribute(window, DWMWA_WINDOW_CORNER_PREFERENCE, 2);
        attribute(
            window,
            DWMWA_SYSTEMBACKDROP_TYPE,
            if matches!(backdrop, FROSTED | SOLID) {
                DWMSBT_NONE.0 as u32
            } else {
                backdrop
            },
        );
        attribute(
            window,
            DWMWA_BORDER_COLOR,
            if frosted_transparency {
                0xffff_fffe
            } else {
                0xffff_ffff
            },
        );
        let _ = unsafe { DwmExtendFrameIntoClientArea(window, &margins) };
    }
}

fn attribute(window: HWND, attribute: DWMWINDOWATTRIBUTE, value: u32) {
    let _ = unsafe { DwmSetWindowAttribute(window, attribute, (&value as *const u32).cast(), 4) };
}

pub struct GdiPlus(usize);

impl GdiPlus {
    pub fn start() -> Result<Self> {
        let mut token = 0;
        let input = GdiplusStartupInput {
            GdiplusVersion: 1,
            ..Default::default()
        };
        check(unsafe { GdiplusStartup(&mut token, &input, null_mut()) })?;
        Ok(Self(token))
    }
}

impl Drop for GdiPlus {
    fn drop(&mut self) {
        unsafe { GdiplusShutdown(self.0) };
    }
}

fn check(status: Status) -> Result<()> {
    if status == Status(0) {
        return std::result::Result::Ok(());
    }
    Err(Error::new(
        windows::core::HRESULT(0x80004005_u32 as i32),
        format!("GDI+ error {}", status.0),
    ))
}

macro_rules! resource {
    ($name:ident, $obj:ty, $destroy:ident) => {
        struct $name(*mut $obj);

        impl $name {
            fn new(build: impl FnOnce(*mut *mut $obj) -> Status) -> Result<Self> {
                let mut handle = null_mut();
                check(build(&mut handle))?;
                Ok(Self(handle))
            }
        }

        impl Drop for $name {
            fn drop(&mut self) {
                unsafe { $destroy(self.0.cast()) };
            }
        }
    };
}

resource!(Bitmap, GpBitmap, GdipDisposeImage);
resource!(Graphics, GpGraphics, GdipDeleteGraphics);
resource!(Brush, GpSolidFill, GdipDeleteBrush);
resource!(Pen, GpPen, GdipDeletePen);
resource!(Path, GpPath, GdipDeletePath);
resource!(Family, GpFontFamily, GdipDeleteFontFamily);
resource!(Font, GpFont, GdipDeleteFont);
resource!(Format, GpStringFormat, GdipDeleteStringFormat);
resource!(
    ImageAttributes,
    GpImageAttributes,
    GdipDisposeImageAttributes
);
resource!(Gradient, GpLineGradient, GdipDeleteBrush);

pub struct Icon(Bitmap);

pub fn mixer_icon(size: i32, dim: bool, light: bool) -> Result<HICON> {
    let _runtime = GdiPlus::start()?;
    let bitmap = Bitmap::new_blank(size, size)?;
    let graphics = bitmap.graphics()?;
    unsafe {
        GdipSetSmoothingMode(graphics.0, SmoothingModeAntiAlias);
        GdipSetPixelOffsetMode(graphics.0, PixelOffsetModeHighQuality);
    }
    let canvas = Canvas(&graphics);
    let n = f64::from(size);
    let thickness = (n * 0.07).round_ties_even().max(2.0) as f32;
    let radius = (n * 0.11).round_ties_even().max(2.0) as f32;
    let pad = (n * 0.08).round_ties_even().max(1.0) as f32;
    let end = size as f32 - pad;
    let opacity = if dim { 110 } else { 255 };
    let color = if light { 0 } else { 0xffffff };
    let red = alpha(0xff453a, opacity);
    for (row, value) in [(0.22, 0.72), (0.5, 0.3), (0.78, 0.55)] {
        let cy = (size as f32 * row).round_ties_even();
        let cx = (pad + radius + (end - pad - 2.0 * radius) * value).round_ties_even();
        let top = cy - thickness / 2.0;
        canvas.pill(
            rect(pad, top, end - pad, thickness),
            alpha(color, opacity * 40 / 100),
        );
        canvas.pill(rect(pad, top, cx - pad, thickness), red);
        canvas.ellipse(
            rect(cx - radius, cy - radius, radius * 2.0, radius * 2.0),
            alpha(color, opacity),
        );
    }
    let mut icon = HICON::default();
    unsafe {
        GdipFlush(graphics.0, FlushIntentionSync);
        drop(graphics);
        check(GdipCreateHICONFromBitmap(bitmap.0, &mut icon))?;
    }
    Ok(icon)
}

pub(crate) struct WindowIcons([Option<HICON>; 2]);

impl WindowIcons {
    pub(crate) fn set(window: HWND, dpi: u32) -> Self {
        let light = Theme::load(true).light;
        Self(
            [(ICON_SMALL, SM_CXSMICON), (ICON_BIG, SM_CXICON)].map(|(kind, metric)| {
                let size = unsafe { GetSystemMetricsForDpi(metric, dpi) }.max(16);
                let icon = mixer_icon(size, false, light).ok()?;
                unsafe {
                    SendMessageW(
                        window,
                        WM_SETICON,
                        Some(WPARAM(kind as usize)),
                        Some(LPARAM(icon.0 as isize)),
                    );
                }
                Some(icon)
            }),
        )
    }
}

impl Drop for WindowIcons {
    fn drop(&mut self) {
        for icon in self.0.into_iter().flatten() {
            let _ = unsafe { DestroyIcon(icon) };
        }
    }
}

// The owned HICON can cross threads. GDI+ bitmaps stay on the UI thread.
pub struct ExtractedIcon(isize);

impl ExtractedIcon {
    pub fn extract(path: &str) -> Option<Self> {
        let path = HSTRING::from(path);
        // Prefer a larger resource so high-DPI rows can downsample a detailed icon.
        let mut high_res = HICON::default();
        let result = unsafe { SHDefExtractIconW(&path, 0, 0, Some(&mut high_res), None, 64) };
        if !high_res.is_invalid() {
            let icon = Self(high_res.0 as isize);
            if result.is_ok() {
                return Some(icon);
            }
        }
        let mut handle = HICON::default();
        let count = unsafe { ExtractIconExW(&path, 0, Some(&mut handle), None, 1) };
        let icon = (!handle.0.is_null()).then_some(Self(handle.0 as isize));
        if count == 1 { icon } else { None }
    }

    pub fn into_bitmap(self) -> Option<Icon> {
        Bitmap::new(|out| unsafe { GdipCreateBitmapFromHICON(HICON(self.0 as _), out) })
            .ok()
            .map(Icon)
    }
}

impl Drop for ExtractedIcon {
    fn drop(&mut self) {
        let _ = unsafe { DestroyIcon(HICON(self.0 as _)) };
    }
}

impl Bitmap {
    fn new_blank(width: i32, height: i32) -> Result<Self> {
        Self::new(|out| unsafe { GdipCreateBitmapFromScan0(width, height, 0, PARGB, None, out) })
    }

    fn graphics(&self) -> Result<Graphics> {
        Graphics::new(|out| unsafe { GdipGetImageGraphicsContext(self.0.cast(), out) })
    }
}

pub struct Surface {
    graphics: Graphics,
    bitmap: Bitmap,
    dib: Dib,
    pub width: i32,
    pub height: i32,
}

impl Surface {
    pub fn new(width: i32, height: i32) -> Result<Self> {
        let dib = Dib::new(width, height)?;
        let bitmap = Bitmap::new(|out| unsafe {
            GdipCreateBitmapFromScan0(width, height, width * 4, PARGB, Some(dib.bits.cast()), out)
        })?;
        let graphics = bitmap.graphics()?;
        unsafe {
            GdipSetSmoothingMode(graphics.0, SmoothingModeAntiAlias);
            GdipSetInterpolationMode(graphics.0, InterpolationModeHighQualityBicubic);
        }
        Ok(Self {
            graphics,
            bitmap,
            dib,
            width,
            height,
        })
    }

    pub fn canvas(&self, background: u32) -> Canvas<'_> {
        unsafe { GdipGraphicsClear(self.graphics.0, background) };
        Canvas(&self.graphics)
    }

    pub fn copy_region(&self, area: RECT, buffer: &mut Vec<u32>) {
        let row_width = (area.right - area.left) as usize;
        buffer.clear();
        buffer.reserve(row_width * (area.bottom - area.top) as usize);
        unsafe { GdipFlush(self.graphics.0, FlushIntentionSync) };
        for y in area.top..area.bottom {
            let offset = (y * self.width + area.left) as usize;
            let row = unsafe {
                std::slice::from_raw_parts(self.dib.bits.cast::<u32>().add(offset), row_width)
            };
            buffer.extend_from_slice(row);
        }
    }

    pub fn restore_region(&self, area: RECT, buffer: &[u32]) -> Canvas<'_> {
        let row_width = (area.right - area.left) as usize;
        unsafe { GdipFlush(self.graphics.0, FlushIntentionSync) };
        for (y, row) in (area.top..area.bottom).zip(buffer.chunks_exact(row_width)) {
            let offset = (y * self.width + area.left) as usize;
            unsafe {
                std::ptr::copy_nonoverlapping(
                    row.as_ptr(),
                    self.dib.bits.cast::<u32>().add(offset),
                    row_width,
                )
            };
        }
        Canvas(&self.graphics)
    }

    pub fn blit(&self, destination: HDC) {
        self.blit_height(destination, self.height);
    }

    pub fn blit_height(&self, destination: HDC, height: i32) {
        self.blit_region(destination, self.width, height);
    }

    fn blit_region(&self, destination: HDC, width: i32, height: i32) {
        unsafe {
            GdipFlush(self.graphics.0, FlushIntentionSync);
            let _ = BitBlt(
                destination,
                0,
                0,
                width,
                height,
                Some(self.dib.dc),
                0,
                0,
                SRCCOPY,
            );
        }
    }

    pub fn blit_popup(
        &self,
        destination: HDC,
        height: i32,
        size: (i32, i32),
        scratch: &mut Option<Self>,
    ) {
        if size == (self.width, height) {
            self.blit_height(destination, height);
            return;
        }
        if scratch
            .as_ref()
            .is_none_or(|surface| surface.width < size.0 || surface.height < size.1)
        {
            *scratch = Self::new(self.width, self.height).ok();
        }
        let Some(scaled) = scratch else {
            self.blit_height(destination, height);
            return;
        };
        // StretchBlt can discard the DIB's alpha on a DWM-backed window.
        // Scale the premultiplied surface first, then present it with an unscaled copy.
        let result = unsafe {
            GdipFlush(self.graphics.0, FlushIntentionSync);
            GdipSetCompositingMode(scaled.graphics.0, CompositingModeSourceCopy);
            GdipSetPixelOffsetMode(scaled.graphics.0, PixelOffsetModeHalf);
            GdipDrawImageRectRectI(
                scaled.graphics.0,
                self.bitmap.0.cast(),
                0,
                0,
                size.0,
                size.1,
                0,
                0,
                self.width,
                height,
                UnitPixel,
                std::ptr::null(),
                0,
                null_mut(),
            )
        };
        if check(result).is_ok() {
            scaled.blit_region(destination, size.0, size.1);
        } else {
            self.blit_height(destination, height);
        }
    }
}

struct Dib {
    dc: HDC,
    bitmap: HBITMAP,
    previous: HGDIOBJ,
    bits: *mut std::ffi::c_void,
}

impl Dib {
    fn new(width: i32, height: i32) -> Result<Self> {
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = null_mut();
        let bitmap = unsafe { CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0)? };
        let dc = unsafe { CreateCompatibleDC(None) };
        if dc.0.is_null() {
            let _ = unsafe { DeleteObject(bitmap.into()) };
            return Err(Error::from_thread());
        }
        let previous = unsafe { SelectObject(dc, bitmap.into()) };
        Ok(Self {
            dc,
            bitmap,
            previous,
            bits,
        })
    }
}

impl Drop for Dib {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.previous);
            let _ = DeleteObject(self.bitmap.into());
            let _ = DeleteDC(self.dc);
        }
    }
}

pub struct Canvas<'a>(&'a Graphics);

impl Canvas<'_> {
    pub fn lines(&self, points: &[PointF], width: f32, color: u32) {
        if let Ok(pen) = Pen::new(|ptr| unsafe { GdipCreatePen1(color, width, UnitPixel, ptr) }) {
            unsafe { GdipDrawLines(self.0.0, pen.0, points.as_ptr(), points.len() as i32) };
        }
    }

    pub fn polygon(&self, points: &[PointF], color: u32) {
        if let Ok(brush) = Brush::new(|ptr| unsafe { GdipCreateSolidFill(color, ptr) }) {
            unsafe {
                GdipFillPolygon(
                    self.0.0,
                    brush.0.cast(),
                    points.as_ptr(),
                    points.len() as i32,
                    FillModeAlternate,
                )
            };
        }
    }
    pub fn frosted_outline(&self, region: RectF, radius: f32, width: f32) {
        let colors = [0x50808080, 0x50404040, 0x50808080];
        let points = [0.0, 0.25, 1.0];
        let Ok(brush) = Gradient::new(|out| unsafe {
            GdipCreateLineBrushFromRect(
                &region,
                colors[0],
                colors[2],
                LinearGradientModeVertical,
                WrapModeTile,
                out,
            )
        }) else {
            return;
        };
        unsafe {
            GdipSetLinePresetBlend(brush.0, colors.as_ptr(), points.as_ptr(), 3);
        }
        let Ok(pen) =
            Pen::new(|out| unsafe { GdipCreatePen2(brush.0.cast(), width, UnitWorld, out) })
        else {
            return;
        };
        self.round_shape(region, radius, |path| unsafe {
            GdipDrawPath(self.0.0, pen.0, path);
        });
    }

    pub fn wallpaper_at(&self, image: &crate::frosted::FrostedImage, region: RectF, origin: POINT) {
        let Ok(bitmap) = Bitmap::new(|out| unsafe {
            GdipCreateBitmapFromScan0(
                image.width,
                image.height,
                image.width * 4,
                crate::frosted::RGB32,
                Some(image.pixels.as_ptr().cast()),
                out,
            )
        }) else {
            return;
        };
        let source = image.source(RectF {
            X: region.X + origin.x as f32,
            Y: region.Y + origin.y as f32,
            ..region
        });
        unsafe {
            GdipDrawImageRectRect(
                self.0.0,
                bitmap.0.cast(),
                region.X,
                region.Y,
                region.Width,
                region.Height,
                source.X,
                source.Y,
                source.Width,
                source.Height,
                UnitPixel,
                std::ptr::null(),
                0,
                null_mut(),
            );
            GdipFlush(self.0.0, FlushIntentionSync);
        }
        self.fill(region, crate::frosted::TINT);
    }

    pub fn fill(&self, r: RectF, color: u32) {
        if let Ok(brush) = Brush::new(|out| unsafe { GdipCreateSolidFill(color, out) }) {
            unsafe { GdipFillRectangle(self.0.0, brush.0.cast(), r.X, r.Y, r.Width, r.Height) };
        }
    }

    pub fn round(&self, r: RectF, radius: f32, color: u32) {
        self.round_shape(r, radius, |path| {
            if let Ok(brush) = Brush::new(|out| unsafe { GdipCreateSolidFill(color, out) }) {
                unsafe { GdipFillPath(self.0.0, brush.0.cast(), path) };
            }
        });
    }

    pub fn outline(&self, r: RectF, radius: f32, width: f32, color: u32) {
        self.round_shape(r, radius, |path| {
            if let Ok(pen) = Pen::new(|out| unsafe { GdipCreatePen1(color, width, UnitWorld, out) })
            {
                unsafe { GdipDrawPath(self.0.0, pen.0, path) };
            }
        });
    }

    fn round_shape(&self, r: RectF, radius: f32, use_path: impl FnOnce(*mut GpPath)) {
        let diameter = (radius * 2.0).min(r.Width).min(r.Height);
        if diameter <= 0.0 {
            return;
        }
        if let Ok(path) = Path::new(|out| unsafe { GdipCreatePath(FillModeAlternate, out) }) {
            let right = r.X + r.Width - diameter;
            let bottom = r.Y + r.Height - diameter;
            unsafe {
                GdipAddPathArc(path.0, r.X, r.Y, diameter, diameter, 180.0, 90.0);
                GdipAddPathArc(path.0, right, r.Y, diameter, diameter, 270.0, 90.0);
                GdipAddPathArc(path.0, right, bottom, diameter, diameter, 0.0, 90.0);
                GdipAddPathArc(path.0, r.X, bottom, diameter, diameter, 90.0, 90.0);
                GdipClosePathFigure(path.0);
            }
            use_path(path.0);
        }
    }

    pub fn pill(&self, r: RectF, color: u32) {
        self.round(r, r.Height / 2.0, color);
    }

    pub fn ellipse(&self, r: RectF, color: u32) {
        if let Ok(brush) = Brush::new(|out| unsafe { GdipCreateSolidFill(color, out) }) {
            unsafe { GdipFillEllipse(self.0.0, brush.0.cast(), r.X, r.Y, r.Width, r.Height) };
        }
    }

    pub fn semicircle(&self, r: RectF, color: u32) {
        if let Ok(brush) = Brush::new(|out| unsafe { GdipCreateSolidFill(color, out) }) {
            unsafe {
                GdipFillPie(
                    self.0.0,
                    brush.0.cast(),
                    r.X,
                    r.Y,
                    r.Width,
                    r.Height,
                    90.0,
                    180.0,
                )
            };
        }
    }

    pub fn ellipse_outline(&self, r: RectF, color: u32) {
        if let Ok(pen) = Pen::new(|out| unsafe { GdipCreatePen1(color, 1.0, UnitWorld, out) }) {
            unsafe { GdipDrawEllipse(self.0.0, pen.0, r.X, r.Y, r.Width, r.Height) };
        }
    }

    pub fn box_outline(&self, r: RectF, width: f32, color: u32) {
        if let Ok(pen) = Pen::new(|out| unsafe { GdipCreatePen1(color, width, UnitWorld, out) }) {
            unsafe { GdipDrawRectangle(self.0.0, pen.0, r.X, r.Y, r.Width, r.Height) };
        }
    }

    pub fn icon(&self, icon: &Icon, r: RectF, opacity: f32) {
        let (mut width, mut height) = (0, 0);
        let image = icon.0.0.cast();
        unsafe {
            GdipGetImageWidth(image, &mut width);
            GdipGetImageHeight(image, &mut height);
            let attrs = if opacity < 1.0 {
                ImageAttributes::new(|out| GdipCreateImageAttributes(out)).ok()
            } else {
                None
            };
            if let Some(attrs) = &attrs {
                let mut matrix = ColorMatrix::default();
                for i in 0..5 {
                    matrix.m[i * 6] = if i == 3 { opacity } else { 1.0 };
                }
                GdipSetImageAttributesColorMatrix(
                    attrs.0,
                    ColorAdjustTypeDefault,
                    true,
                    &matrix,
                    std::ptr::null(),
                    ColorMatrixFlagsDefault,
                );
            }
            GdipDrawImageRectRectI(
                self.0.0,
                image,
                r.X.round_ties_even() as i32,
                r.Y.round_ties_even() as i32,
                r.Width as i32,
                r.Height as i32,
                0,
                0,
                width as i32,
                height as i32,
                UnitPixel,
                attrs.as_ref().map_or(std::ptr::null(), |attrs| attrs.0),
                0,
                null_mut(),
            );
        }
    }
}

pub fn warm_popup_fonts(dpi: u32) -> Result<()> {
    let _runtime = GdiPlus::start()?;
    let mut text = Text::new(dpi)?;
    let surface = Surface::new(240, 32)?;
    let canvas = surface.canvas(0);
    for (sample, face) in [
        ("TrayMixer Громкость", Face::Text),
        ("100%", Face::Value),
        ("\u{e767}", Face::Glyph),
        ("\u{e768}", Face::MediaGlyph),
    ] {
        text.draw(
            &canvas,
            sample,
            face,
            0xff000000,
            rect(0.0, 0.0, 240.0, 32.0),
            StringAlignmentNear,
            0,
        );
    }
    Ok(())
}

pub enum Face {
    Text,
    Value,
    Battery,
    Glyph,
    MediaGlyph,
    DialogHeading,
    DialogCode,
}

pub struct Text {
    fonts: [Font; 7],
    scratch: Option<(i32, i32, Graphics, Bitmap)>,
    normal: Format,
    measure: Format,
}

impl Text {
    pub fn new(dpi: u32) -> Result<Self> {
        let body = Family::named(w!("Inter")).or_else(|_| Family::named(w!("Segoe UI")))?;
        let glyph = Family::named(w!("Segoe Fluent Icons"))
            .or_else(|_| Family::named(w!("Segoe MDL2 Assets")))?;
        let heading = Family::named(w!("Segoe UI Variable Text Semibold"))
            .or_else(|_| Family::named(w!("Segoe UI Semibold")))
            .or_else(|_| Family::named(w!("Segoe UI")))?;
        let code = Family::named(w!("Consolas")).or_else(|_| Family::named(w!("Courier New")))?;
        let font = |family: &Family, size| {
            Font::new(|out| unsafe {
                GdipCreateFont(
                    family.0,
                    s(size, dpi) * SCALE_TEXT as f32,
                    FontStyleRegular.0,
                    UnitPixel,
                    out,
                )
            })
        };
        Ok(Self {
            fonts: [
                font(&body, 14.0)?,
                font(&body, 16.0)?,
                font(&body, 12.0)?,
                font(&glyph, 17.0)?,
                font(&glyph, 16.0)?,
                font(&heading, 22.0)?,
                font(&code, 28.0)?,
            ],
            scratch: None,
            normal: Format::typographic()?,
            measure: Format::typographic()?,
        })
    }

    pub fn width(&self, canvas: &Canvas, text: &str, face: Face) -> f32 {
        let text = HSTRING::from(text);
        let mut bounds = RectF::default();
        unsafe {
            GdipMeasureString(
                canvas.0.0,
                &text,
                text.len() as i32,
                self.fonts[face as usize].0,
                &RectF::default(),
                self.measure.0,
                &mut bounds,
                null_mut(),
                null_mut(),
            );
        }
        (bounds.Width / SCALE_TEXT as f32).ceil()
    }

    #[allow(clippy::too_many_arguments)]
    pub fn draw(
        &mut self,
        canvas: &Canvas,
        value: &str,
        face: Face,
        color: u32,
        r: RectF,
        align: StringAlignment,
        digit_width: i32,
    ) {
        self.draw_text(canvas, value, face, color, r, align, digit_width, false);
    }

    pub fn draw_wrapped(&mut self, canvas: &Canvas, value: &str, face: Face, color: u32, r: RectF) {
        self.draw_text(canvas, value, face, color, r, StringAlignmentNear, 0, true);
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_text(
        &mut self,
        canvas: &Canvas,
        value: &str,
        face: Face,
        color: u32,
        r: RectF,
        align: StringAlignment,
        digit_width: i32,
        wrap: bool,
    ) {
        let width = r.Width.round_ties_even() as i32;
        let height = r.Height.round_ties_even() as i32;
        if value.is_empty() || width <= 0 || height <= 0 {
            return;
        }
        let (wide_width, wide_height) = (width * SCALE_TEXT, height * SCALE_TEXT);
        if !self
            .scratch
            .as_ref()
            .is_some_and(|(w, h, _, _)| *w >= wide_width && *h >= wide_height)
        {
            let w = self
                .scratch
                .as_ref()
                .map_or(wide_width, |(w, _, _, _)| (*w).max(wide_width));
            let h = self
                .scratch
                .as_ref()
                .map_or(wide_height, |(_, h, _, _)| (*h).max(wide_height));
            let Ok(image) = Bitmap::new_blank(w, h) else {
                return;
            };
            let Ok(graphics) = image.graphics() else {
                return;
            };
            self.scratch = Some((w, h, graphics, image));
        }
        let (_, _, graphics, image) = self.scratch.as_ref().unwrap();
        let Ok(brush) = Brush::new(|out| unsafe { GdipCreateSolidFill(color, out) }) else {
            return;
        };
        let mut draw = rect(0.0, 0.0, wide_width as f32, wide_height as f32);
        unsafe {
            GdipGraphicsClear(graphics.0, 0);
            GdipSetTextRenderingHint(graphics.0, TextRenderingHintAntiAlias);
            GdipSetStringFormatLineAlign(
                self.normal.0,
                if wrap {
                    StringAlignmentNear
                } else {
                    StringAlignmentCenter
                },
            );
            GdipSetStringFormatAlign(
                self.normal.0,
                if digit_width > 0 {
                    StringAlignmentCenter
                } else {
                    align
                },
            );
            GdipSetStringFormatTrimming(
                self.normal.0,
                if digit_width > 0 {
                    StringTrimmingNone
                } else {
                    StringTrimmingEllipsisCharacter
                },
            );
            let flags = if wrap { 0 } else { StringFormatFlagsNoWrap.0 };
            GdipSetStringFormatFlags(
                self.normal.0,
                flags
                    | if digit_width > 0 {
                        StringFormatFlagsNoClip.0
                    } else {
                        0
                    },
            );
            let value = HSTRING::from(value);
            let font = self.fonts[face as usize].0;
            if digit_width > 0 {
                let cell = digit_width * SCALE_TEXT;
                draw.X = (wide_width - value.len() as i32 * cell) as f32;
                draw.Width = cell as f32;
                for ch in value.iter() {
                    GdipDrawString(
                        graphics.0,
                        PCWSTR(ch),
                        1,
                        font,
                        &draw,
                        self.normal.0,
                        brush.0.cast(),
                    );
                    draw.X += cell as f32;
                }
            } else {
                GdipDrawString(
                    graphics.0,
                    &value,
                    value.len() as i32,
                    font,
                    &draw,
                    self.normal.0,
                    brush.0.cast(),
                );
            }
            GdipFlush(graphics.0, FlushIntentionSync);
            GdipSetPixelOffsetMode(canvas.0.0, PixelOffsetModeHighQuality);
            GdipDrawImageRectRectI(
                canvas.0.0,
                image.0.cast(),
                r.X.round_ties_even() as i32,
                r.Y.round_ties_even() as i32,
                width,
                height,
                0,
                0,
                wide_width,
                wide_height,
                UnitPixel,
                std::ptr::null(),
                0,
                null_mut(),
            );
            GdipSetPixelOffsetMode(canvas.0.0, PixelOffsetModeDefault);
        }
    }
}

impl Family {
    fn named(name: PCWSTR) -> Result<Self> {
        Self::new(|out| unsafe { GdipCreateFontFamilyFromName(name, null_mut(), out) })
    }
}

impl Format {
    fn typographic() -> Result<Self> {
        Self::new(|out| unsafe { GdipStringFormatGetGenericTypographic(out) })
    }
}
