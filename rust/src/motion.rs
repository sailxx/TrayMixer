use std::time::Instant;

use windows::Win32::{
    Foundation::{COLORREF, HWND, RECT},
    UI::WindowsAndMessaging::*,
};

pub const WINDOW_MOTION_TIMER: usize = 0x7f01;

pub(crate) struct Tween {
    start: Instant,
    from: f32,
    to: f32,
    duration_ms: u64,
}

impl Tween {
    pub(crate) fn new(now: Instant, from: f32, to: f32, duration_ms: u64) -> Self {
        Self {
            start: now,
            from,
            to,
            duration_ms,
        }
    }

    pub(crate) fn active(&self, now: Instant) -> bool {
        now.duration_since(self.start).as_millis() < u128::from(self.duration_ms)
    }

    pub(crate) fn target(&self) -> f32 {
        self.to
    }

    pub(crate) fn value(&self, now: Instant) -> f32 {
        if !self.active(now) {
            return self.to;
        }
        let progress =
            now.duration_since(self.start).as_secs_f32() * 1000.0 / self.duration_ms as f32;
        // Ease out with cubic-bezier(0.23, 1, 0.32, 1).
        let (mut low, mut high) = (0.0, 1.0);
        for _ in 0..10 {
            let t = (low + high) / 2.0;
            let inverse = 1.0 - t;
            let x = 3.0 * inverse * t * (0.23 * inverse + 0.32 * t) + t * t * t;
            if x < progress {
                low = t;
            } else {
                high = t;
            }
        }
        let eased = 1.0 - (1.0_f32 - (low + high) / 2.0).powi(3);
        self.from + (self.to - self.from) * eased
    }
}

pub struct WindowMotion {
    enabled: bool,
    style: Option<i32>,
    rect: Option<RECT>,
    dialog_bounds: Option<RECT>,
    progress: f32,
    tween: Option<Tween>,
    closing: bool,
}

impl WindowMotion {
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled,
            style: None,
            rect: None,
            dialog_bounds: None,
            progress: 0.0,
            tween: None,
            closing: false,
        }
    }

    pub fn closing(&self) -> bool {
        self.closing
    }

    pub fn show(&mut self, window: HWND) {
        if self.style.is_none() && self.progress == 0.0 {
            self.progress = 0.25;
        }
        self.start(window, true);
    }

    // True when the caller can release the window immediately.
    pub fn close(&mut self, window: HWND) -> bool {
        if self.closing {
            return false;
        }
        !self.start(window, false)
    }

    pub fn stop_opening(&mut self, window: HWND) {
        if self.tween.is_some() && !self.closing {
            self.finish(window, true);
        }
    }

    fn start(&mut self, window: HWND, show: bool) -> bool {
        let was_closing = self.closing;
        self.closing = !show;
        let target = if show { 1.0 } else { 0.0 };
        let now = Instant::now();
        if let Some(tween) = &self.tween {
            if was_closing == self.closing {
                return true;
            }
            self.progress = tween.value(now);
        }
        let distance = (target - self.progress).abs();
        if !self.enabled || distance < 0.015 {
            self.finish(window, show);
            return false;
        }

        if self.dialog_bounds.is_none() {
            let mut bounds = RECT::default();
            if unsafe { GetWindowRect(window, &mut bounds) }.is_ok() {
                self.dialog_bounds = Some(bounds);
            }
        }
        let style = *self
            .style
            .get_or_insert_with(|| unsafe { GetWindowLongW(window, GWL_EXSTYLE) });
        let transparent = if self.closing { WS_EX_TRANSPARENT.0 } else { 0 };
        unsafe {
            SetWindowLongW(
                window,
                GWL_EXSTYLE,
                style | (WS_EX_LAYERED.0 | transparent) as i32,
            );
        }
        if !self.frame(window)
            || unsafe { SetTimer(Some(window), WINDOW_MOTION_TIMER, 15, None) } == 0
        {
            self.finish(window, show);
            return false;
        }

        let duration = if show { 250 } else { 145 };
        let duration = ((duration as f32 * distance).round() as u64).max(45);
        self.tween = Some(Tween::new(now, self.progress, target, duration));
        true
    }

    /// Returns true once the exit animation has finished.
    pub fn tick(&mut self, window: HWND) -> bool {
        let Some(tween) = &self.tween else {
            return false;
        };
        let now = Instant::now();
        self.progress = tween.value(now);
        if !tween.active(now) {
            self.finish(window, !self.closing);
            self.closing
        } else {
            let _ = self.frame(window);
            false
        }
    }

    fn frame(&mut self, window: HWND) -> bool {
        let opacity = self.progress * 255.0;
        if unsafe {
            SetLayeredWindowAttributes(window, COLORREF(0), opacity.round() as u8, LWA_ALPHA)
        }
        .is_err()
        {
            return false;
        }
        let inset = 0.055 * (1.0 - self.progress);
        // Resizing the frame preserves the native Windows caption and rounded corners.
        // Child controls keep their positions and stay visible throughout the reveal.
        if let Some(bounds) = self.dialog_bounds {
            let x = (((bounds.right - bounds.left) as f32 * inset) / 2.0).round() as i32;
            let y = (((bounds.bottom - bounds.top) as f32 * inset) / 2.0).round() as i32;
            let frame = RECT {
                left: bounds.left + x,
                right: bounds.right - x,
                top: bounds.top + y,
                bottom: bounds.bottom - y,
            };
            if self.rect != Some(frame) && position(window, frame) {
                self.rect = Some(frame);
            }
        }
        true
    }

    fn finish(&mut self, window: HWND, show: bool) {
        self.tween = None;
        self.progress = if show { 1.0 } else { 0.0 };
        let _ = unsafe { KillTimer(Some(window), WINDOW_MOTION_TIMER) };
        if !show {
            let _ = unsafe { ShowWindow(window, SW_HIDE) };
        }
        let last_rect = self.rect.take();
        if let Some(bounds) = self.dialog_bounds.take()
            && last_rect != Some(bounds)
        {
            position(window, bounds);
        }
        if let Some(style) = self.style.take() {
            unsafe { SetWindowLongW(window, GWL_EXSTYLE, style) };
        }
    }
}

fn position(window: HWND, bounds: RECT) -> bool {
    unsafe {
        SetWindowPos(
            window,
            None,
            bounds.left,
            bounds.top,
            bounds.right - bounds.left,
            bounds.bottom - bounds.top,
            SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
        )
    }
    .is_ok()
}
