// SPDX-FileCopyrightText: 2025-2026 Lasse Heitgres & Contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use serde::{Deserialize, Serialize};

fn default_accent_rgb() -> [u8; 3] {
    [200, 169, 126]
}

pub fn yt_thumb_url(video_id: &str) -> String {
    format!("https://i.ytimg.com/vi/{video_id}/hqdefault.jpg")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum YtmRepeatMode {
    #[default]
    Off,
    All,
    One,
}

impl YtmRepeatMode {
    pub fn cycle(self) -> Self {
        match self {
            Self::Off => Self::All,
            Self::All => Self::One,
            Self::One => Self::Off,
        }
    }

    pub fn as_i32(self) -> i32 {
        match self {
            Self::Off => 0,
            Self::All => 1,
            Self::One => 2,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum YtmSearchFilter {
    #[default]
    Songs,
    Playlists,
}

impl YtmSearchFilter {
    pub fn as_i32(self) -> i32 {
        match self {
            Self::Songs => 0,
            Self::Playlists => 1,
        }
    }

    pub fn from_i32(v: i32) -> Self {
        match v {
            1 => Self::Playlists,
            _ => Self::Songs,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct YtmTrack {
    pub id: String,
    pub title: String,
    pub artist: String,
    #[serde(default)]
    pub album: String,
    pub duration: String,
    #[serde(default)]
    pub duration_sec: u32,
    #[serde(default)]
    pub artwork_url: String,
    #[serde(default)]
    pub liked: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct YtmPlaylist {
    pub id: String,
    pub title: String,
    pub subtitle: String,
    #[serde(default)]
    pub track_count: u32,
    #[serde(default)]
    pub artwork_url: String,
    #[serde(default)]
    pub browse_id: String,
    #[serde(default)]
    pub pinned: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct YtmNowPlaying {
    #[serde(default)]
    pub video_id: String,
    pub title: String,
    pub artist: String,
    #[serde(default)]
    pub album: String,
    #[serde(default)]
    pub playlist: String,
    #[serde(default)]
    pub artwork_url: String,
    pub playing: bool,
    #[serde(default)]
    pub elapsed_sec: u32,
    #[serde(default)]
    pub duration_sec: u32,
    #[serde(default)]
    pub liked: bool,
    #[serde(default)]
    pub shuffle: bool,
    #[serde(default)]
    pub repeat_mode: YtmRepeatMode,
    #[serde(default = "default_accent_rgb")]
    pub accent_rgb: [u8; 3],
}

/// Complete YouTube Music state mirrored into `gx470-ui`'s native Media drawer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct YtmSnapshot {
    pub connected: bool,
    pub now_playing: YtmNowPlaying,
    pub playlists: Vec<YtmPlaylist>,
    pub queue: Vec<YtmTrack>,
    pub active_queue_index: usize,
    pub search_results: Vec<YtmTrack>,
    #[serde(default)]
    pub search_playlists: Vec<YtmPlaylist>,
    #[serde(default)]
    pub search_suggestions: Vec<String>,
    #[serde(default)]
    pub search_loading: bool,
    #[serde(default)]
    pub search_filter: YtmSearchFilter,
    #[serde(default)]
    pub recent_searches: Vec<String>,
    #[serde(default)]
    pub recent_tracks: Vec<YtmTrack>,
    #[serde(default)]
    pub source_label: String,
    #[serde(default)]
    pub signed_in: bool,
    #[serde(default)]
    pub account_name: String,
    #[serde(default)]
    pub auth_in_progress: bool,
    #[serde(default)]
    pub auth_status: String,
    #[serde(default)]
    pub has_saved_profile: bool,
}

fn demo_track(
    video_id: &str,
    title: &str,
    artist: &str,
    album: &str,
    duration_sec: u32,
    liked: bool,
) -> YtmTrack {
    YtmTrack {
        id: video_id.to_string(),
        title: title.to_string(),
        artist: artist.to_string(),
        album: album.to_string(),
        duration: YtmSnapshot::format_clock(duration_sec),
        duration_sec,
        artwork_url: yt_thumb_url(video_id),
        liked,
    }
}

impl YtmSnapshot {
    pub fn demo_tracks_for_playlist(id: &str) -> Vec<YtmTrack> {
        match id {
            "overland-mix" => vec![
                demo_track("Z6hL6fkJ1_k", "Awake", "Tycho", "Awake", 284, true),
                demo_track(
                    "q4xKvGjKbYs",
                    "Texas Sun",
                    "Khruangbin & Leon Bridges",
                    "Texas Sun",
                    252,
                    true,
                ),
                demo_track("S0Q4gqBUs7c", "Cirrus", "Bonobo", "The North Borders", 352, false),
                demo_track(
                    "pFptt7Cargc",
                    "Let It Happen",
                    "Tame Impala",
                    "Currents",
                    467,
                    true,
                ),
                demo_track(
                    "wuJIqmha2Hk",
                    "A Moment Apart",
                    "ODESZA",
                    "A Moment Apart",
                    234,
                    false,
                ),
            ],
            "supermix" => vec![
                demo_track(
                    "5NV6Rdv1a3I",
                    "Get Lucky",
                    "Daft Punk",
                    "Random Access Memories",
                    248,
                    true,
                ),
                demo_track("4NRXx6U8ABQ", "Blinding Lights", "The Weeknd", "After Hours", 200, false),
                demo_track("sy1dYFGkPUE", "D.A.N.C.E.", "Justice", "Cross", 242, false),
                demo_track(
                    "Tx9zMFodNtA",
                    "Innerbloom",
                    "RÜFÜS DU SOL",
                    "Bloom",
                    578,
                    true,
                ),
                demo_track("8pB-A5P_6s8", "Tieduprightnow", "Parcels", "Parcels", 250, false),
            ],
            "liked-songs" => vec![
                demo_track(
                    "K8v_DaCcORQ",
                    "Midnight City",
                    "M83",
                    "Hurry Up, We're Dreaming",
                    244,
                    true,
                ),
                demo_track("MV_3Dpw-BRY", "Nightcall", "Kavinsky", "OutRun", 258, true),
                demo_track(
                    "q4xKvGjKbYs",
                    "Texas Sun",
                    "Khruangbin & Leon Bridges",
                    "Texas Sun",
                    252,
                    true,
                ),
                demo_track("8GW6sLrK40k", "Resonance", "HOME", "Odyssey", 212, true),
                demo_track("8A2t_tAjMz8", "Sunset", "The Midnight", "Endless Summer", 276, true),
            ],
            _ => vec![
                demo_track(
                    "K8v_DaCcORQ",
                    "Midnight City",
                    "M83",
                    "Hurry Up, We're Dreaming",
                    244,
                    true,
                ),
                demo_track("MV_3Dpw-BRY", "Nightcall", "Kavinsky", "OutRun", 258, true),
                demo_track(
                    "-DSVDcw6iW8",
                    "A Real Hero",
                    "College & Electric Youth",
                    "Drive OST",
                    267,
                    false,
                ),
                demo_track("8GW6sLrK40k", "Resonance", "HOME", "Odyssey", 212, true),
                demo_track("8A2t_tAjMz8", "Sunset", "The Midnight", "Endless Summer", 276, true),
            ],
        }
    }

    pub fn demo_default() -> Self {
        let queue = Self::demo_tracks_for_playlist("late-night-drive");

        Self {
            connected: false,
            now_playing: YtmNowPlaying {
                video_id: queue[0].id.clone(),
                title: queue[0].title.clone(),
                artist: queue[0].artist.clone(),
                album: queue[0].album.clone(),
                playlist: "Late Night Drive".to_string(),
                artwork_url: queue[0].artwork_url.clone(),
                playing: false,
                elapsed_sec: 82,
                duration_sec: queue[0].duration_sec,
                liked: queue[0].liked,
                shuffle: false,
                repeat_mode: YtmRepeatMode::Off,
                accent_rgb: default_accent_rgb(),
            },
            playlists: vec![
                YtmPlaylist {
                    id: "late-night-drive".to_string(),
                    title: "Late Night Drive".to_string(),
                    subtitle: "Synth & Electronic · 28 tracks".to_string(),
                    track_count: 28,
                    artwork_url: yt_thumb_url("K8v_DaCcORQ"),
                    browse_id: String::new(),
                pinned: false,
                },
                YtmPlaylist {
                    id: "overland-mix".to_string(),
                    title: "Overland Mix".to_string(),
                    subtitle: "Trail & Canyon · 42 tracks".to_string(),
                    track_count: 42,
                    artwork_url: yt_thumb_url("Z6hL6fkJ1_k"),
                    browse_id: String::new(),
                pinned: false,
                },
                YtmPlaylist {
                    id: "supermix".to_string(),
                    title: "Supermix".to_string(),
                    subtitle: "Your Daily Mix · 50 tracks".to_string(),
                    track_count: 50,
                    artwork_url: yt_thumb_url("5NV6Rdv1a3I"),
                    browse_id: String::new(),
                pinned: false,
                },
                YtmPlaylist {
                    id: "liked-songs".to_string(),
                    title: "Liked Songs".to_string(),
                    subtitle: "Auto-synced Library · 140 tracks".to_string(),
                    track_count: 140,
                    artwork_url: yt_thumb_url("MV_3Dpw-BRY"),
                    browse_id: String::new(),
                pinned: false,
                },
            ],
            queue,
            active_queue_index: 0,
            search_results: Vec::new(),
            search_playlists: Vec::new(),
            search_suggestions: Vec::new(),
            search_loading: false,
            search_filter: YtmSearchFilter::Songs,
            recent_searches: Vec::new(),
            recent_tracks: Vec::new(),
            source_label: "YouTube Music Catalog".to_string(),
            signed_in: false,
            account_name: String::new(),
            auth_in_progress: false,
            auth_status: String::new(),
            has_saved_profile: false,
        }
    }

    pub fn format_clock(sec: u32) -> String {
        let m = sec / 60;
        let s = sec % 60;
        format!("{m}:{s:02}")
    }

    /// Collects deduplicated artwork URLs across now-playing, playlists, queue, and search lists.
    pub fn collect_artwork_urls(&self, max_items: usize) -> Vec<String> {
        let mut urls = Vec::new();
        let mut push_unique = |u: &str| {
            let trimmed = u.trim();
            if !trimmed.is_empty() && !urls.iter().any(|existing| existing == trimmed) {
                urls.push(trimmed.to_string());
            }
        };
        push_unique(&self.now_playing.artwork_url);
        for p in &self.playlists {
            push_unique(&p.artwork_url);
        }
        for t in self.queue.iter().take(max_items) {
            push_unique(&t.artwork_url);
        }
        for t in self.search_results.iter().take(max_items) {
            push_unique(&t.artwork_url);
        }
        for p in self.search_playlists.iter().take(max_items) {
            push_unique(&p.artwork_url);
        }
        for t in self.recent_tracks.iter().take(6) {
            push_unique(&t.artwork_url);
        }
        urls
    }

    /// Advances playback clock by 1 second in standalone/offline mode and auto-advances on track end.
    pub fn tick_one_second(&mut self) -> bool {
        if self.connected || !self.now_playing.playing || self.now_playing.duration_sec == 0 {
            return false;
        }
        self.now_playing.elapsed_sec = self.now_playing.elapsed_sec.saturating_add(1);
        if self.now_playing.elapsed_sec >= self.now_playing.duration_sec {
            match self.now_playing.repeat_mode {
                YtmRepeatMode::One => {
                    self.now_playing.elapsed_sec = 0;
                }
                YtmRepeatMode::All => {
                    self.advance_next(true);
                }
                YtmRepeatMode::Off => {
                    if self.active_queue_index + 1 < self.queue.len()
                        || (self.now_playing.shuffle && self.queue.len() > 1)
                    {
                        self.advance_next(true);
                    } else {
                        self.now_playing.elapsed_sec = self.now_playing.duration_sec;
                        self.now_playing.playing = false;
                    }
                }
            }
        }
        true
    }

    /// Updates local state immediately in preview/offline mode when Chromium is not attached.
    pub fn apply_local_command(&mut self, cmd: &YtmCommand) {
        match cmd {
            YtmCommand::PlayPause => {
                self.now_playing.playing = !self.now_playing.playing;
            }
            YtmCommand::SetPlaying { playing } => {
                self.now_playing.playing = *playing;
            }
            YtmCommand::Next => {
                self.advance_next(true);
            }
            YtmCommand::Prev => {
                if !self.queue.is_empty() {
                    let next_idx = if self.now_playing.shuffle && self.queue.len() > 1 {
                        let len = self.queue.len();
                        let step = if len > 2 { 2 } else { 1 };
                        (self.active_queue_index + len - (step % len)) % len
                    } else if self.active_queue_index == 0 {
                        self.queue.len() - 1
                    } else {
                        self.active_queue_index - 1
                    };
                    self.active_queue_index = next_idx;
                    self.select_queue_track(self.active_queue_index, true);
                }
            }
            YtmCommand::Seek { fraction } => {
                let f = f64::from(fraction.clamp(0.0, 1.0));
                self.now_playing.elapsed_sec =
                    (f64::from(self.now_playing.duration_sec) * f).round() as u32;
            }
            YtmCommand::PlayQueueIndex { index } => {
                if *index < self.queue.len() {
                    self.active_queue_index = *index;
                    self.select_queue_track(*index, true);
                }
            }
            YtmCommand::PlayPlaylist { id } => {
                let pl = self
                    .playlists
                    .iter()
                    .chain(self.search_playlists.iter())
                    .find(|p| &p.id == id)
                    .cloned();
                if let Some(pl) = pl {
                    self.now_playing.playlist = pl.title;
                }
                let tracks = Self::demo_tracks_for_playlist(id);
                if !tracks.is_empty() {
                    self.queue = tracks;
                    self.active_queue_index = 0;
                    self.select_queue_track(0, true);
                }
            }
            YtmCommand::Search { query } => {
                let q = query.trim().to_ascii_lowercase();
                if q.is_empty() {
                    self.search_results.clear();
                    self.search_playlists.clear();
                    self.search_suggestions.clear();
                } else {
                    let mut matches: Vec<YtmTrack> = self
                        .queue
                        .iter()
                        .filter(|t| {
                            t.title.to_ascii_lowercase().contains(&q)
                                || t.artist.to_ascii_lowercase().contains(&q)
                                || t.album.to_ascii_lowercase().contains(&q)
                        })
                        .cloned()
                        .collect();
                    if matches.is_empty() {
                        matches.push(YtmTrack {
                            id: format!("search-{q}"),
                            title: query.trim().to_string(),
                            artist: "YouTube Music Catalog (Offline)".to_string(),
                            album: String::new(),
                            duration: "3:45".to_string(),
                            duration_sec: 225,
                            artwork_url: String::new(),
                            liked: false,
                        });
                    }
                    self.search_results = matches;
                }
            }
            YtmCommand::PlayTrack { id } => {
                if let Some(track) = self
                    .search_results
                    .iter()
                    .chain(self.queue.iter())
                    .find(|t| &t.id == id)
                    .cloned()
                {
                    self.apply_play_track_struct(track);
                }
            }
            YtmCommand::PlayVideo {
                video_id,
                title,
                artist,
                album,
                duration_sec,
                artwork_url,
            } => {
                let track = YtmTrack {
                    id: video_id.clone(),
                    title: title.clone(),
                    artist: artist.clone(),
                    album: album.clone(),
                    duration: Self::format_clock(*duration_sec),
                    duration_sec: *duration_sec,
                    artwork_url: artwork_url.clone(),
                    liked: false,
                };
                self.apply_play_track_struct(track);
            }
            YtmCommand::ToggleShuffle => {
                self.now_playing.shuffle = !self.now_playing.shuffle;
            }
            YtmCommand::SetShuffle { enabled } => {
                self.now_playing.shuffle = *enabled;
            }
            YtmCommand::CycleRepeat => {
                self.now_playing.repeat_mode = self.now_playing.repeat_mode.cycle();
            }
            YtmCommand::ToggleLike => {
                let next_liked = !self.now_playing.liked;
                self.now_playing.liked = next_liked;
                let vid = self.now_playing.video_id.clone();
                let title = self.now_playing.title.clone();
                for t in self.queue.iter_mut().chain(self.search_results.iter_mut()) {
                    if (!vid.is_empty() && t.id == vid) || t.title == title {
                        t.liked = next_liked;
                    }
                }
            }
            YtmCommand::SetSearchFilter { filter } => {
                self.search_filter = *filter;
            }
            YtmCommand::StartRadio { .. }
            | YtmCommand::RequestSync
            | YtmCommand::OpenSignIn
            | YtmCommand::SignOut => {}
        }
    }

    fn apply_play_track_struct(&mut self, track: YtmTrack) {
        self.now_playing.video_id = track.id.clone();
        self.now_playing.title = track.title.clone();
        self.now_playing.artist = track.artist.clone();
        self.now_playing.album = track.album.clone();
        if !track.artwork_url.is_empty() {
            self.now_playing.artwork_url = track.artwork_url.clone();
        } else if !track.id.starts_with("search-") {
            self.now_playing.artwork_url = yt_thumb_url(&track.id);
        }
        self.now_playing.duration_sec = track.duration_sec.max(1);
        self.now_playing.elapsed_sec = 0;
        self.now_playing.playing = true;
        self.now_playing.liked = track.liked;

        if let Some(pos) = self.queue.iter().position(|q| q.id == track.id) {
            self.active_queue_index = pos;
        } else {
            self.queue.insert(0, track);
            self.active_queue_index = 0;
        }
    }

    fn advance_next(&mut self, playing: bool) {
        if self.queue.is_empty() {
            return;
        }
        let len = self.queue.len();
        let next_idx = if self.now_playing.shuffle && len > 1 {
            let step = if len > 2 { 2 } else { 1 };
            let candidate = (self.active_queue_index + step) % len;
            if candidate == self.active_queue_index {
                (self.active_queue_index + 1) % len
            } else {
                candidate
            }
        } else {
            (self.active_queue_index + 1) % len
        };
        self.active_queue_index = next_idx;
        self.select_queue_track(next_idx, playing);
    }

    fn select_queue_track(&mut self, idx: usize, playing: bool) {
        if let Some(track) = self.queue.get(idx).cloned() {
            self.now_playing.video_id = track.id;
            self.now_playing.title = track.title;
            self.now_playing.artist = track.artist;
            self.now_playing.album = track.album;
            if !track.artwork_url.is_empty() {
                self.now_playing.artwork_url = track.artwork_url;
            }
            self.now_playing.duration_sec = track.duration_sec;
            self.now_playing.elapsed_sec = 0;
            self.now_playing.playing = playing;
            self.now_playing.liked = track.liked;
        }
    }
}

/// Commands sent from `gx470-ui` to the hidden YouTube Music Chromium tab over `/ws/ytm`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum YtmCommand {
    PlayPause,
    SetPlaying {
        playing: bool,
    },
    Next,
    Prev,
    Seek {
        fraction: f32,
    },
    PlayPlaylist {
        id: String,
    },
    PlayQueueIndex {
        index: usize,
    },
    Search {
        query: String,
    },
    PlayTrack {
        id: String,
    },
    RequestSync,
    ToggleShuffle,
    SetShuffle {
        enabled: bool,
    },
    CycleRepeat,
    ToggleLike,
    StartRadio {
        #[serde(rename = "videoId")]
        video_id: String,
    },
    PlayVideo {
        #[serde(rename = "videoId")]
        video_id: String,
        title: String,
        artist: String,
        #[serde(default)]
        album: String,
        #[serde(rename = "durationSec", default)]
        duration_sec: u32,
        #[serde(rename = "artworkUrl", default)]
        artwork_url: String,
    },
    SetSearchFilter {
        filter: YtmSearchFilter,
    },
    OpenSignIn,
    SignOut,
}

/// Events emitted by the `ytm-bridge` Chromium extension over `/ws/ytm`.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum YtmExtensionEvent {
    #[serde(rename_all = "camelCase")]
    StateSync {
        now_playing: YtmNowPlaying,
        #[serde(default)]
        playlists: Vec<YtmPlaylist>,
        #[serde(default)]
        queue: Vec<YtmTrack>,
        #[serde(default)]
        active_queue_index: usize,
        #[serde(default)]
        search_results: Option<Vec<YtmTrack>>,
        #[serde(default)]
        signed_in: Option<bool>,
        #[serde(default)]
        account_name: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    PlaybackTick {
        now_playing: YtmNowPlaying,
        #[serde(default)]
        playlists: Option<Vec<YtmPlaylist>>,
        #[serde(default)]
        queue: Option<Vec<YtmTrack>>,
        #[serde(default)]
        active_queue_index: Option<usize>,
        #[serde(default)]
        search_results: Option<Vec<YtmTrack>>,
        #[serde(default)]
        signed_in: Option<bool>,
        #[serde(default)]
        account_name: Option<String>,
    },
}
