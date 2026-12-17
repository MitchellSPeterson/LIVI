//! Navidrome / Subsonic catalog & stream client plus optional standalone local
//! audio playback (`mpv` / `ffplay`) when Chromium YTM is not driving audio.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};

use serde_json::Value;
use tracing::{debug, warn};

use crate::ytm::{YtmPlaylist, YtmSnapshot, YtmTrack};

pub const SUBSONIC_ID_PREFIX: &str = "subsonic:";

/// Returns whether `id` belongs to a Navidrome / Subsonic item.
pub fn is_subsonic_id(id: &str) -> bool {
    id.starts_with(SUBSONIC_ID_PREFIX)
}

/// Strips the `"subsonic:"` prefix if present.
pub fn strip_subsonic_id(id: &str) -> &str {
    id.strip_prefix(SUBSONIC_ID_PREFIX).unwrap_or(id)
}

fn env_truthy(name: &str) -> bool {
    std::env::var(name)
        .map(|v| {
            let trimmed = v.trim();
            trimmed == "1" || trimmed.eq_ignore_ascii_case("true")
        })
        .unwrap_or(false)
}

fn offline_mode() -> bool {
    env_truthy("GX470_YTM_OFFLINE")
}

/// Percent-encodes a query parameter component without external dependencies.
pub fn encode_query_component(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for &b in raw.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => {
                out.push('%');
                out.push_str(&format!("{b:02X}"));
            }
        }
    }
    out
}

/// Connection configuration for a Navidrome / Subsonic server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NavidromeConfig {
    pub base_url: String,
    pub user: String,
    pub pass: String,
    pub client: String,
    pub api_version: String,
}

impl NavidromeConfig {
    /// Constructs a config directly (strips trailing `/` on `base_url`).
    pub fn new(
        base_url: impl Into<String>,
        user: impl Into<String>,
        pass: impl Into<String>,
    ) -> Self {
        Self {
            base_url: base_url.into().trim().trim_end_matches('/').to_string(),
            user: user.into().trim().to_string(),
            pass: pass.into(),
            client: "gx470".to_string(),
            api_version: "1.16.1".to_string(),
        }
    }

    /// Reads `GX470_NAVIDROME_URL`, `GX470_NAVIDROME_USER`, and `GX470_NAVIDROME_PASS`.
    pub fn from_env() -> Option<Self> {
        let base_url = std::env::var("GX470_NAVIDROME_URL").ok()?;
        let base_url = base_url.trim().trim_end_matches('/').to_string();
        if base_url.is_empty() {
            return None;
        }
        let user = std::env::var("GX470_NAVIDROME_USER")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "admin".to_string());
        let pass = std::env::var("GX470_NAVIDROME_PASS").unwrap_or_default();
        Some(Self::new(base_url, user, pass))
    }

    fn build_url(&self, endpoint: &str, params: &[(&str, &str)], include_json: bool) -> String {
        let mut query = Vec::with_capacity(params.len() + 5);
        for (k, v) in params {
            query.push(format!("{k}={}", encode_query_component(v)));
        }
        query.push(format!("u={}", encode_query_component(&self.user)));
        if !self.pass.is_empty() {
            query.push(format!("p={}", encode_query_component(&self.pass)));
        }
        query.push(format!("v={}", encode_query_component(&self.api_version)));
        query.push(format!("c={}", encode_query_component(&self.client)));
        if include_json {
            query.push("f=json".to_string());
        }
        format!("{}/rest/{}?{}", self.base_url, endpoint, query.join("&"))
    }

    /// Builds `/rest/stream.view` URL for direct audio streaming.
    pub fn stream_url(&self, song_id: &str) -> String {
        let raw_id = strip_subsonic_id(song_id);
        self.build_url("stream.view", &[("id", raw_id)], false)
    }

    /// Builds `/rest/getCoverArt.view` URL for a cover art ID.
    pub fn cover_art_url(&self, cover_id: &str) -> String {
        let raw_id = strip_subsonic_id(cover_id);
        self.build_url("getCoverArt.view", &[("id", raw_id), ("size", "512")], false)
    }
}

fn json_id_string(val: Option<&Value>) -> String {
    match val {
        Some(Value::String(s)) => s.trim().to_string(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

fn subsonic_ok(root: &Value) -> Option<&Value> {
    let resp = root.get("subsonic-response")?;
    if resp
        .get("status")
        .and_then(Value::as_str)
        .is_some_and(|s| s.eq_ignore_ascii_case("failed"))
    {
        return None;
    }
    Some(resp)
}

fn parse_subsonic_song_list(items: &[Value], cfg: &NavidromeConfig) -> Vec<YtmTrack> {
    let mut tracks = Vec::new();
    for item in items {
        let raw_id = json_id_string(item.get("id"));
        let title = item
            .get("title")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default()
            .to_string();
        if raw_id.is_empty() || title.is_empty() {
            continue;
        }
        let artist = item
            .get("artist")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Unknown Artist")
            .to_string();
        let album = item
            .get("album")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default()
            .to_string();
        let duration_sec = item
            .get("duration")
            .and_then(Value::as_u64)
            .unwrap_or(0)
            .min(u32::MAX as u64) as u32;
        let cover_id = json_id_string(item.get("coverArt"));
        let artwork_url = if cover_id.is_empty() {
            String::new()
        } else {
            cfg.cover_art_url(&cover_id)
        };
        tracks.push(YtmTrack {
            id: format!("{SUBSONIC_ID_PREFIX}{raw_id}"),
            title,
            artist,
            album,
            duration: YtmSnapshot::format_clock(duration_sec),
            duration_sec,
            artwork_url,
            liked: item.get("starred").is_some(),
        });
    }
    tracks
}

/// Parses `/rest/search3.view?f=json` output into `YtmTrack` items.
pub fn parse_subsonic_search(json_bytes: &[u8], cfg: &NavidromeConfig) -> Vec<YtmTrack> {
    let Ok(root) = serde_json::from_slice::<Value>(json_bytes) else {
        return Vec::new();
    };
    let Some(resp) = subsonic_ok(&root) else {
        return Vec::new();
    };
    let Some(songs) = resp
        .pointer("/searchResult3/song")
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    parse_subsonic_song_list(songs, cfg)
}

/// Parses `/rest/getPlaylists.view?f=json` output into `YtmPlaylist` items.
pub fn parse_subsonic_playlists(json_bytes: &[u8], cfg: &NavidromeConfig) -> Vec<YtmPlaylist> {
    let Ok(root) = serde_json::from_slice::<Value>(json_bytes) else {
        return Vec::new();
    };
    let Some(resp) = subsonic_ok(&root) else {
        return Vec::new();
    };
    let Some(items) = resp
        .pointer("/playlists/playlist")
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    let mut playlists = Vec::new();
    for item in items {
        let raw_id = json_id_string(item.get("id"));
        let title = item
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default()
            .to_string();
        if raw_id.is_empty() || title.is_empty() {
            continue;
        }
        let track_count = item
            .get("songCount")
            .and_then(Value::as_u64)
            .unwrap_or(0)
            .min(u32::MAX as u64) as u32;
        let owner = item
            .get("owner")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default();
        let subtitle = if owner.is_empty() {
            format!("{track_count} tracks • Navidrome")
        } else {
            format!("{track_count} tracks • Navidrome ({owner})")
        };
        let cover_id = json_id_string(item.get("coverArt"));
        let artwork_url = if cover_id.is_empty() {
            String::new()
        } else {
            cfg.cover_art_url(&cover_id)
        };
        let id = format!("{SUBSONIC_ID_PREFIX}{raw_id}");
        playlists.push(YtmPlaylist {
            browse_id: id.clone(),
            id,
            title,
            subtitle,
            track_count,
            artwork_url,
            pinned: false,
        });
    }
    playlists
}

/// Parses `/rest/getPlaylist.view?f=json` output into `YtmTrack` items.
pub fn parse_subsonic_playlist_tracks(json_bytes: &[u8], cfg: &NavidromeConfig) -> Vec<YtmTrack> {
    let Ok(root) = serde_json::from_slice::<Value>(json_bytes) else {
        return Vec::new();
    };
    let Some(resp) = subsonic_ok(&root) else {
        return Vec::new();
    };
    let Some(entries) = resp.pointer("/playlist/entry").and_then(Value::as_array) else {
        return Vec::new();
    };
    parse_subsonic_song_list(entries, cfg)
}

/// Queries Navidrome `/rest/search3.view` for matching songs.
pub async fn subsonic_search(
    client: &reqwest::Client,
    cfg: &NavidromeConfig,
    query: &str,
) -> Result<Vec<YtmTrack>, String> {
    if offline_mode() {
        return Err("offline mode".to_string());
    }
    let url = cfg.build_url(
        "search3.view",
        &[
            ("query", query),
            ("songCount", "15"),
            ("artistCount", "0"),
            ("albumCount", "0"),
        ],
        true,
    );
    let resp = client
        .get(url)
        .send()
        .await
        .map_err(|err| format!("subsonic search request failed: {err}"))?;
    if !resp.status().is_success() {
        return Err(format!("subsonic search HTTP {}", resp.status()));
    }
    let bytes = resp
        .bytes()
        .await
        .map_err(|err| format!("subsonic search body failed: {err}"))?;
    Ok(parse_subsonic_search(&bytes, cfg))
}

/// Queries Navidrome `/rest/getPlaylists.view`.
pub async fn subsonic_playlists(
    client: &reqwest::Client,
    cfg: &NavidromeConfig,
) -> Result<Vec<YtmPlaylist>, String> {
    if offline_mode() {
        return Err("offline mode".to_string());
    }
    let url = cfg.build_url("getPlaylists.view", &[], true);
    let resp = client
        .get(url)
        .send()
        .await
        .map_err(|err| format!("subsonic getPlaylists failed: {err}"))?;
    if !resp.status().is_success() {
        return Err(format!("subsonic getPlaylists HTTP {}", resp.status()));
    }
    let bytes = resp
        .bytes()
        .await
        .map_err(|err| format!("subsonic getPlaylists body failed: {err}"))?;
    Ok(parse_subsonic_playlists(&bytes, cfg))
}

/// Queries Navidrome `/rest/getPlaylist.view` for a playlist's tracks.
pub async fn subsonic_playlist_tracks(
    client: &reqwest::Client,
    cfg: &NavidromeConfig,
    playlist_id: &str,
) -> Result<Vec<YtmTrack>, String> {
    if offline_mode() {
        return Err("offline mode".to_string());
    }
    let raw_id = strip_subsonic_id(playlist_id);
    let url = cfg.build_url("getPlaylist.view", &[("id", raw_id)], true);
    let resp = client
        .get(url)
        .send()
        .await
        .map_err(|err| format!("subsonic getPlaylist failed: {err}"))?;
    if !resp.status().is_success() {
        return Err(format!("subsonic getPlaylist HTTP {}", resp.status()));
    }
    let bytes = resp
        .bytes()
        .await
        .map_err(|err| format!("subsonic getPlaylist body failed: {err}"))?;
    Ok(parse_subsonic_playlist_tracks(&bytes, cfg))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AudioBackend {
    Mpv,
    Ffplay,
}

fn find_executable(name: &str) -> Option<PathBuf> {
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    for extra in ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin"] {
        let candidate = Path::new(extra).join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn detect_backend() -> Option<(AudioBackend, PathBuf)> {
    if let Some(path) = find_executable("mpv") {
        return Some((AudioBackend::Mpv, path));
    }
    if let Some(path) = find_executable("ffplay") {
        return Some((AudioBackend::Ffplay, path));
    }
    None
}

struct AudioPlayerInner {
    child: Option<Child>,
    active_track_id: String,
    playing: bool,
    desired_track_id: String,
    desired_playing: bool,
    resolved_urls: HashMap<String, String>,
    resolving_track_id: Option<String>,
    generation: u64,
    backend: Option<(AudioBackend, PathBuf)>,
    navidrome: Option<NavidromeConfig>,
}

impl AudioPlayerInner {
    fn kill_child(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        self.playing = false;
    }

    fn spawn_stream(&mut self, track_id: &str, url: &str, position_sec: u32) {
        self.kill_child();
        let Some((kind, bin)) = self.backend.as_ref() else {
            debug!("no mpv/ffplay binary found for standalone audio playback");
            return;
        };
        let mut cmd = Command::new(bin);
        match kind {
            AudioBackend::Mpv => {
                cmd.args(["--no-video", "--really-quiet", "--no-terminal"]);
                if position_sec > 0 {
                    cmd.arg(format!("--start=+{position_sec}"));
                }
                cmd.arg(url);
            }
            AudioBackend::Ffplay => {
                cmd.args(["-nodisp", "-autoexit", "-loglevel", "quiet"]);
                if position_sec > 0 {
                    cmd.args(["-ss", &position_sec.to_string()]);
                }
                cmd.arg(url);
            }
        }
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        match cmd.spawn() {
            Ok(child) => {
                self.child = Some(child);
                self.active_track_id = track_id.to_string();
                self.playing = true;
            }
            Err(err) => {
                warn!(%err, "failed to launch standalone audio player");
                self.playing = false;
            }
        }
    }
}

impl Drop for AudioPlayerInner {
    fn drop(&mut self) {
        self.kill_child();
    }
}

/// Optional standalone audio player for Subsonic streams and opt-in YTM resolution (`mpv`/`ffplay`).
#[derive(Clone)]
pub struct StandaloneAudioPlayer {
    inner: Arc<Mutex<AudioPlayerInner>>,
}

impl StandaloneAudioPlayer {
    /// Creates a new player configured with an optional Navidrome server.
    pub fn new(navidrome: Option<NavidromeConfig>) -> Self {
        let backend = if Self::is_audio_disabled() {
            None
        } else {
            detect_backend()
        };
        Self {
            inner: Arc::new(Mutex::new(AudioPlayerInner {
                child: None,
                active_track_id: String::new(),
                playing: false,
                desired_track_id: String::new(),
                desired_playing: false,
                resolved_urls: HashMap::new(),
                resolving_track_id: None,
                generation: 0,
                backend,
                navidrome,
            })),
        }
    }

    /// Returns whether local audio process spawning is disabled (tests or `GX470_AUDIO_DISABLE=1`).
    pub fn is_audio_disabled() -> bool {
        cfg!(test) || env_truthy("GX470_AUDIO_DISABLE")
    }

    /// Returns whether unauthenticated YTM audio resolution via `yt-dlp` is opted in.
    pub fn is_standalone_ytm_enabled() -> bool {
        env_truthy("GX470_YTM_STANDALONE_AUDIO")
    }

    /// Stops any active audio child immediately.
    pub fn stop(&self) {
        if let Ok(mut inner) = self.inner.lock() {
            inner.desired_playing = false;
            inner.generation = inner.generation.wrapping_add(1);
            inner.kill_child();
        }
    }

    /// Synchronizes standalone playback to the runtime's current track/playing state.
    pub fn sync_playback(
        &self,
        track_id: &str,
        position_sec: u32,
        should_play: bool,
        connected_to_chromium: bool,
        force_restart: bool,
    ) {
        if Self::is_audio_disabled() || connected_to_chromium || !should_play || track_id.is_empty() {
            self.stop();
            return;
        }

        let (target_id, target_gen) = {
            let Ok(mut inner) = self.inner.lock() else {
                return;
            };
            inner.desired_track_id = track_id.to_string();
            inner.desired_playing = true;

            if let Some(child) = inner.child.as_mut() {
                if let Ok(Some(_)) = child.try_wait() {
                    inner.child = None;
                    inner.playing = false;
                }
            }

            if !force_restart && inner.playing && inner.active_track_id == track_id {
                return;
            }

            if is_subsonic_id(track_id) {
                if let Some(cfg) = inner.navidrome.clone() {
                    let url = cfg.stream_url(track_id);
                    inner.generation = inner.generation.wrapping_add(1);
                    inner.spawn_stream(track_id, &url, position_sec);
                }
                return;
            }

            if !Self::is_standalone_ytm_enabled() {
                inner.kill_child();
                return;
            }

            if let Some(cached_url) = inner.resolved_urls.get(track_id).cloned() {
                inner.generation = inner.generation.wrapping_add(1);
                inner.spawn_stream(track_id, &cached_url, position_sec);
                return;
            }

            if inner.resolving_track_id.as_deref() == Some(track_id) {
                return;
            }

            inner.kill_child();
            inner.generation = inner.generation.wrapping_add(1);
            inner.resolving_track_id = Some(track_id.to_string());
            (track_id.to_string(), inner.generation)
        };

        {
            let player = self.clone();
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn(async move {
                    let watch_url = format!("https://music.youtube.com/watch?v={target_id}");
                    let output = tokio::task::spawn_blocking(move || {
                        Command::new("yt-dlp")
                            .args(["-f", "bestaudio", "--no-playlist", "-g", &watch_url])
                            .stdin(Stdio::null())
                            .stderr(Stdio::null())
                            .output()
                    })
                    .await
                    .ok()
                    .and_then(|res| res.ok());
                    let resolved = output.and_then(|out| {
                        if !out.status.success() {
                            return None;
                        }
                        String::from_utf8(out.stdout)
                            .ok()
                            .and_then(|s| s.lines().next().map(|l| l.trim().to_string()))
                            .filter(|s| !s.is_empty())
                    });
                    if let Ok(mut inner) = player.inner.lock() {
                        if inner.resolving_track_id.as_deref() == Some(target_id.as_str()) {
                            inner.resolving_track_id = None;
                        }
                        if let Some(url) = resolved {
                            inner.resolved_urls.insert(target_id.clone(), url.clone());
                            if inner.desired_playing
                                && inner.desired_track_id == target_id
                                && inner.generation == target_gen
                            {
                                inner.spawn_stream(&target_id, &url, position_sec);
                            }
                        } else {
                            debug!(track_id = %target_id, "yt-dlp could not resolve audio stream");
                        }
                    }
                });
            }
        }
    }
}
