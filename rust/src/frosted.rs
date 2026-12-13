use std::{
    os::windows::ffi::OsStrExt,
    ptr::null_mut,
    sync::{Arc, Mutex},
    thread,
};

use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, RECT, WPARAM},
        Graphics::{
            Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromRect},
            GdiPlus::*,
        },
        System::Com::{
            CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
            CoUninitialize,
        },
        UI::{
            Shell::{
                DESKTOP_WALLPAPER_POSITION, DWPOS_CENTER, DWPOS_FIT, DWPOS_SPAN, DWPOS_STRETCH,
                DWPOS_TILE, DesktopWallpaper, IDesktopWallpaper,
            },
            WindowsAndMessaging::{
                GetSystemMetrics, PostMessageW, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN,
                SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SPI_GETHIGHCONTRAST,
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW, WM_APP,
            },
        },
    },
    core::{PCWSTR, PWSTR, w},
};

use crate::{
    paint::{ACRYLIC, FROSTED, GdiPlus, MICA},
    settings,
};

pub const WALLPAPER_READY: u32 = WM_APP + 21;
pub const RGB32: i32 = 0x0002_2009;

pub fn enabled(backdrop: u32) -> bool {
    if !matches!(backdrop, FROSTED | ACRYLIC | MICA) {
        return false;
    }
    let personalize = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize");
    if settings::dword(personalize, w!("EnableTransparency")) == Some(0) {
        return false;
    }
    #[repr(C)]
    struct HighContrast {
        size: u32,
        flags: u32,
        scheme: PWSTR,
    }
    let mut contrast = HighContrast {
        size: size_of::<HighContrast>() as u32,
        flags: 0,
        scheme: PWSTR::null(),
    };
    let result = unsafe {
        SystemParametersInfoW(
            SPI_GETHIGHCONTRAST,
            contrast.size,
            Some((&mut contrast as *mut HighContrast).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    const HIGH_CONTRAST_ON: u32 = 1;
    result.is_err() || contrast.flags & HIGH_CONTRAST_ON == 0
}

pub fn surface_tint(base: u32, backdrop: u32) -> u32 {
    if backdrop == FROSTED {
        return 0x2600_0000;
    }
    let alpha = if backdrop == MICA { 232 } else { 183 };
    (alpha << 24) | (base & 0x00ff_ffff)
}

pub struct FrostedImage {
    pub width: i32,
    pub height: i32,
    pub pixels: Vec<u32>,
    bounds: RECT,
    capture: RECT,
}

impl FrostedImage {
    pub fn source(&self, region: RectF) -> RectF {
        RectF {
            X: ((self.bounds.left - self.capture.left) as f32 + region.X) / 2.0,
            Y: ((self.bounds.top - self.capture.top) as f32 + region.Y) / 2.0,
            Width: region.Width / 2.0,
            Height: region.Height / 2.0,
        }
    }
}

pub struct FrostedWallpaper {
    window: isize,
    shared: Arc<Mutex<Work>>,
}

impl FrostedWallpaper {
    pub fn new(window: HWND) -> Self {
        Self {
            window: window.0 as isize,
            shared: Arc::new(Mutex::new(Work::default())),
        }
    }

    pub fn prepare(&self, bounds: RECT, dpi: u32) -> Option<Arc<FrostedImage>> {
        if bounds.right <= bounds.left || bounds.bottom <= bounds.top {
            return None;
        }
        let request = Request { bounds, dpi };
        let mut work = self.shared.lock().unwrap();
        if work.request == Some(request) {
            return work.image.clone();
        }
        work.request = Some(request);
        work.image = None;
        work.generation = work.generation.wrapping_add(1);
        if !work.running {
            work.running = true;
            let shared = Arc::clone(&self.shared);
            let window = self.window;
            if thread::Builder::new()
                .name("TrayMixer wallpaper".into())
                .spawn(move || prepare_images(window, &shared))
                .is_err()
            {
                work.running = false;
                work.request = None;
            }
        }
        None
    }

    pub fn clear(&self) {
        let mut work = self.shared.lock().unwrap();
        work.generation = work.generation.wrapping_add(1);
        work.request = None;
        work.image = None;
    }
}

impl Drop for FrostedWallpaper {
    fn drop(&mut self) {
        self.clear();
    }
}

#[derive(Clone, Copy, PartialEq)]
struct Request {
    bounds: RECT,
    dpi: u32,
}

#[derive(Default)]
struct Work {
    request: Option<Request>,
    generation: u64,
    running: bool,
    image: Option<Arc<FrostedImage>>,
}

fn prepare_images(window: isize, shared: &Mutex<Work>) {
    loop {
        let (request, generation) = {
            let mut work = shared.lock().unwrap();
            let Some(request) = work.request else {
                work.running = false;
                return;
            };
            (request, work.generation)
        };
        let image = render(request);
        let mut work = shared.lock().unwrap();
        if generation != work.generation {
            continue;
        }
        work.image = image.map(Arc::new);
        work.running = false;
        let _ = unsafe {
            PostMessageW(
                Some(HWND(window as _)),
                WALLPAPER_READY,
                WPARAM(0),
                LPARAM(0),
            )
        };
        return;
    }
}

fn render(request: Request) -> Option<FrostedImage> {
    let _com = Apartment::new()?;
    let _drawing = GdiPlus::start().ok()?;
    let desktop: IDesktopWallpaper =
        unsafe { CoCreateInstance(&DesktopWallpaper, None, CLSCTX_ALL).ok()? };
    let bounds = request.bounds;
    let monitor = unsafe { MonitorFromRect(&bounds, MONITOR_DEFAULTTONEAREST) };
    let mut monitor_info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if !unsafe { GetMonitorInfoW(monitor, &mut monitor_info) }.as_bool() {
        return None;
    }
    let mut screen = monitor_info.rcMonitor;
    let color = unsafe { desktop.GetBackgroundColor().ok()? }.0;
    let background =
        u32::from_be_bytes([255, color as u8, (color >> 8) as u8, (color >> 16) as u8]);
    let position = unsafe { desktop.GetPosition().ok()? };
    let path = wallpaper_path(&desktop, screen)?;
    if position == DWPOS_SPAN {
        screen = virtual_screen();
    }

    let scale = request.dpi as f32 / 96.0;
    let radius = (20.0 * scale / 2.0 - 0.5).round_ties_even().max(1.0) as i32;
    let padding = 6 * radius;
    let capture = RECT {
        left: bounds.left - padding,
        top: bounds.top - padding,
        right: bounds.right + padding,
        bottom: bounds.bottom + padding,
    };
    let width = (capture.right - capture.left + 1) / 2;
    let height = (capture.bottom - capture.top + 1) / 2;
    let count = usize::try_from(width)
        .ok()?
        .checked_mul(usize::try_from(height).ok()?)?;
    let mut pixels = Vec::new();
    pixels.try_reserve_exact(count).ok()?;
    pixels.resize(count, 0u32);
    {
        // The memory remains alive until the target bitmap and its graphics are released.
        let bitmap = Image::new_bitmap(width, height, &mut pixels)?;
        let graphics = Graphics::on_image(&bitmap)?;
        unsafe {
            GdipGraphicsClear(graphics.0, background);
            GdipScaleWorldTransform(graphics.0, 0.5, 0.5, MatrixOrderPrepend);
            GdipTranslateWorldTransform(
                graphics.0,
                -capture.left as f32,
                -capture.top as f32,
                MatrixOrderPrepend,
            );
            GdipSetInterpolationMode(graphics.0, InterpolationModeHighQualityBicubic);
        }
        if !path.0.is_null()
            && unsafe { *path.0.0 != 0 }
            && let Some(wallpaper) = Image::load(PCWSTR(path.0.0)).or_else(load_fallback)
        {
            draw_wallpaper(&graphics, &wallpaper, position, screen);
        }
    }
    blur(
        &mut pixels,
        width as usize,
        height as usize,
        radius as usize,
    );
    Some(FrostedImage {
        width,
        height,
        pixels,
        bounds,
        capture,
    })
}

fn virtual_screen() -> RECT {
    unsafe {
        let left = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let top = GetSystemMetrics(SM_YVIRTUALSCREEN);
        RECT {
            left,
            top,
            right: left + GetSystemMetrics(SM_CXVIRTUALSCREEN),
            bottom: top + GetSystemMetrics(SM_CYVIRTUALSCREEN),
        }
    }
}

fn wallpaper_path(desktop: &IDesktopWallpaper, screen: RECT) -> Option<TaskString> {
    let count = unsafe { desktop.GetMonitorDevicePathCount().ok()? };
    let center_x = screen.left + (screen.right - screen.left) / 2;
    let center_y = screen.top + (screen.bottom - screen.top) / 2;
    for index in 0..count {
        let monitor = TaskString(unsafe { desktop.GetMonitorDevicePathAt(index).ok()? });
        let Some(bounds) = (unsafe { desktop.GetMonitorRECT(PCWSTR(monitor.0.0)).ok() }) else {
            continue;
        };
        if (bounds.left..bounds.right).contains(&center_x)
            && (bounds.top..bounds.bottom).contains(&center_y)
        {
            return unsafe {
                desktop
                    .GetWallpaper(PCWSTR(monitor.0.0))
                    .ok()
                    .map(TaskString)
            };
        }
    }
    unsafe { desktop.GetWallpaper(PCWSTR::null()).ok().map(TaskString) }
}

fn load_fallback() -> Option<Image> {
    let mut path = std::path::PathBuf::from(std::env::var_os("APPDATA")?);
    path.push("Microsoft");
    path.push("Windows");
    path.push("Themes");
    path.push("TranscodedWallpaper");
    let wide: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
    Image::load(PCWSTR(wide.as_ptr()))
}

fn draw_wallpaper(
    graphics: &Graphics,
    image: &Image,
    position: DESKTOP_WALLPAPER_POSITION,
    screen: RECT,
) {
    let x = screen.left as f32;
    let y = screen.top as f32;
    let width = (screen.right - screen.left) as f32;
    let height = (screen.bottom - screen.top) as f32;
    unsafe {
        if position == DWPOS_TILE {
            let mut texture = null_mut();
            if GdipCreateTexture(image.0, WrapModeTile, &mut texture) == Ok {
                GdipTranslateTextureTransform(texture, x, y, MatrixOrderPrepend);
                GdipFillRectangle(graphics.0, texture.cast(), x, y, width, height);
                GdipDeleteBrush(texture.cast());
            }
            return;
        }
        let (mut original_width, mut original_height) = (0, 0);
        if GdipGetImageWidth(image.0, &mut original_width) != Ok
            || GdipGetImageHeight(image.0, &mut original_height) != Ok
            || original_width == 0
            || original_height == 0
        {
            return;
        }
        let original_width = original_width as f32;
        let original_height = original_height as f32;
        let (x_scale, y_scale) = (width / original_width, height / original_height);
        let uniform = match position {
            DWPOS_FIT => x_scale.min(y_scale),
            DWPOS_CENTER => 1.0,
            _ => x_scale.max(y_scale),
        };
        let (draw_width, draw_height) = if position == DWPOS_STRETCH {
            (width, height)
        } else {
            (original_width * uniform, original_height * uniform)
        };
        GdipDrawImageRect(
            graphics.0,
            image.0,
            x + (width - draw_width) / 2.0,
            y + (height - draw_height) / 2.0,
            draw_width,
            draw_height,
        );
    }
}

fn blur(pixels: &mut [u32], width: usize, height: usize, radius: usize) {
    let mut scratch = vec![0; width.max(height)];
    for _ in 0..3 {
        for line in pixels.chunks_exact_mut(width) {
            blur_line(line, &mut scratch[..width], 1, radius);
        }
        for x in 0..width {
            blur_line(&mut pixels[x..], &mut scratch[..height], width, radius);
        }
    }
}

fn blur_line(pixels: &mut [u32], scratch: &mut [u32], stride: usize, radius: usize) {
    let count = (radius * 2 + 1) as u32;
    let bias = radius as u32;
    let last = scratch.len() - 1;
    let channels = |pixel: u32| ((pixel >> 16) & 255, (pixel >> 8) & 255, pixel & 255);
    let (mut red, mut green, mut blue) = (0u32, 0u32, 0u32);
    for i in 0..=radius * 2 {
        let (r, g, b) = channels(pixels[i.saturating_sub(radius).min(last) * stride]);
        red += r;
        green += g;
        blue += b;
    }
    for (i, pixel) in scratch.iter_mut().enumerate() {
        *pixel = 0xff00_0000
            | (((red + bias) / count) << 16)
            | (((green + bias) / count) << 8)
            | ((blue + bias) / count);
        let (add_r, add_g, add_b) = channels(pixels[(i + radius + 1).min(last) * stride]);
        let (sub_r, sub_g, sub_b) = channels(pixels[i.saturating_sub(radius) * stride]);
        red = red + add_r - sub_r;
        green = green + add_g - sub_g;
        blue = blue + add_b - sub_b;
    }
    for (i, pixel) in scratch.iter().copied().enumerate() {
        pixels[i * stride] = pixel;
    }
}

struct Apartment;

impl Apartment {
    fn new() -> Option<Self> {
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok().ok()? };
        Some(Self)
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

struct TaskString(PWSTR);

impl Drop for TaskString {
    fn drop(&mut self) {
        unsafe { CoTaskMemFree(Some(self.0.0.cast())) };
    }
}

struct Image(*mut GpImage);

impl Image {
    fn new_bitmap(width: i32, height: i32, pixels: &mut [u32]) -> Option<Self> {
        let mut image = null_mut();
        let result = unsafe {
            GdipCreateBitmapFromScan0(
                width,
                height,
                width.checked_mul(4)?,
                RGB32,
                Some(pixels.as_mut_ptr().cast()),
                &mut image,
            )
        };
        (result == Ok).then(|| Self(image.cast()))
    }

    fn load(path: PCWSTR) -> Option<Self> {
        let mut image = null_mut();
        let result = unsafe { GdipLoadImageFromFile(path, &mut image) };
        (result == Ok).then(|| Self(image))
    }
}

impl Drop for Image {
    fn drop(&mut self) {
        let _ = unsafe { GdipDisposeImage(self.0) };
    }
}

struct Graphics(*mut GpGraphics);

impl Graphics {
    fn on_image(image: &Image) -> Option<Self> {
        let mut graphics = null_mut();
        let result = unsafe { GdipGetImageGraphicsContext(image.0, &mut graphics) };
        (result == Ok).then(|| Self(graphics))
    }
}

impl Drop for Graphics {
    fn drop(&mut self) {
        let _ = unsafe { GdipDeleteGraphics(self.0) };
    }
}
