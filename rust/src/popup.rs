use std::collections::BTreeMap;

use windows::{
    Win32::{
        Foundation::{HWND, RECT},
        Graphics::{
            Gdi::HDC,
            GdiPlus::{StringAlignmentCenter, StringAlignmentFar, StringAlignmentNear},
        },
    },
    core::Result,
};

use crate::{
    media::{MediaAction, MediaTrack},
    paint::{
        self, ACRYLIC, Canvas, FROSTED, Face, Icon, Surface, Text, Theme, alpha, contains, rect,
    },
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Part {
    Icon,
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

pub struct Popup {
    dpi: u32,
    backdrop: u32,
    frosted_transparency: bool,
    theme: Theme,
    text: Option<Text>,
    surface: Option<Surface>,
    icons: BTreeMap<String, Option<Icon>>,
    pub entries: Vec<Entry>,
    pub scroll: i32,
    pub hover: Option<(usize, Part)>,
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
            icons: BTreeMap::new(),
            entries: Vec::new(),
            scroll: 0,
            hover: None,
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
        self.theme.apply(window, backdrop, frosted_transparency);
    }

    fn px(&self, value: f32) -> f32 {
        paint::s(value, self.dpi)
    }

    pub fn width(&self) -> i32 {
        self.px(360.0) as i32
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
                        .then_some((index, Part::Icon));
                }
                if row.can_mute && contains(self.icon_rect(top), x, y) {
                    return Some((index, Part::Icon));
                }
                if row.can_default
                    && !row.default
                    && contains(self.title_rect(top, row.battery), x, y)
                {
                    return Some((index, Part::Title));
                }
                let mut area = self.slider(top);
                area.Y -= self.px(4.0);
                area.Height += 2.0 * self.px(4.0);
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

    pub fn width_scrollbar(&self) -> i32 {
        self.px(8.0) as i32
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

    pub fn replace_entries(&mut self, entries: Vec<Entry>) {
        if self.icons.len() < 256 {
            for entry in &entries {
                if let Entry::Row(Row {
                    icon_path: Some(path),
                    ..
                }) = entry
                {
                    self.icons
                        .entry(path.clone())
                        .or_insert_with(|| Icon::extract(path));
                }
            }
        }
        self.entries = entries;
    }

    pub fn paint(
        &mut self,
        hdc: HDC,
        width: i32,
        height: i32,
        opaque: bool,
        wallpaper: Option<&crate::frosted::FrostedImage>,
        dirty: Option<RECT>,
    ) -> Result<()> {
        if width <= 0 || height <= 0 {
            return Ok(());
        }
        let cached = self
            .surface
            .as_ref()
            .is_some_and(|cached| cached.width == width && cached.height == height);
        if !cached {
            self.surface = Some(Surface::new(width, height)?);
        }
        let surface = self.surface.take().unwrap();
        let background = match self.backdrop {
            _ if opaque => self.theme.base(self.backdrop),
            FROSTED => self.theme.base(FROSTED),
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
        let media_top = self.px(6.0) - self.scroll as f32;
        if timeline_only {
            let canvas = surface.restore_region(timeline, &self.timeline_background);
            self.draw_timeline(&canvas, media_top);
            surface.blit(hdc);
            self.surface = Some(surface);
            return Ok(());
        }
        let canvas = surface.canvas(background);
        if let Some(image) = wallpaper {
            canvas.wallpaper(
                image,
                rect(0.0, 0.0, width as f32, height as f32),
                0x26000000,
            );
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
                    Entry::Media => self.draw_media(&canvas, &mut text, y),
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
                    Entry::Row(row) => self.draw_row(&canvas, &mut text, index, row, y),
                }
            }
            y += item_height;
        }
        self.text = Some(text);
        let content = self.content_height();
        if content > height {
            let thumb = (height * height / content)
                .max(self.px(16.0) as i32)
                .min(height);
            let top = (height - thumb) * self.scroll / (content - height);
            canvas.fill(
                rect(
                    width as f32 - self.px(5.0),
                    top as f32,
                    self.px(3.0),
                    thumb as f32,
                ),
                self.theme.sub,
            );
        }
        self.timeline_background_rect = visible_timeline.then_some(timeline);
        if visible_timeline {
            surface.copy_region(timeline, &mut self.timeline_background);
            self.draw_timeline(&canvas, media_top);
        }
        surface.blit(hdc);
        self.surface = Some(surface);
        Ok(())
    }

    fn icon_rect(&self, y: f32) -> windows::Win32::Graphics::GdiPlus::RectF {
        rect(
            self.px(10.0),
            y + self.px(25.5) - self.px(16.0),
            self.px(32.0),
            self.px(32.0),
        )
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

    fn title_rect(&self, y: f32, battery: Option<u8>) -> windows::Win32::Graphics::GdiPlus::RectF {
        let space = battery.map_or(0.0, |level| self.battery_width(level) + self.px(6.0));
        rect(
            self.px(50.0),
            y + self.px(5.0),
            self.width() as f32 - self.px(16.0) - self.px(50.0) - space,
            self.px(20.0),
        )
    }

    fn slider(&self, y: f32) -> windows::Win32::Graphics::GdiPlus::RectF {
        rect(
            self.px(40.0),
            y + self.px(25.0),
            self.width() as f32 - self.px(58.0) - self.px(40.0),
            self.px(22.0),
        )
    }

    fn draw_row(&self, canvas: &Canvas, text: &mut Text, index: usize, row: &Row, y: f32) {
        let s = |value| self.px(value);
        let theme = &self.theme;
        if row.toggle {
            let area = rect(s(8.0), y + s(2.0), self.width() as f32 - s(16.0), s(39.0));
            if self.hover == Some((index, Part::Icon)) {
                canvas.round(area, s(6.0), theme.hover);
            }
            text.draw(
                canvas,
                row.glyph,
                Face::Glyph,
                theme.fg,
                rect(s(14.0), y + s(4.0), s(24.0), s(35.0)),
                StringAlignmentCenter,
                0,
            );
            text.draw(
                canvas,
                &row.title,
                Face::Text,
                theme.fg,
                rect(s(50.0), y + s(6.0), self.width() as f32 - s(130.0), s(31.0)),
                StringAlignmentNear,
                0,
            );
            let track = rect(self.width() as f32 - s(57.0), y + s(11.0), s(40.0), s(21.0));
            canvas.pill(track, if row.muted { theme.track } else { theme.accent });
            let x = track.X + if row.muted { s(3.0) } else { s(22.0) };
            canvas.ellipse(rect(x, track.Y + s(3.0), s(15.0), s(15.0)), theme.thumb);
            return;
        }
        let icon = self.icon_rect(y);
        if row.default {
            canvas.pill(
                rect(s(4.0), icon.Y + icon.Height / 2.0 - s(7.0), s(3.0), s(14.0)),
                theme.accent,
            );
        }
        if self.hover == Some((index, Part::Icon)) {
            canvas.round(icon, s(5.0), theme.hover);
        }
        let size = s(20.0);
        let i = rect(
            (icon.X + (icon.Width - size) / 2.0).round_ties_even(),
            (icon.Y + (icon.Height - size) / 2.0).round_ties_even(),
            size,
            size,
        );
        if let Some(app_icon) = row
            .icon_path
            .as_ref()
            .and_then(|path| self.icons.get(path))
            .and_then(Option::as_ref)
        {
            canvas.icon(app_icon, i, row.muted);
        } else {
            text.draw(
                canvas,
                row.glyph,
                Face::Glyph,
                if row.muted {
                    alpha(theme.fg, 90)
                } else {
                    theme.fg
                },
                rect(i.X - s(4.0), i.Y - s(4.0), size + s(8.0), size + s(8.0)),
                StringAlignmentCenter,
                0,
            );
        }
        if row.muted {
            let badge = rect(i.X + size - s(8.0), i.Y + size - s(8.0), s(13.0), s(13.0));
            canvas.ellipse(badge, theme.badge);
            text.draw(
                canvas,
                "\u{e74f}",
                Face::Badge,
                theme.fg,
                badge,
                StringAlignmentCenter,
                0,
            );
        }
        let title = self.title_rect(y, row.battery);
        let color = if self.hover == Some((index, Part::Title)) {
            theme.accent
        } else {
            theme.fg
        };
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
        let number = if row.muted {
            "—".into()
        } else {
            row.level.to_string()
        };
        let digits = s(10.0) * 3.0;
        text.draw(
            canvas,
            &number,
            Face::Value,
            if row.muted { theme.sub } else { theme.fg },
            rect(
                self.width() as f32 - s(16.0) - digits,
                y + s(21.0),
                digits,
                s(26.0),
            ),
            StringAlignmentFar,
            if row.muted { 0 } else { s(10.0) as i32 },
        );

        let slider = self.slider(y);
        let width = s(4.0).max(2.0);
        let radius = s(10.0);
        let x0 = slider.X + radius;
        let x1 = slider.X + slider.Width - radius;
        let cy = slider.Y + slider.Height / 2.0;
        let cx = x0 + (x1 - x0) * row.level as f32 / 100.0;
        let fill = if row.muted { theme.track } else { theme.accent };
        canvas.pill(
            rect(x0 - width / 2.0, cy - width / 2.0, x1 - x0 + width, width),
            theme.track,
        );
        canvas.pill(
            rect(x0 - width / 2.0, cy - width / 2.0, cx - x0 + width, width),
            fill,
        );
        let outer = radius - 0.5;
        let inner = s(if self.drag == Some(index) {
            5.0
        } else if self.hover == Some((index, Part::Slider)) {
            7.0
        } else {
            6.0
        });
        let outer_circle = rect(cx - outer, cy - outer, outer * 2.0, outer * 2.0);
        canvas.ellipse(outer_circle, theme.thumb);
        canvas.ellipse_outline(outer_circle, theme.thumb_border);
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

    fn draw_media(&self, canvas: &Canvas, text: &mut Text, y: f32) {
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
            if enabled && self.hover == Some((0, part)) {
                canvas.round(button, s(6.0), theme.hover);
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

    fn draw_timeline(&self, canvas: &Canvas, y: f32) {
        let s = |value| self.px(value);
        let theme = &self.theme;
        if let Some(track) = self.track.as_ref().filter(|track| track.has_timeline()) {
            let area = self.timeline(y);
            let active = track.can_seek()
                && (self.seek.is_some()
                    || self.hover == Some((0, Part::Timeline))
                    || self.media_focus == Some(Part::Timeline));
            let center = area.Y + area.Height / 2.0;
            let height = s(if active { 3.0 } else { 2.0 }).max(1.0);
            let played = self.painted_progress.unwrap_or_default() as f32 / 4.0;
            canvas.pill(
                rect(area.X, center - height / 2.0, area.Width, height),
                alpha(theme.fg, if active { 76 } else { 44 }),
            );
            canvas.pill(
                rect(area.X, center - height / 2.0, played, height),
                if track.can_seek() {
                    theme.accent
                } else {
                    theme.sub
                },
            );
            if active {
                let diameter = s(7.0);
                canvas.ellipse(
                    rect(
                        area.X + played - diameter / 2.0,
                        center - diameter / 2.0,
                        diameter,
                        diameter,
                    ),
                    theme.accent,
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
