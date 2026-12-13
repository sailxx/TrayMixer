use std::sync::OnceLock;

use windows::{
    Media::Control::{
        GlobalSystemMediaTransportControlsSession as Session,
        GlobalSystemMediaTransportControlsSessionManager as SessionManager,
        GlobalSystemMediaTransportControlsSessionPlaybackInfo as Playback,
        GlobalSystemMediaTransportControlsSessionPlaybackStatus as Status,
        GlobalSystemMediaTransportControlsSessionTimelineProperties as Timeline,
    },
    Win32::System::SystemInformation::GetSystemTimeAsFileTime,
    core::Result,
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum MediaAction {
    Previous,
    PlayPause,
    Next,
}

#[derive(Clone)]
pub struct MediaTrack {
    session: Session,
    previous: bool,
    next: bool,
    toggle: bool,
    play: bool,
    pause: bool,
    seek: bool,
    pub title: String,
    pub artist: String,
    pub playing: bool,
    pub paused: bool,
    pub start: i64,
    pub end: i64,
    pub reported_position: i64,
    pub position_updated: i64,
    seek_start: i64,
    seek_end: i64,
    rate: f64,
}

impl MediaTrack {
    fn new(
        session: Session,
        playback: Option<Playback>,
        timeline: Option<Timeline>,
        title: String,
        artist: String,
    ) -> Self {
        let controls = playback
            .as_ref()
            .and_then(|playback| playback.Controls().ok());
        let status = playback
            .as_ref()
            .and_then(|playback| playback.PlaybackStatus().ok());
        let mut track = Self {
            session,
            previous: controls
                .as_ref()
                .and_then(|controls| controls.IsPreviousEnabled().ok())
                .unwrap_or_default(),
            next: controls
                .as_ref()
                .and_then(|controls| controls.IsNextEnabled().ok())
                .unwrap_or_default(),
            toggle: controls
                .as_ref()
                .and_then(|controls| controls.IsPlayPauseToggleEnabled().ok())
                .unwrap_or_default(),
            play: controls
                .as_ref()
                .and_then(|controls| controls.IsPlayEnabled().ok())
                .unwrap_or_default(),
            pause: controls
                .as_ref()
                .and_then(|controls| controls.IsPauseEnabled().ok())
                .unwrap_or_default(),
            seek: false,
            title,
            artist,
            playing: status == Some(Status::Playing),
            paused: status == Some(Status::Paused),
            start: 0,
            end: 0,
            reported_position: 0,
            position_updated: 0,
            seek_start: 0,
            seek_end: 0,
            rate: playback
                .as_ref()
                .and_then(|playback| playback.PlaybackRate().ok())
                .and_then(|rate| rate.Value().ok())
                .filter(|rate| rate.is_finite())
                .unwrap_or(1.0),
        };
        if let Some(timeline) = timeline {
            track.start = timeline
                .StartTime()
                .map(|value| value.Duration)
                .unwrap_or_default();
            track.end = timeline
                .EndTime()
                .map(|value| value.Duration)
                .unwrap_or_default();
            track.reported_position = timeline
                .Position()
                .map(|value| value.Duration)
                .unwrap_or_default();
            track.position_updated = timeline
                .LastUpdatedTime()
                .map(|value| value.UniversalTime)
                .unwrap_or_default();
            let min = timeline
                .MinSeekTime()
                .map(|value| value.Duration)
                .unwrap_or_default();
            let max = timeline
                .MaxSeekTime()
                .map(|value| value.Duration)
                .unwrap_or_default();
            (track.seek_start, track.seek_end) = if min == 0 && max == 0 {
                (track.start, track.end)
            } else {
                (track.start.max(min), track.end.min(max))
            };
            track.seek = track.has_timeline()
                && track.seek_end > track.seek_start
                && controls
                    .and_then(|controls| controls.IsPlaybackPositionEnabled().ok())
                    .unwrap_or_default();
        }
        track
    }

    pub fn has_timeline(&self) -> bool {
        self.end > self.start
    }

    pub fn can_seek(&self) -> bool {
        self.seek
    }

    pub fn position(&self) -> i64 {
        let elapsed = if self.position_updated == 0 {
            0
        } else {
            now_ticks().saturating_sub(self.position_updated)
        };
        self.project_position(self.reported_position, elapsed)
    }

    pub fn with_projected_position(&self, position: i64) -> Self {
        let mut track = self.clone();
        track.reported_position = self.project_position(position, 0);
        track.position_updated = now_ticks();
        track
    }

    pub fn project_position(&self, position: i64, elapsed_ticks: i64) -> i64 {
        let advance = if self.playing {
            elapsed_ticks.max(0) as f64 * self.rate
        } else {
            0.0
        };
        ((position as f64 + advance)
            .min(self.end as f64)
            .max(self.start as f64)) as i64
    }

    pub fn same_track(&self, other: &Self) -> bool {
        self.session == other.session && self.title == other.title && self.artist == other.artist
    }

    pub fn same_appearance(&self, other: &Self) -> bool {
        self.title == other.title
            && self.artist == other.artist
            && self.playing == other.playing
            && self.previous == other.previous
            && self.next == other.next
            && self.seek == other.seek
            && self.can_execute(MediaAction::PlayPause) == other.can_execute(MediaAction::PlayPause)
            && self.has_timeline() == other.has_timeline()
    }

    pub fn clamp_seek(&self, ticks: i64) -> i64 {
        ticks.min(self.seek_end).max(self.seek_start)
    }

    pub fn seek(&self, ticks: i64) -> Result<bool> {
        if !self.can_seek() {
            return Ok(false);
        }
        self.session
            .TryChangePlaybackPositionAsync(self.clamp_seek(ticks))?
            .join()
    }

    pub fn can_execute(&self, action: MediaAction) -> bool {
        match action {
            MediaAction::Previous => self.previous,
            MediaAction::Next => self.next,
            MediaAction::PlayPause => {
                self.toggle || if self.playing { self.pause } else { self.play }
            }
        }
    }

    pub fn execute(&self, action: MediaAction) -> Result<bool> {
        if !self.can_execute(action) {
            return Ok(false);
        }
        match action {
            MediaAction::Previous => self.session.TrySkipPreviousAsync(),
            MediaAction::Next => self.session.TrySkipNextAsync(),
            MediaAction::PlayPause if self.toggle => self.session.TryTogglePlayPauseAsync(),
            MediaAction::PlayPause if self.playing => self.session.TryPauseAsync(),
            MediaAction::PlayPause => self.session.TryPlayAsync(),
        }?
        .join()
    }

    pub fn set_playing(&self, playing: bool) -> Result<bool> {
        if playing == self.playing {
            return Ok(true);
        }
        if playing && self.play {
            return self.session.TryPlayAsync()?.join();
        }
        if !playing && self.pause {
            return self.session.TryPauseAsync()?.join();
        }
        if self.toggle {
            return self.execute(MediaAction::PlayPause);
        }
        Ok(false)
    }
}

fn now_ticks() -> i64 {
    let file_time = unsafe { GetSystemTimeAsFileTime() };
    (i64::from(file_time.dwHighDateTime) << 32) | i64::from(file_time.dwLowDateTime)
}

#[derive(Default)]
pub struct WindowsMedia;

impl WindowsMedia {
    pub fn new() -> Self {
        Self
    }

    /// Performs WinRT calls that can wait for another process. Use a worker initialized for COM.
    pub fn read(&self, prefer_playing: bool) -> Result<Option<MediaTrack>> {
        // The manager is an agile WinRT object. Retry a failed initial request on the next read.
        static MANAGER: OnceLock<SessionManager> = OnceLock::new();
        let manager = match MANAGER.get() {
            Some(manager) => manager,
            None => {
                let requested = SessionManager::RequestAsync()?.join()?;
                MANAGER.get_or_init(|| requested)
            }
        };
        let mut session = manager.GetCurrentSession().ok().filter(is_supported);
        if session.is_none() || (prefer_playing && !session.as_ref().is_some_and(is_playing)) {
            for candidate in manager.GetSessions()? {
                if !is_supported(&candidate) {
                    continue;
                }
                if is_playing(&candidate) {
                    session = Some(candidate);
                    break;
                }
                if session.is_none() {
                    session = Some(candidate);
                }
            }
        }
        let Some(session) = session else {
            return Ok(None);
        };
        let properties = session
            .TryGetMediaPropertiesAsync()
            .and_then(|operation| operation.join())
            .ok();
        let title = properties
            .as_ref()
            .and_then(|properties| properties.Title().ok())
            .unwrap_or_default();
        let artist = properties
            .as_ref()
            .and_then(|properties| properties.Artist().ok())
            .unwrap_or_default();
        let timeline = session.GetTimelineProperties().ok();
        let playback = session.GetPlaybackInfo().ok();
        Ok(Some(MediaTrack::new(
            session,
            playback,
            timeline,
            title.to_string_lossy(),
            artist.to_string_lossy(),
        )))
    }
}

fn is_playing(session: &Session) -> bool {
    session
        .GetPlaybackInfo()
        .and_then(|playback| playback.PlaybackStatus())
        .ok()
        == Some(Status::Playing)
}

fn is_supported(session: &Session) -> bool {
    session.SourceAppUserModelId().is_ok_and(|source| {
        let source = source.to_string_lossy().to_ascii_lowercase();
        !source.starts_with("msteams_")
            && !matches!(
                source.as_str(),
                "com.squirrel.teams.teams" | "teams.exe" | "ms-teams.exe"
            )
            && !source.ends_with("._crx_ompifgpmddndfeacglnodjjndh")
    })
}
