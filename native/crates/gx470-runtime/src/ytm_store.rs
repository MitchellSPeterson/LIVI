//! Persistent local YouTube Music library store (likes, pinned playlists,
//! recently played tracks, and recent searches).

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::ytm::{YtmPlaylist, YtmSnapshot, YtmTrack};

const MAX_LIKED_TRACKS: usize = 200;
const MAX_PINNED_PLAYLISTS: usize = 32;
const MAX_RECENT_TRACKS: usize = 20;
const MAX_RECENT_SEARCHES: usize = 10;

fn default_version() -> u32 {
    1
}

/// Default on-disk library path under `~/.local/share/gx470/ytm_library.json`.
pub fn default_ytm_store_path() -> PathBuf {
    let base = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join(".local/share/gx470/ytm_library.json")
}

/// Serializable payload of user-saved YouTube Music library data.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct YtmLibraryData {
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default)]
    pub liked_tracks: Vec<YtmTrack>,
    #[serde(default)]
    pub pinned_playlists: Vec<YtmPlaylist>,
    #[serde(default)]
    pub recent_tracks: Vec<YtmTrack>,
    #[serde(default)]
    pub recent_searches: Vec<String>,
}

impl Default for YtmLibraryData {
    fn default() -> Self {
        Self {
            version: default_version(),
            liked_tracks: Vec::new(),
            pinned_playlists: Vec::new(),
            recent_tracks: Vec::new(),
            recent_searches: Vec::new(),
        }
    }
}

/// Persistent local store backing liked tracks, pinned playlists, recent tracks,
/// and recent search queries.
#[derive(Debug, Clone)]
pub struct YtmLibraryStore {
    path: PathBuf,
    data: YtmLibraryData,
}

impl YtmLibraryStore {
    /// Creates an in-memory store with seeded demo defaults and no backing file.
    pub fn seeded_default() -> Self {
        Self::seeded_with_path(PathBuf::new())
    }

    fn seeded_with_path(path: PathBuf) -> Self {
        let demo = YtmSnapshot::demo_default();
        let mut liked_tracks: Vec<YtmTrack> =
            demo.queue.iter().filter(|t| t.liked).cloned().collect();
        if liked_tracks.is_empty() {
            if let Some(mut first) = demo.queue.first().cloned() {
                first.liked = true;
                liked_tracks.push(first);
            }
        }
        let pinned_playlists = demo
            .playlists
            .iter()
            .filter(|p| p.id != "liked-songs")
            .take(2)
            .cloned()
            .map(|mut p| {
                p.pinned = true;
                p
            })
            .collect();
        let recent_tracks = demo.queue.iter().skip(1).take(4).cloned().collect();
        let recent_searches = vec![
            "Khruangbin".to_string(),
            "Late Night Drive".to_string(),
            "Nils Frahm".to_string(),
            "Tycho".to_string(),
        ];

        Self {
            path,
            data: YtmLibraryData {
                version: default_version(),
                liked_tracks,
                pinned_playlists,
                recent_tracks,
                recent_searches,
            },
        }
    }

    /// Loads library data from `path` if present and valid, or falls back to seeded defaults.
    pub fn load_or_default(path: &Path) -> Self {
        if let Ok(bytes) = std::fs::read(path) {
            if let Ok(mut parsed) = serde_json::from_slice::<YtmLibraryData>(&bytes) {
                for playlist in &mut parsed.pinned_playlists {
                    playlist.pinned = true;
                }
                for track in &mut parsed.liked_tracks {
                    track.liked = true;
                }
                return Self {
                    path: path.to_path_buf(),
                    data: parsed,
                };
            }
        }
        Self::seeded_with_path(path.to_path_buf())
    }

    /// Atomically persists the library JSON to `self.path`.
    pub fn save(&self) -> std::io::Result<()> {
        if self.path.as_os_str().is_empty() {
            return Ok(());
        }
        if let Some(parent) = self.path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let payload = serde_json::to_vec_pretty(&self.data)
            .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
        let mut tmp_os = self.path.as_os_str().to_os_string();
        tmp_os.push(".tmp");
        let tmp_path = PathBuf::from(tmp_os);
        std::fs::write(&tmp_path, payload)?;
        std::fs::rename(&tmp_path, &self.path)?;
        Ok(())
    }

    /// Returns an immutable reference to the underlying serializable library payload.
    pub fn data(&self) -> &YtmLibraryData {
        &self.data
    }

    /// Returns the stored path on disk.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Returns locally liked tracks (newest first).
    pub fn liked_tracks(&self) -> &[YtmTrack] {
        &self.data.liked_tracks
    }

    /// Returns recently played tracks (most recent first).
    pub fn recent_tracks(&self) -> &[YtmTrack] {
        &self.data.recent_tracks
    }

    /// Returns recent search strings (most recent first).
    pub fn recent_searches(&self) -> &[String] {
        &self.data.recent_searches
    }

    /// Returns whether `track_id` is currently saved in `liked_tracks`.
    pub fn is_liked(&self, track_id: &str) -> bool {
        !track_id.is_empty() && self.data.liked_tracks.iter().any(|t| t.id == track_id)
    }

    /// Likes or unlikes a track and persists the change.
    pub fn set_liked(&mut self, track: &YtmTrack, liked: bool) {
        if track.id.trim().is_empty() {
            return;
        }
        self.data.liked_tracks.retain(|t| t.id != track.id);
        if liked {
            let mut copy = track.clone();
            copy.liked = true;
            self.data.liked_tracks.insert(0, copy);
            self.data.liked_tracks.truncate(MAX_LIKED_TRACKS);
        }
        for recent in &mut self.data.recent_tracks {
            if recent.id == track.id {
                recent.liked = liked;
            }
        }
        let _ = self.save();
    }

    /// Returns whether a playlist matching `id` or non-empty `browse_id` is pinned.
    pub fn is_pinned(&self, id: &str, browse_id: &str) -> bool {
        self.data.pinned_playlists.iter().any(|p| {
            (!id.is_empty() && p.id == id)
                || (!browse_id.is_empty() && p.browse_id == browse_id)
        })
    }

    /// Pins or unpins a playlist, persisting the updated list. Returns the new pinned state.
    pub fn toggle_pin_playlist(&mut self, mut playlist: YtmPlaylist) -> bool {
        if playlist.id == "liked-songs" {
            return true;
        }
        if self.is_pinned(&playlist.id, &playlist.browse_id) {
            self.data.pinned_playlists.retain(|p| {
                !((!playlist.id.is_empty() && p.id == playlist.id)
                    || (!playlist.browse_id.is_empty() && p.browse_id == playlist.browse_id))
            });
            let _ = self.save();
            return false;
        }
        playlist.pinned = true;
        self.data.pinned_playlists.insert(0, playlist);
        self.data.pinned_playlists.truncate(MAX_PINNED_PLAYLISTS);
        let _ = self.save();
        true
    }

    /// Records a track into `recent_tracks` (deduplicated, newest first) and persists it.
    pub fn record_recent_track(&mut self, mut track: YtmTrack) {
        if track.id.trim().is_empty() || track.title.trim().is_empty() {
            return;
        }
        self.data.recent_tracks.retain(|t| t.id != track.id);
        track.liked = self.is_liked(&track.id);
        self.data.recent_tracks.insert(0, track);
        self.data.recent_tracks.truncate(MAX_RECENT_TRACKS);
        let _ = self.save();
    }

    /// Records a search query (minimum 2 trimmed characters) and persists it.
    pub fn record_recent_search(&mut self, query: &str) {
        let trimmed = query.trim();
        if trimmed.chars().count() < 2 {
            return;
        }
        self.data
            .recent_searches
            .retain(|s| !s.eq_ignore_ascii_case(trimmed));
        self.data.recent_searches.insert(0, trimmed.to_string());
        self.data.recent_searches.truncate(MAX_RECENT_SEARCHES);
        let _ = self.save();
    }

    /// Merges Liked Songs, pinned playlists, and remote/demo catalog playlists without duplicates.
    pub fn merged_playlists(&self, extra_playlists: &[YtmPlaylist]) -> Vec<YtmPlaylist> {
        let mut merged = Vec::new();
        let mut seen_ids = HashSet::new();
        let mut seen_browse = HashSet::new();

        let liked_count = self.data.liked_tracks.len() as u32;
        let liked_cover = self
            .data
            .liked_tracks
            .first()
            .map(|t| t.artwork_url.clone())
            .unwrap_or_default();
        merged.push(YtmPlaylist {
            id: "liked-songs".to_string(),
            title: "Liked Songs".to_string(),
            subtitle: format!(
                "{} {} • Saved on Headunit",
                liked_count,
                if liked_count == 1 { "track" } else { "tracks" }
            ),
            track_count: liked_count,
            artwork_url: liked_cover,
            browse_id: "LM".to_string(),
            pinned: true,
        });
        seen_ids.insert("liked-songs".to_string());
        seen_browse.insert("LM".to_string());

        let mut push_unique = |mut p: YtmPlaylist, pinned: bool| {
            if !p.id.is_empty() && seen_ids.contains(&p.id) {
                return;
            }
            if !p.browse_id.is_empty() && seen_browse.contains(&p.browse_id) {
                return;
            }
            if p.title.eq_ignore_ascii_case("liked songs") {
                return;
            }
            if !p.id.is_empty() {
                seen_ids.insert(p.id.clone());
            }
            if !p.browse_id.is_empty() {
                seen_browse.insert(p.browse_id.clone());
            }
            p.pinned = pinned;
            merged.push(p);
        };

        for p in &self.data.pinned_playlists {
            push_unique(p.clone(), true);
        }
        for p in extra_playlists {
            let pinned = self.is_pinned(&p.id, &p.browse_id);
            push_unique(p.clone(), pinned);
        }
        merged
    }

    /// Searches locally persisted liked tracks, recent tracks, and pinned playlists.
    pub fn search_local(&self, query: &str) -> (Vec<YtmTrack>, Vec<YtmPlaylist>) {
        let needle = query.trim().to_ascii_lowercase();
        if needle.is_empty() {
            return (Vec::new(), Vec::new());
        }

        let mut tracks = Vec::new();
        let mut seen_track_ids = HashSet::new();
        for track in self
            .data
            .liked_tracks
            .iter()
            .chain(self.data.recent_tracks.iter())
        {
            if seen_track_ids.contains(&track.id) {
                continue;
            }
            let hay = format!("{} {} {}", track.title, track.artist, track.album).to_ascii_lowercase();
            if hay.contains(&needle) {
                seen_track_ids.insert(track.id.clone());
                let mut t = track.clone();
                t.liked = self.is_liked(&t.id);
                tracks.push(t);
            }
        }

        let mut playlists = Vec::new();
        let mut seen_playlist_ids = HashSet::new();
        for playlist in &self.data.pinned_playlists {
            if seen_playlist_ids.contains(&playlist.id) {
                continue;
            }
            let hay = format!("{} {}", playlist.title, playlist.subtitle).to_ascii_lowercase();
            if hay.contains(&needle) {
                seen_playlist_ids.insert(playlist.id.clone());
                let mut p = playlist.clone();
                p.pinned = true;
                playlists.push(p);
            }
        }

        (tracks, playlists)
    }

    /// Stamps local like flags, pinned flags, recents, and searches onto `snap`.
    pub fn apply_to_snapshot(&self, snap: &mut YtmSnapshot, base_playlists: &[YtmPlaylist]) {
        if !snap.now_playing.video_id.is_empty() {
            snap.now_playing.liked = self.is_liked(&snap.now_playing.video_id);
        }
        for t in &mut snap.queue {
            t.liked = self.is_liked(&t.id);
        }
        for t in &mut snap.search_results {
            t.liked = self.is_liked(&t.id);
        }
        for p in &mut snap.search_playlists {
            p.pinned = self.is_pinned(&p.id, &p.browse_id);
        }
        snap.playlists = self.merged_playlists(base_playlists);
        snap.recent_tracks = self
            .data
            .recent_tracks
            .iter()
            .cloned()
            .map(|mut t| {
                t.liked = self.is_liked(&t.id);
                t
            })
            .collect();
        snap.recent_searches = self.data.recent_searches.clone();
    }
}
