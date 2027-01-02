use crate::motion::Tween;

use std::{
    collections::{BTreeMap, BTreeSet},
    time::Instant,
};

use windows::{
    Win32::{
        Foundation::{HWND, POINT, RECT},
        Graphics::{
            Gdi::HDC,
            GdiPlus::{RectF, StringAlignmentCenter, StringAlignmentFar, StringAlignmentNear},
        },
    },
    core::Result,
};

use crate::{
    media::{MediaAction, MediaTrack},
    paint::{
        self, ACRYLIC, Canvas, FROSTED, Face, Icon, SOLID, Surface, Text, Theme, alpha, contains,
        opacity, rect,
    },
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Part {
    Toggle,
    Title,
    Slider,
    Media(MediaAction),
    Timeline,
}

#[derive(PartialEq, Eq)]
pub enum Entry {
    Media,
    Separator,
    Note(String),
    Row(Row),
}

#[derive(PartialEq, Eq)]
pub struct Row {
    pub key: String,
    pub title: String,
    pub glyph: &'static str,
    pub icon_path: Option<String>,
    pub default: bool,
    pub can_default: bool,
    pub can_mute: bool,
    pub toggle: bool,
    pub level: u32,
    pub muted: bool,
    pub battery: Option<u8>,
}

pub const DIM_KEY: &str = "blue:dim";
pub const EXTRA_DIM_KEY: &str = "blue:extra-dim";

const HOVER_MS: u64 = 120;
const STATE_MS: u64 = 160;
const DEVICE_MS: u64 = 200;
const MUTED_OPACITY: f32 = 0.6;

#[derive(Default)]
struct RowMotion {
    arrival: Option<Tween>,
    selected: Option<Tween>,
    enabled: Option<Tween>,
}

impl RowMotion {
    fn animate_mute(&mut self, now: Instant, was_muted: bool, muted: bool) {
        let from = self
            .enabled
            .as_ref()
            .map_or(f32::from(!was_muted), |t| t.value(now));
        let to = f32::from(!muted);
        let remaining = (to - from).abs();
        let duration = (remaining * STATE_MS as f32).ceil() as u64;
        self.enabled = (duration > 0).then(|| Tween::new(now, from, to, duration.max(55)));
    }

    fn pending(&self) -> bool {
        self.arrival.is_some() || self.selected.is_some() || self.enabled.is_some()
    }
}

fn mix_color(from: u32, to: u32, fraction: f32) -> u32 {
    [0, 8, 16, 24].into_iter().fold(0, |color, shift| {
        let a = ((from >> shift) & 255) as f32;
        let b = ((to >> shift) & 255) as f32;
        color | (((a + (b - a) * fraction).round() as u32) << shift)
    })
}

pub struct Popup {
    dpi: u32,
    backdrop: u32,
    frosted_transparency: bool,
    theme: Theme,
    text: Option<Text>,
    surface: Option<Surface>,
    scaled_surface: Option<Surface>,
    icons: BTreeMap<String, Option<Icon>>,
    show_icons: bool,
    pub entries: Vec<Entry>,
    pub scroll: i32,
    pub hover: Option<(usize, Part)>,
    motion_enabled: bool,
    row_motion: BTreeMap<String, RowMotion>,
    hover_motion: Vec<((usize, Part), Tween)>,
    pub drag: Option<usize>,
    pub track: Option<MediaTrack>,
    pub media_focus: Option<Part>,
    pub seek: Option<i64>,
    painted_progress: Option<i32>,
    timeline_background: Vec<u32>,
    timeline_background_rect: Option<RECT>,
    pub russian: bool,
}

impl Popup {
    pub fn new(dpi: u32, backdrop: u32, russian: bool) -> Result<Self> {
        Ok(Self {
            dpi,
            backdrop,
            frosted_transparency: false,
            theme: Theme::load(backdrop == FROSTED),
            text: Some(Text::new(dpi)?),
            surface: None,
            scaled_surface: None,
            icons: BTreeMap::new(),
            show_icons: true,
            entries: Vec::new(),
            scroll: 0,
            hover: None,
            motion_enabled: false,
            row_motion: BTreeMap::new(),
            hover_motion: Vec::new(),
            drag: None,
            track: None,
            media_focus: None,
            seek: None,
            painted_progress: None,
            timeline_background: Vec::new(),
            timeline_background_rect: None,
            russian,
        })
    }

    fn progress(&self) -> Option<i32> {
        let track = self.track.as_ref().filter(|track| track.has_timeline())?;
        let fraction = ((self.seek.unwrap_or_else(|| track.position()) - track.start) as f64
            / (track.end - track.start) as f64)
            .clamp(0.0, 1.0);
        Some((fraction as f32 * self.timeline(0.0).Width * 4.0).round_ties_even() as i32)
    }

    pub fn progress_changed(&self) -> bool {
        self.progress() != self.painted_progress
    }

    pub fn timeline_rect(&self) -> RECT {
        let area = self.timeline(self.px(6.0) - self.scroll as f32);
        let pad = self.px(5.0);
        RECT {
            left: (area.X - pad) as i32,
            top: area.Y as i32,
            right: (area.X + area.Width + pad) as i32,
            bottom: (area.Y + area.Height) as i32,
        }
    }

    pub fn apply_theme(&mut self, window: HWND, backdrop: u32, frosted_transparency: bool) {
        self.backdrop = backdrop;
        self.frosted_transparency = frosted_transparency;
        self.theme = Theme::load(backdrop == FROSTED);
        self.timeline_background_rect = None;
        self.theme.apply(window, backdrop, frosted_transparency);
    }

    fn px(&self, value: f32) -> f32 {
        paint::s(value, self.dpi)
    }

    pub fn width(&self) -> i32 {
        self.px(if self.show_icons { 344.0 } else { 328.0 }) as i32
    }

    fn height_of(&self, item: &Entry) -> f32 {
        self.px(match item {
            Entry::Media => 63.0,
            Entry::Separator => 9.0,
            Entry::Note(_) => 40.0,
            Entry::Row(row) if row.toggle => 43.0,
            Entry::Row(_) => 54.0,
        })
    }

    pub fn content_height(&self) -> i32 {
        (self.px(6.0) * 2.0 + self.entries.iter().map(|e| self.height_of(e)).sum::<f32>()) as i32
    }

    pub fn row_at(&self, y: i32) -> Option<usize> {
        let y = y as f32 + self.scroll as f32;
        let mut top = self.px(6.0);
        self.entries.iter().position(|entry| {
            let bottom = top + self.height_of(entry);
            let contains = y >= top && y < bottom;
            top = bottom;
            contains
        })
    }

    pub fn hit(&self, x: i32, y: i32) -> Option<(usize, Part)> {
        let index = self.row_at(y)?;
        let x = x as f32;
        let y = y as f32 + self.scroll as f32;
        let top = self.px(6.0)
            + self.entries[..index]
                .iter()
                .map(|entry| self.height_of(entry))
                .sum::<f32>();
        match &self.entries[index] {
            Entry::Row(row) => {
                if row.toggle {
                    return (x >= self.px(8.0) && x < self.width() as f32 - self.px(8.0))
                        .then_some((index, Part::Toggle));
                }
                let title = self.title_rect(top, row);
                let over_title = contains(title, x, y);
                let over_toggle = if self.show_icons {
                    contains(self.row_icon_rect(top), x, y)
                } else {
                    over_title
                };
                if row.can_mute && over_toggle {
                    return Some((index, Part::Toggle));
                }
                if row.can_default && !row.default && over_title {
                    return Some((index, Part::Title));
                }
                let mut area = self.slider(top);
                area.Height += self.px(4.0);
                contains(area, x, y).then_some((index, Part::Slider))
            }
            Entry::Media => {
                let track = self.track.as_ref()?;
                if track.can_seek() && contains(self.timeline(top), x, y) {
                    return Some((index, Part::Timeline));
                }
                MEDIA_BUTTONS.iter().enumerate().find_map(|(i, action)| {
                    (track.can_execute(*action) && contains(self.media_button(top, i), x, y))
                        .then_some((index, Part::Media(*action)))
                })
            }
            Entry::Separator | Entry::Note(_) => None,
        }
    }

    pub fn side_margin(&self) -> i32 {
        self.px(16.0) as i32
    }

    pub fn scroll_step(&self) -> i32 {
        self.px(54.0) as i32
    }

    pub fn slider_value(&self, x: i32) -> u32 {
        let r = self.slider(0.0);
        let radius = self.px(10.0);
        (100.0 * ((x as f32 - r.X - radius) / (r.Width - 2.0 * radius)).clamp(0.0, 1.0))
            .round_ties_even() as u32
    }

    pub fn seek_value(&self, x: i32) -> Option<i64> {
        let track = self.track.as_ref()?;
        let r = self.timeline(0.0);
        let fraction = ((x as f64 - r.X as f64) / r.Width as f64).clamp(0.0, 1.0);
        Some(track.clamp_seek(track.start + ((track.end - track.start) as f64 * fraction) as i64))
    }

    pub fn prepare_open(&mut self, dpi: u32, russian: bool) -> Result<()> {
        if self.dpi != dpi {
            self.text = Some(Text::new(dpi)?);
            self.dpi = dpi;
        }
        self.russian = russian;
        Ok(())
    }

    pub fn reset(&mut self) {
        self.entries.clear();
        self.scroll = 0;
        self.hover = None;
        self.row_motion.clear();
        self.hover_motion.clear();
        self.drag = None;
        self.track = None;
        self.media_focus = None;
        self.seek = None;
        self.painted_progress = None;
        self.timeline_background_rect = None;
    }

    pub fn set_motion(&mut self, enabled: bool) {
        self.motion_enabled = enabled;
        if !enabled {
            self.row_motion.clear();
            self.hover_motion.clear();
        }
    }

    pub fn update_entries(&mut self, entries: Vec<Entry>) {
        let same_layout = self.entries.len() == entries.len()
            && self
                .entries
                .iter()
                .zip(&entries)
                .all(|(old, new)| match (old, new) {
                    (Entry::Row(old), Entry::Row(new)) => old.key == new.key,
                    _ => std::mem::discriminant(old) == std::mem::discriminant(new),
                });
        if !same_layout {
            self.hover = None;
            self.hover_motion.clear();
        }
        if self.motion_enabled && !self.entries.is_empty() {
            let now = Instant::now();
            let previous: BTreeMap<_, _> = self
                .entries
                .iter()
                .filter_map(|entry| match entry {
                    Entry::Row(row) => Some((row.key.as_str(), row)),
                    _ => None,
                })
                .collect();
            let mut active = BTreeMap::new();
            for entry in &entries {
                let Entry::Row(row) = entry else { continue };
                let mut motion = self.row_motion.remove(&row.key).unwrap_or_default();
                if let Some(old) = previous.get(row.key.as_str()) {
                    if old.default != row.default {
                        let from = motion
                            .selected
                            .as_ref()
                            .map_or(f32::from(old.default), |t| t.value(now));
                        motion.selected =
                            Some(Tween::new(now, from, f32::from(row.default), STATE_MS));
                    }
                    if old.muted != row.muted {
                        motion.animate_mute(now, old.muted, row.muted);
                    }
                } else if row.can_default {
                    motion.arrival = Some(Tween::new(now, 0.0, 1.0, DEVICE_MS));
                }
                if motion.pending() {
                    active.insert(row.key.clone(), motion);
                }
            }
            self.row_motion = active;
        }
        self.entries = entries;
    }

    pub fn set_row_muted(&mut self, index: usize, muted: bool) {
        let Some(Entry::Row(row)) = self.entries.get_mut(index) else {
            return;
        };
        if row.muted != muted {
            if self.motion_enabled {
                self.row_motion
                    .entry(row.key.clone())
                    .or_default()
                    .animate_mute(Instant::now(), row.muted, muted);
            }
            row.muted = muted;
        }
    }

    pub fn set_hover(&mut self, hover: Option<(usize, Part)>) -> bool {
        if self.hover == hover {
            return false;
        }
        if self.motion_enabled {
            let now = Instant::now();
            for (target, to) in [(self.hover, 0.0), (hover, 1.0)] {
                let Some(target) = target else { continue };
                if let Some((_, tween)) =
                    self.hover_motion.iter_mut().find(|(key, _)| *key == target)
                {
                    *tween = Tween::new(now, tween.value(now), to, HOVER_MS);
                } else {
                    self.hover_motion
                        .push((target, Tween::new(now, 1.0 - to, to, HOVER_MS)));
                }
            }
        }
        self.hover = hover;
        true
    }

    pub fn motion_pending(&self) -> bool {
        !self.row_motion.is_empty() || !self.hover_motion.is_empty()
    }

    pub fn finish_motion_frames(&mut self) {
        let now = Instant::now();
        self.hover_motion.retain(|(_, tween)| tween.active(now));
        self.row_motion.retain(|_, row| {
            for tween in [&mut row.arrival, &mut row.selected, &mut row.enabled] {
                if tween.as_ref().is_some_and(|t| !t.active(now)) {
                    *tween = None;
                }
            }
            row.pending()
        });
    }

    fn hover_amount(&self, target: (usize, Part), now: Instant) -> f32 {
        self.hover_motion
            .iter()
            .find(|(key, _)| *key == target)
            .map_or(f32::from(self.hover == Some(target)), |(_, tween)| {
                tween.value(now)
            })
    }

    pub fn set_show_icons(&mut self, show: bool) {
        if self.show_icons != show {
            self.show_icons = show;
            self.hover = None;
            self.hover_motion.clear();
            self.timeline_background_rect = None;
        }
    }

    pub fn pending_icons(&self) -> Vec<String> {
        if !self.show_icons {
            return Vec::new();
        }
        let available = 256_usize.saturating_sub(self.icons.len());
        self.entries
            .iter()
            .filter_map(|entry| match entry {
                Entry::Row(row) => row.icon_path.as_ref(),
                _ => None,
            })
            .filter(|path| !self.icons.contains_key(*path))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .take(available)
            .cloned()
            .collect()
    }

    pub fn cache_icon(&mut self, path: String, icon: Option<Icon>) {
        self.icons.insert(path, icon);
    }

    pub fn present_cached(&mut self, hdc: HDC, height: i32, size: (i32, i32)) -> bool {
        if let Some(surface) = &self.surface {
            surface.blit_popup(hdc, height, size, &mut self.scaled_surface);
            true
        } else {
            false
        }
    }

    pub fn paint(
        &mut self,
        hdc: HDC,
        logical_size: (i32, i32),
        client_size: (i32, i32),
        opaque: bool,
        wallpaper: Option<(&crate::frosted::FrostedImage, POINT)>,
        dirty: Option<RECT>,
    ) -> Result<()> {
        let (width, height) = logical_size;
        if width <= 0 || height <= 0 {
            return Ok(());
        }
        let cached = self
            .surface
            .as_ref()
            .is_some_and(|cached| cached.width == width && cached.height >= height);
        if !cached {
            // Leave room for adjacent resize frames to reuse the same DIB.
            let capacity = ((height + 127) / 128) * 128;
            self.surface = Some(Surface::new(width, capacity)?);
        }
        let surface = self.surface.take().unwrap();
        let background = match self.backdrop {
            _ if opaque => self.theme.base(self.backdrop),
            FROSTED | SOLID => self.theme.base(self.backdrop),
            ACRYLIC => self.theme.tint,
            _ => 0,
        };
        let mut timeline = self.timeline_rect();
        timeline.left = timeline.left.max(0);
        timeline.top = timeline.top.max(0);
        timeline.right = timeline.right.min(width);
        timeline.bottom = timeline.bottom.min(height);
        let visible_timeline = timeline.left < timeline.right
            && timeline.top < timeline.bottom
            && self.track.as_ref().is_some_and(MediaTrack::has_timeline);
        let timeline_only = dirty.is_some_and(|clip| {
            cached
                && visible_timeline
                && self.timeline_background_rect == Some(timeline)
                && clip.left >= timeline.left
                && clip.top >= timeline.top
                && clip.right <= timeline.right
                && clip.bottom <= timeline.bottom
        });
        self.painted_progress = self.progress();
        let now = Instant::now();
        let media_top = self.px(6.0) - self.scroll as f32;
        if timeline_only {
            let canvas = surface.restore_region(timeline, &self.timeline_background);
            self.draw_timeline(&canvas, media_top, now);
            surface.blit_popup(hdc, height, client_size, &mut self.scaled_surface);
            self.surface = Some(surface);
            return Ok(());
        }
        let canvas = surface.canvas(background);
        if let Some((image, origin)) = wallpaper {
            canvas.wallpaper_at(image, rect(0.0, 0.0, width as f32, height as f32), origin);
        }
        let mut y = media_top;
        if self.frosted_transparency {
            canvas.frosted_outline(
                rect(0.5, 0.5, width as f32 - 1.0, height as f32 - 1.0),
                self.px(10.0),
                self.dpi as f32 / 96.0,
            );
        }
        let mut text = self.text.take().unwrap();
        for (index, item) in self.entries.iter().enumerate() {
            let item_height = self.height_of(item);
            if y + item_height > 0.0 && y < height as f32 {
                match item {
                    Entry::Media => self.draw_media(&canvas, &mut text, y, now),
                    Entry::Separator => {
                        let margin = self.px(16.0);
                        canvas.fill(
                            rect(
                                margin,
                                y + (item_height / 2.0).floor(),
                                self.width() as f32 - self.px(32.0),
                                self.px(1.0).max(1.0),
                            ),
                            self.theme.sep,
                        );
                    }
                    Entry::Note(note) => text.draw(
                        &canvas,
                        note,
                        Face::Text,
                        self.theme.sub,
                        rect(
                            self.px(16.0),
                            y,
                            self.width() as f32 - self.px(32.0),
                            item_height,
                        ),
                        StringAlignmentNear,
                        0,
                    ),
                    Entry::Row(row) => self.draw_row(&canvas, &mut text, index, row, y, now),
                }
            }
            y += item_height;
        }
        self.text = Some(text);
        self.timeline_background_rect = visible_timeline.then_some(timeline);
        if visible_timeline {
            surface.copy_region(timeline, &mut self.timeline_background);
            self.draw_timeline(&canvas, media_top, now);
        }
        surface.blit_popup(hdc, height, client_size, &mut self.scaled_surface);
        self.surface = Some(surface);
        Ok(())
    }

    fn row_content_left(&self) -> f32 {
        self.px(if self.show_icons { 49.0 } else { 16.0 })
    }

    fn icon_rect(&self, center_y: f32) -> RectF {
        let s = |value| self.px(value);
        rect(s(13.0), center_y - s(32.0) / 2.0, s(32.0), s(32.0))
    }

    fn row_icon_rect(&self, y: f32) -> RectF {
        self.icon_rect(y + self.px(26.0))
    }

    fn battery_width(&self, battery: u8) -> f32 {
        self.px(if battery >= 100 {
            61.0
        } else if battery >= 10 {
            54.0
        } else {
            47.0
        })
    }

    fn title_rect(&self, y: f32, row: &Row) -> RectF {
        let x = self.row_content_left();
        let end = self.width() as f32 - self.px(16.0);
        let battery = row
            .battery
            .map_or(0.0, |level| self.battery_width(level) + self.px(6.0));
        rect(x, y + self.px(5.0), end - x - battery, self.px(20.0))
    }

    fn slider(&self, y: f32) -> RectF {
        let x = self.row_content_left() - self.px(10.0) + self.px(4.0).max(2.0) / 2.0;
        rect(
            x,
            y + self.px(26.0),
            self.width() as f32 - self.px(58.0) - x,
            self.px(22.0),
        )
    }

    fn draw_row_icon(&self, canvas: &Canvas, text: &mut Text, row: &Row, area: RectF, color: u32) {
        if matches!(row.key.as_str(), DIM_KEY | EXTRA_DIM_KEY) {
            let s = |value| self.px(value);
            let x = area.X + area.Width / 2.0;
            let y = area.Y + area.Height / 2.0;
            let shape =
                |left, top, width, height| rect(x + s(left), y + s(top), s(width), s(height));
            let disk = shape(-4.75, -4.75, 9.5, 9.5);
            if row.key == EXTRA_DIM_KEY {
                canvas.semicircle(disk, color);
            } else {
                canvas.round(shape(-2.5, -0.75, 5.0, 1.5), s(0.75), color);
            }
            canvas.outline(disk, s(4.75), s(1.35), color);
            for (left, top, width, height) in [
                (-0.75, -9.0, 1.5, 2.5),
                (-0.75, 6.5, 1.5, 2.5),
                (-9.0, -0.75, 2.5, 1.5),
                (6.5, -0.75, 2.5, 1.5),
            ] {
                canvas.round(shape(left, top, width, height), s(0.75), color);
            }
            return;
        }
        text.draw(
            canvas,
            row.glyph,
            Face::Glyph,
            color,
            area,
            StringAlignmentCenter,
            0,
        );
    }

    fn draw_row(
        &self,
        canvas: &Canvas,
        text: &mut Text,
        index: usize,
        row: &Row,
        y: f32,
        now: Instant,
    ) {
        let s = |value| self.px(value);
        let theme = &self.theme;
        let motion = self.row_motion.get(&row.key);
        let enabled = motion
            .and_then(|m| m.enabled.as_ref())
            .map_or(f32::from(!row.muted), |t| t.value(now));
        let hover = |part| self.hover_amount((index, part), now);
        let toggle_hover = hover(Part::Toggle);
        if row.toggle {
            let area = rect(s(8.0), y + s(2.0), self.width() as f32 - s(16.0), s(39.0));
            if toggle_hover > 0.0 {
                canvas.round(area, s(6.0), opacity(theme.hover, toggle_hover));
            }
            let x = self.row_content_left();
            if self.show_icons {
                self.draw_row_icon(canvas, text, row, self.icon_rect(y + s(21.5)), theme.fg);
            }
            text.draw(
                canvas,
                &row.title,
                Face::Text,
                theme.fg,
                rect(x, y + s(6.0), self.width() as f32 - s(80.0) - x, s(31.0)),
                StringAlignmentNear,
                0,
            );
            let track = rect(
                self.width() as f32 - s(16.0) - s(40.0),
                y + s(11.0),
                s(40.0),
                s(21.0),
            );
            canvas.pill(track, mix_color(theme.track, theme.accent, enabled));
            let x = track.X + s(3.0 + 19.0 * enabled);
            canvas.ellipse(rect(x, track.Y + s(3.0), s(15.0), s(15.0)), theme.thumb);
            return;
        }
        let arrival = motion
            .and_then(|m| m.arrival.as_ref())
            .map_or(1.0, |t| t.value(now));
        if arrival < 1.0 {
            canvas.round(
                rect(s(2.0), y + s(1.0), self.width() as f32 - s(10.0), s(52.0)),
                s(7.0),
                alpha(theme.accent, (42.0 * (1.0 - arrival)).round() as u32),
            );
        }
        let ink = |color| opacity(color, 0.6 + 0.4 * arrival);
        let content_opacity = MUTED_OPACITY + (1.0 - MUTED_OPACITY) * enabled;
        let icon = self.row_icon_rect(y);
        let selected = motion
            .and_then(|m| m.selected.as_ref())
            .map_or(f32::from(row.default), |t| t.value(now));
        if selected > 0.0 {
            let size = s(8.0 + 6.0 * selected);
            canvas.pill(
                rect(s(5.0), icon.Y + (icon.Height - size) / 2.0, s(3.0), size),
                ink(opacity(theme.accent, selected)),
            );
        }
        if self.show_icons {
            if toggle_hover > 0.0 {
                canvas.round(icon, s(5.0), opacity(theme.hover, toggle_hover));
            }
            let app_icon = row
                .icon_path
                .as_ref()
                .and_then(|path| self.icons.get(path))
                .and_then(Option::as_ref);
            let size = s(22.0);
            let x = (icon.X + (icon.Width - size) / 2.0).round_ties_even();
            let y = (icon.Y + (icon.Height - size) / 2.0).round_ties_even();
            if let Some(app_icon) = app_icon {
                canvas.icon(app_icon, rect(x, y, size, size), content_opacity);
            } else {
                let color = opacity(theme.fg, content_opacity);
                self.draw_row_icon(
                    canvas,
                    text,
                    row,
                    rect(x - s(4.0), y - s(4.0), size + s(8.0), size + s(8.0)),
                    ink(color),
                );
            }
        }
        let title = self.title_rect(y, row);
        let label_hover = if self.show_icons {
            hover(Part::Title)
        } else {
            toggle_hover * 0.6
        };
        let label_color = mix_color(theme.fg, theme.accent, label_hover);
        let color = ink(opacity(label_color, content_opacity));
        text.draw(
            canvas,
            &row.title,
            Face::Text,
            color,
            title,
            StringAlignmentNear,
            0,
        );
        if let Some(level) = row.battery {
            let label_width = text.width(canvas, &row.title, Face::Text).min(title.Width);
            let badge = rect(
                title.X + label_width + s(6.0),
                title.Y + (title.Height - s(18.0)) / 2.0,
                self.battery_width(level),
                s(18.0),
            );
            canvas.round(badge, s(4.0), theme.hover);
            let x = badge.X + s(5.0);
            let y = badge.Y + (badge.Height - s(7.0)) / 2.0;
            let fill_y = y + (s(7.0) - s(3.0)) / 2.0;
            canvas.box_outline(rect(x, y, s(11.0), s(7.0)), s(1.0).max(1.0), theme.sub);
            canvas.fill(rect(x + s(12.0), fill_y, s(2.0), s(3.0)), theme.sub);
            canvas.fill(
                rect(
                    x + s(2.0),
                    fill_y,
                    s(7.0) * f32::from(level) / 100.0,
                    s(3.0),
                ),
                theme.sub,
            );
            let text_x = badge.X + s(22.0);
            text.draw(
                canvas,
                &format!("{level}%"),
                Face::Battery,
                theme.sub,
                rect(
                    text_x,
                    badge.Y,
                    badge.X + badge.Width - s(4.0) - text_x,
                    badge.Height,
                ),
                StringAlignmentNear,
                0,
            );
        }
        let digits = s(10.0) * 3.0;
        let slider = self.slider(y);
        let cy = slider.Y + slider.Height / 2.0;
        let value_bounds = rect(
            self.width() as f32 - s(16.0) - digits,
            cy - s(26.0) / 2.0,
            digits,
            s(26.0),
        );
        if enabled < 1.0 {
            text.draw(
                canvas,
                "—",
                Face::Value,
                ink(opacity(theme.sub, 1.0 - enabled)),
                value_bounds,
                StringAlignmentFar,
                0,
            );
        }
        if enabled > 0.0 {
            text.draw(
                canvas,
                &row.level.to_string(),
                Face::Value,
                ink(opacity(theme.fg, enabled)),
                value_bounds,
                StringAlignmentFar,
                s(10.0) as i32,
            );
        }

        let width = s(4.0).max(2.0);
        let radius = s(10.0);
        let x0 = slider.X + radius;
        let x1 = slider.X + slider.Width - radius;
        let cx = x0 + (x1 - x0) * row.level as f32 / 100.0;
        let fill = ink(mix_color(theme.track, theme.accent, enabled));
        canvas.pill(
            rect(x0 - width / 2.0, cy - width / 2.0, x1 - x0 + width, width),
            ink(theme.track),
        );
        if enabled > 0.0 {
            canvas.pill(
                rect(x0 - width / 2.0, cy - width / 2.0, cx - x0 + width, width),
                ink(opacity(theme.accent, enabled)),
            );
        }
        let outer = radius - 0.5;
        let inner = s(if self.drag == Some(index) {
            5.0
        } else {
            6.0 + hover(Part::Slider)
        });
        let outer_circle = rect(cx - outer, cy - outer, outer * 2.0, outer * 2.0);
        canvas.ellipse(outer_circle, ink(theme.thumb));
        canvas.ellipse_outline(outer_circle, ink(theme.thumb_border));
        canvas.ellipse(rect(cx - inner, cy - inner, inner * 2.0, inner * 2.0), fill);
    }

    fn media_button(&self, y: f32, index: usize) -> windows::Win32::Graphics::GdiPlus::RectF {
        rect(
            self.width() as f32 - self.px((22 + 36 * (3 - index)) as f32),
            y + self.px(10.0),
            self.px(34.0),
            self.px(34.0),
        )
    }

    fn timeline(&self, y: f32) -> windows::Win32::Graphics::GdiPlus::RectF {
        rect(
            self.px(20.0),
            y + self.px(44.0),
            self.width() as f32 - self.px(40.0),
            self.px(14.0),
        )
    }

    fn draw_media_background(&self, canvas: &Canvas, y: f32, has_timeline: bool) {
        let s = |value| self.px(value);
        canvas.round(
            rect(
                s(8.0),
                y,
                self.width() as f32 - s(16.0),
                s(if has_timeline { 59.0 } else { 54.0 }),
            ),
            s(8.0),
            self.theme.media,
        );
    }

    fn draw_media(&self, canvas: &Canvas, text: &mut Text, y: f32, now: Instant) {
        let s = |value| self.px(value);
        let theme = &self.theme;
        let track = self.track.as_ref();
        self.draw_media_background(canvas, y, track.is_some_and(MediaTrack::has_timeline));
        let title = match track {
            Some(track) if !track.title.trim().is_empty() => &track.title,
            Some(_) if self.russian => "Воспроизведение",
            Some(_) => "Media playback",
            None if self.russian => "Нет активного трека",
            None => "Nothing playing",
        };
        let artist = track.map_or("", |track| track.artist.trim());
        let text_width = (self.media_button(y, 0).X - s(28.0)).max(1.0);
        text.draw(
            canvas,
            title,
            Face::Text,
            if track.is_some() { theme.fg } else { theme.sub },
            rect(
                s(20.0),
                y + s(if artist.is_empty() { 17.0 } else { 7.0 }),
                text_width,
                s(18.0),
            ),
            StringAlignmentNear,
            0,
        );
        text.draw(
            canvas,
            artist,
            Face::Text,
            theme.sub,
            rect(s(20.0), y + s(25.0), text_width, s(18.0)),
            StringAlignmentNear,
            0,
        );
        let glyphs = [
            "\u{e892}",
            if track.is_some_and(|track| track.playing) {
                "\u{e769}"
            } else {
                "\u{e768}"
            },
            "\u{e893}",
        ];
        for (index, action) in MEDIA_BUTTONS.iter().enumerate() {
            let button = self.media_button(y, index);
            let enabled = track.is_some_and(|track| track.can_execute(*action));
            let part = Part::Media(*action);
            let hover = self.hover_amount((0, part), now);
            if enabled && hover > 0.0 {
                canvas.round(button, s(6.0), opacity(theme.hover, hover));
            }
            if enabled && self.media_focus == Some(part) {
                canvas.outline(button, s(6.0), s(1.0).max(1.0), theme.accent);
            }
            let color = if !enabled {
                theme.track
            } else if index == 1 {
                theme.accent
            } else {
                theme.fg
            };
            text.draw(
                canvas,
                glyphs[index],
                Face::MediaGlyph,
                color,
                button,
                StringAlignmentCenter,
                0,
            );
        }
    }

    fn draw_timeline(&self, canvas: &Canvas, y: f32, now: Instant) {
        let s = |value| self.px(value);
        let theme = &self.theme;
        if let Some(track) = self.track.as_ref().filter(|track| track.has_timeline()) {
            let area = self.timeline(y);
            let active = if !track.can_seek() {
                0.0
            } else if self.seek.is_some() || self.media_focus == Some(Part::Timeline) {
                1.0
            } else {
                self.hover_amount((0, Part::Timeline), now)
            };
            let center = area.Y + area.Height / 2.0;
            let height = s(2.0 + active).max(1.0);
            let played = self.painted_progress.unwrap_or_default() as f32 / 4.0;
            canvas.pill(
                rect(area.X, center - height / 2.0, area.Width, height),
                alpha(theme.fg, (44.0 + 32.0 * active).round() as u32),
            );
            canvas.pill(
                rect(area.X, center - height / 2.0, played, height),
                if track.can_seek() {
                    theme.accent
                } else {
                    theme.sub
                },
            );
            if active > 0.0 {
                let diameter = s(7.0);
                canvas.ellipse(
                    rect(
                        area.X + played - diameter / 2.0,
                        center - diameter / 2.0,
                        diameter,
                        diameter,
                    ),
                    opacity(theme.accent, active),
                );
            }
        }
    }
}

pub const MEDIA_BUTTONS: [MediaAction; 3] = [
    MediaAction::Previous,
    MediaAction::PlayPause,
    MediaAction::Next,
];
