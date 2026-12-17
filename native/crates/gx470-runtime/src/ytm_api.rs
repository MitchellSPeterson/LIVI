// SPDX-FileCopyrightText: 2025-2026 Lasse Heitgres & Contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Unauthenticated YouTube Music InnerTube catalog search, suggestions, radio/playlist fetch,
//! and album artwork decoding + ambient accent extraction.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Mutex;
use std::time::Duration;

use image::imageops::FilterType;
use serde_json::{Value, json};
use tracing::debug;

use crate::ytm::{YtmPlaylist, YtmSnapshot, YtmTrack, yt_thumb_url};

const INNERTUBE_BASE: &str = "https://music.youtube.com/youtubei/v1";
const SEARCH_SONGS_PARAMS: &str = "EgWKAQIIAWoMEAMQBBAJEAoQBRAV";
const SEARCH_PLAYLISTS_PARAMS: &str = "EgWKAQIoAWoMEAMQBBAJEAoQBRAV";
const ARTWORK_CACHE_CAPACITY: usize = 96;
const DEFAULT_ACCENT: [u8; 3] = [200, 169, 126];

#[derive(Debug, Clone)]
pub struct DecodedArtwork {
    pub url: String,
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    pub accent_rgb: [u8; 3],
}

#[derive(Debug, Default)]
struct CacheInner {
    map: HashMap<String, DecodedArtwork>,
    order: VecDeque<String>,
}

#[derive(Debug, Default)]
pub struct ArtworkCache {
    inner: Mutex<CacheInner>,
}

impl ArtworkCache {
    pub fn get(&self, url: &str) -> Option<DecodedArtwork> {
        self.inner
            .lock()
            .expect("artwork cache lock")
            .map
            .get(url)
            .cloned()
    }

    pub fn insert(&self, art: DecodedArtwork) {
        let mut inner = self.inner.lock().expect("artwork cache lock");
        let key = art.url.clone();
        if !inner.map.contains_key(&key) {
            while inner.map.len() >= ARTWORK_CACHE_CAPACITY {
                if let Some(oldest) = inner.order.pop_front() {
                    inner.map.remove(&oldest);
                } else {
                    break;
                }
            }
            inner.order.push_back(key.clone());
        }
        inner.map.insert(key, art);
    }
}

fn is_offline_override() -> bool {
    std::env::var("GX470_YTM_OFFLINE").is_ok_and(|v| v == "1")
}

/// Normalizes Google/YouTube thumbnail URLs into clean JPEG URLs at the requested square size.
pub fn upgrade_artwork_url(raw: &str, size: u32) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let sz = size.clamp(64, 1080);
    if trimmed.contains("googleusercontent.com") {
        if let Some(pos) = trimmed.find("=w") {
            return format!("{}=w{sz}-h{sz}-l90-rj", &trimmed[..pos]);
        }
        if let Some(pos) = trimmed.find("=s") {
            return format!("{}=s{sz}-c-l90-rj", &trimmed[..pos]);
        }
        return format!("{trimmed}=w{sz}-h{sz}-l90-rj");
    }
    if trimmed.contains("i.ytimg.com/vi/")
        && let Some(pos) = trimmed.find('?')
    {
        return trimmed[..pos].to_string();
    }
    trimmed.to_string()
}

/// Parses `"m:ss"` or `"h:mm:ss"` into total seconds; returns `0` on invalid input.
pub fn parse_clock_duration(raw: &str) -> u32 {
    let parts: Vec<&str> = raw.trim().split(':').collect();
    if parts.len() != 2 && parts.len() != 3 {
        return 0;
    }
    let mut nums = Vec::with_capacity(parts.len());
    for p in &parts {
        let Ok(v) = p.trim().parse::<u32>() else {
            return 0;
        };
        nums.push(v);
    }
    match nums.as_slice() {
        [m, s] if *s < 60 => m.saturating_mul(60).saturating_add(*s),
        [h, m, s] if *m < 60 && *s < 60 => h
            .saturating_mul(3600)
            .saturating_add(m.saturating_mul(60))
            .saturating_add(*s),
        _ => 0,
    }
}

/// Extracts a rich, muted-safe ambient accent RGB from RGBA pixels, falling back to warm champagne.
pub fn dominant_accent_rgb(rgba: &[u8], width: u32, height: u32) -> [u8; 3] {
    if width == 0 || height == 0 || rgba.len() < (width as usize) * (height as usize) * 4 {
        return DEFAULT_ACCENT;
    }

    let step_x = (width / 24).max(1) as usize;
    let step_y = (height / 24).max(1) as usize;
    let mut buckets = [(0.0_f64, 0.0_f64, 0.0_f64, 0.0_f64); 12];

    let mut y = 0usize;
    while y < height as usize {
        let mut x = 0usize;
        while x < width as usize {
            let idx = (y * width as usize + x) * 4;
            let a = rgba[idx + 3];
            if a >= 128 {
                let r = f64::from(rgba[idx]) / 255.0;
                let g = f64::from(rgba[idx + 1]) / 255.0;
                let b = f64::from(rgba[idx + 2]) / 255.0;
                let max_c = r.max(g).max(b);
                let min_c = r.min(g).min(b);
                let delta = max_c - min_c;
                let sat = if max_c > 0.0 { delta / max_c } else { 0.0 };

                if max_c >= 0.16 && max_c <= 0.94 && sat >= 0.22 && delta > 0.0 {
                    let hue = if (max_c - r).abs() < f64::EPSILON {
                        ((g - b) / delta).rem_euclid(6.0)
                    } else if (max_c - g).abs() < f64::EPSILON {
                        (b - r) / delta + 2.0
                    } else {
                        (r - g) / delta + 4.0
                    };
                    let bucket_idx = ((hue * 2.0).floor() as usize).min(11);
                    let weight = sat * sat * (1.0 - (max_c - 0.58).abs()).max(0.15);
                    buckets[bucket_idx].0 += f64::from(rgba[idx]) * weight;
                    buckets[bucket_idx].1 += f64::from(rgba[idx + 1]) * weight;
                    buckets[bucket_idx].2 += f64::from(rgba[idx + 2]) * weight;
                    buckets[bucket_idx].3 += weight;
                }
            }
            x += step_x;
        }
        y += step_y;
    }

    let best = buckets
        .iter()
        .max_by(|a, b| a.3.partial_cmp(&b.3).unwrap_or(std::cmp::Ordering::Equal));
    let Some(&(sr, sg, sb, sw)) = best else {
        return DEFAULT_ACCENT;
    };
    if sw <= 0.05 {
        return DEFAULT_ACCENT;
    }

    let mut r = sr / sw;
    let mut g = sg / sw;
    let mut b = sb / sw;
    let max_ch = r.max(g).max(b).max(1.0);
    if max_ch < 165.0 || max_ch > 225.0 {
        let target = max_ch.clamp(165.0, 225.0);
        let scale = target / max_ch;
        r *= scale;
        g *= scale;
        b *= scale;
    }

    [
        r.round().clamp(0.0, 255.0) as u8,
        g.round().clamp(0.0, 255.0) as u8,
        b.round().clamp(0.0, 255.0) as u8,
    ]
}

fn collect_key_nodes<'a>(val: &'a Value, key: &str, out: &mut Vec<&'a Value>) {
    match val {
        Value::Object(map) => {
            if let Some(found) = map.get(key) {
                out.push(found);
            }
            for v in map.values() {
                collect_key_nodes(v, key, out);
            }
        }
        Value::Array(arr) => {
            for v in arr {
                collect_key_nodes(v, key, out);
            }
        }
        _ => {}
    }
}

fn runs_text(val: Option<&Value>) -> String {
    let Some(arr) = val.and_then(|v| v.get("runs")).and_then(Value::as_array) else {
        return String::new();
    };
    let mut out = String::new();
    for r in arr {
        if let Some(t) = r.get("text").and_then(Value::as_str) {
            out.push_str(t);
        }
    }
    out.trim().to_string()
}

fn flex_column_text(item: &Value, idx: usize) -> String {
    let text_val = item
        .get("flexColumns")
        .and_then(Value::as_array)
        .and_then(|arr| arr.get(idx))
        .and_then(|c| c.get("musicResponsiveListItemFlexColumnRenderer"))
        .and_then(|r| r.get("text"));
    runs_text(text_val)
}

fn fixed_column_text(item: &Value, idx: usize) -> String {
    let text_val = item
        .get("fixedColumns")
        .and_then(Value::as_array)
        .and_then(|arr| arr.get(idx))
        .and_then(|c| c.get("musicResponsiveListItemFixedColumnRenderer"))
        .and_then(|r| r.get("text"));
    runs_text(text_val)
}

fn last_thumbnail_url(item: &Value) -> String {
    let from_music = item
        .pointer("/thumbnail/musicThumbnailRenderer/thumbnail/thumbnails")
        .and_then(Value::as_array);
    let from_panel = item
        .pointer("/thumbnail/thumbnails")
        .and_then(Value::as_array);
    from_music
        .or(from_panel)
        .and_then(|arr| arr.last())
        .and_then(|t| t.get("url"))
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("")
        .to_string()
}

fn is_type_label(token: &str) -> bool {
    matches!(
        token.to_ascii_lowercase().as_str(),
        "song" | "video" | "episode" | "single" | "ep"
    )
}

fn is_metric_token(token: &str) -> bool {
    let lower = token.to_ascii_lowercase();
    lower.ends_with(" plays")
        || lower.ends_with(" play")
        || lower.ends_with(" views")
        || lower.ends_with(" view")
        || lower.contains("listeners")
}

fn parse_byline_parts(raw: &str) -> (String, String, Option<(String, u32)>) {
    let mut artist_parts = Vec::new();
    let mut album = String::new();
    let mut dur: Option<(String, u32)> = None;

    let tokens: Vec<&str> = raw
        .split('•')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    for (idx, tok) in tokens.iter().enumerate() {
        if idx == 0 && is_type_label(tok) {
            continue;
        }
        if is_metric_token(tok) {
            continue;
        }
        let sec = parse_clock_duration(tok);
        if sec > 0 && dur.is_none() {
            dur = Some(((*tok).to_string(), sec));
            continue;
        }
        if tok.len() == 4 && tok.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        if artist_parts.is_empty() {
            artist_parts.push((*tok).to_string());
        } else if album.is_empty() {
            album = (*tok).to_string();
        }
    }

    let artist = if artist_parts.is_empty() {
        "YouTube Music".to_string()
    } else {
        artist_parts.join(", ")
    };
    (artist, album, dur)
}

/// Extracts up to 16 tracks from InnerTube `search` (Songs filter) JSON.
pub fn parse_innertube_song_search(val: &Value) -> Vec<YtmTrack> {
    let mut nodes = Vec::new();
    collect_key_nodes(val, "musicResponsiveListItemRenderer", &mut nodes);
    let mut seen = HashSet::new();
    let mut out = Vec::new();

    for item in nodes {
        if out.len() >= 16 {
            break;
        }
        let video_id = item
            .pointer("/playlistItemData/videoId")
            .and_then(Value::as_str)
            .or_else(|| {
                item.pointer("/overlay/musicItemThumbnailOverlayRenderer/content/musicPlayButtonRenderer/playNavigationEndpoint/watchEndpoint/videoId")
                    .and_then(Value::as_str)
            })
            .unwrap_or("")
            .trim()
            .to_string();
        if video_id.is_empty() || !seen.insert(video_id.clone()) {
            continue;
        }
        let title = flex_column_text(item, 0);
        if title.is_empty() {
            continue;
        }
        let meta = flex_column_text(item, 1);
        let (artist, mut album, mut dur) = parse_byline_parts(&meta);
        if album.is_empty() {
            let third = flex_column_text(item, 2);
            if !third.is_empty() && !is_metric_token(&third) {
                album = third;
            }
        }
        if dur.is_none() {
            let fixed = fixed_column_text(item, 0);
            let sec = parse_clock_duration(&fixed);
            if sec > 0 {
                dur = Some((fixed, sec));
            }
        }
        let (duration, duration_sec) = dur.unwrap_or_else(|| ("0:00".to_string(), 0));
        let raw_thumb = last_thumbnail_url(item);
        let artwork_url = if raw_thumb.is_empty() {
            yt_thumb_url(&video_id)
        } else {
            upgrade_artwork_url(&raw_thumb, 544)
        };
        out.push(YtmTrack {
            id: video_id,
            title,
            artist,
            album,
            duration,
            duration_sec,
            artwork_url,
            liked: false,
        });
    }
    out
}

/// Extracts up to 12 playlists from InnerTube `search` (Playlists filter) JSON.
pub fn parse_innertube_playlist_search(val: &Value) -> Vec<YtmPlaylist> {
    let mut nodes = Vec::new();
    collect_key_nodes(val, "musicResponsiveListItemRenderer", &mut nodes);
    let mut seen = HashSet::new();
    let mut out = Vec::new();

    for item in nodes {
        if out.len() >= 12 {
            break;
        }
        let browse_id = item
            .pointer("/navigationEndpoint/browseEndpoint/browseId")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        if browse_id.is_empty() || !seen.insert(browse_id.clone()) {
            continue;
        }
        let title = flex_column_text(item, 0);
        if title.is_empty() {
            continue;
        }
        let subtitle_raw = flex_column_text(item, 1);
        let subtitle = if subtitle_raw.is_empty() {
            "YouTube Music Playlist".to_string()
        } else {
            subtitle_raw
        };
        let id = browse_id
            .strip_prefix("VL")
            .unwrap_or(&browse_id)
            .to_string();
        let raw_thumb = last_thumbnail_url(item);
        let artwork_url = upgrade_artwork_url(&raw_thumb, 256);

        out.push(YtmPlaylist {
            id,
            title,
            subtitle,
            track_count: 0,
            artwork_url,
            browse_id,
            pinned: false,
        });
    }
    out
}

/// Extracts up to 6 autocomplete suggestions from InnerTube `music/get_search_suggestions`.
pub fn parse_innertube_suggestions(val: &Value) -> Vec<String> {
    let mut nodes = Vec::new();
    collect_key_nodes(val, "searchSuggestionRenderer", &mut nodes);
    let mut seen = HashSet::new();
    let mut out = Vec::new();

    for node in nodes {
        if out.len() >= 6 {
            break;
        }
        let text = runs_text(node.get("suggestion"));
        if text.is_empty() {
            continue;
        }
        let key = text.to_ascii_lowercase();
        if seen.insert(key) {
            out.push(text);
        }
    }
    out
}

/// Extracts up to 25 Up Next radio tracks from InnerTube `next` JSON.
pub fn parse_innertube_radio_queue(val: &Value) -> Vec<YtmTrack> {
    let mut nodes = Vec::new();
    collect_key_nodes(val, "playlistPanelVideoRenderer", &mut nodes);
    let mut seen = HashSet::new();
    let mut out = Vec::new();

    for item in nodes {
        if out.len() >= 25 {
            break;
        }
        let video_id = item
            .get("videoId")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        if video_id.is_empty() || !seen.insert(video_id.clone()) {
            continue;
        }
        let title = runs_text(item.get("title"));
        if title.is_empty() {
            continue;
        }
        let byline = runs_text(item.get("longBylineText").or_else(|| item.get("shortBylineText")));
        let (artist, album, _) = parse_byline_parts(&byline);
        let dur_str = runs_text(item.get("lengthText"));
        let dur_sec = parse_clock_duration(&dur_str);
        let duration = if dur_sec > 0 {
            dur_str
        } else {
            YtmSnapshot::format_clock(0)
        };
        let raw_thumb = last_thumbnail_url(item);
        let artwork_url = if raw_thumb.is_empty() {
            yt_thumb_url(&video_id)
        } else {
            upgrade_artwork_url(&raw_thumb, 544)
        };
        out.push(YtmTrack {
            id: video_id,
            title,
            artist,
            album,
            duration,
            duration_sec: dur_sec,
            artwork_url,
            liked: false,
        });
    }
    out
}

/// Extracts up to 35 tracks from InnerTube `browse` playlist JSON.
pub fn parse_innertube_playlist_tracks(val: &Value) -> Vec<YtmTrack> {
    let mut nodes = Vec::new();
    collect_key_nodes(val, "musicResponsiveListItemRenderer", &mut nodes);
    let mut seen = HashSet::new();
    let mut out = Vec::new();

    for item in nodes {
        if out.len() >= 35 {
            break;
        }
        let video_id = item
            .pointer("/playlistItemData/videoId")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        if video_id.is_empty() || !seen.insert(video_id.clone()) {
            continue;
        }
        let title = flex_column_text(item, 0);
        if title.is_empty() {
            continue;
        }
        let artist_raw = flex_column_text(item, 1);
        let artist = if artist_raw.is_empty() {
            "YouTube Music".to_string()
        } else {
            artist_raw
        };
        let album = flex_column_text(item, 2);
        let fixed_dur = fixed_column_text(item, 0);
        let dur_sec = parse_clock_duration(&fixed_dur);
        let duration = if dur_sec > 0 {
            fixed_dur
        } else {
            "0:00".to_string()
        };
        let raw_thumb = last_thumbnail_url(item);
        let artwork_url = if raw_thumb.is_empty() {
            yt_thumb_url(&video_id)
        } else {
            upgrade_artwork_url(&raw_thumb, 544)
        };
        out.push(YtmTrack {
            id: video_id,
            title,
            artist,
            album,
            duration,
            duration_sec: dur_sec,
            artwork_url,
            liked: false,
        });
    }
    out
}

async fn post_innertube(
    client: &reqwest::Client,
    endpoint: &str,
    mut body: Value,
) -> Option<Value> {
    if is_offline_override() {
        return None;
    }
    if let Some(obj) = body.as_object_mut() {
        obj.insert(
            "context".to_string(),
            json!({
                "client": {
                    "clientName": "WEB_REMIX",
                    "clientVersion": "1.20250101.01.00",
                    "hl": "en",
                    "gl": "US"
                }
            }),
        );
    }
    let payload = serde_json::to_vec(&body).ok()?;
    let url = format!("{INNERTUBE_BASE}/{endpoint}?prettyPrint=false");
    let resp = client
        .post(&url)
        .timeout(Duration::from_secs(5))
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .header(reqwest::header::ORIGIN, "https://music.youtube.com")
        .header(reqwest::header::REFERER, "https://music.youtube.com/")
        .header(
            reqwest::header::USER_AGENT,
            "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36",
        )
        .body(payload)
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        debug!(endpoint, status = %resp.status(), "InnerTube HTTP error");
        return None;
    }
    let bytes = resp.bytes().await.ok()?;
    serde_json::from_slice::<Value>(&bytes).ok()
}

pub async fn search_songs(client: &reqwest::Client, query: &str) -> Vec<YtmTrack> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let Some(val) = post_innertube(
        client,
        "search",
        json!({ "query": trimmed, "params": SEARCH_SONGS_PARAMS }),
    )
    .await
    else {
        return Vec::new();
    };
    parse_innertube_song_search(&val)
}

pub async fn search_playlists(client: &reqwest::Client, query: &str) -> Vec<YtmPlaylist> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let Some(val) = post_innertube(
        client,
        "search",
        json!({ "query": trimmed, "params": SEARCH_PLAYLISTS_PARAMS }),
    )
    .await
    else {
        return Vec::new();
    };
    parse_innertube_playlist_search(&val)
}

pub async fn fetch_suggestions(client: &reqwest::Client, query: &str) -> Vec<String> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let Some(val) = post_innertube(
        client,
        "music/get_search_suggestions",
        json!({ "input": trimmed }),
    )
    .await
    else {
        return Vec::new();
    };
    parse_innertube_suggestions(&val)
}

pub async fn fetch_radio_queue(client: &reqwest::Client, video_id: &str) -> Vec<YtmTrack> {
    let vid = video_id.trim();
    if vid.is_empty() || vid.starts_with("search-") {
        return Vec::new();
    }
    let Some(val) = post_innertube(
        client,
        "next",
        json!({
            "videoId": vid,
            "playlistId": format!("RDAMVM{vid}"),
            "isAudioOnly": true
        }),
    )
    .await
    else {
        return Vec::new();
    };
    parse_innertube_radio_queue(&val)
}

pub async fn fetch_playlist_tracks(client: &reqwest::Client, browse_id: &str) -> Vec<YtmTrack> {
    let bid = browse_id.trim();
    if bid.is_empty() {
        return Vec::new();
    }
    let Some(val) = post_innertube(client, "browse", json!({ "browseId": bid })).await else {
        return Vec::new();
    };
    parse_innertube_playlist_tracks(&val)
}

pub async fn fetch_artwork(
    client: &reqwest::Client,
    cache: &ArtworkCache,
    url: &str,
    target_size: u32,
) -> Option<DecodedArtwork> {
    let canonical = url.trim();
    if canonical.is_empty() {
        return None;
    }
    if let Some(hit) = cache.get(canonical) {
        return Some(hit);
    }
    if is_offline_override() {
        return None;
    }

    let sz = target_size.clamp(64, 544);
    let fetch_url = upgrade_artwork_url(canonical, sz);
    let resp = client
        .get(&fetch_url)
        .timeout(Duration::from_secs(5))
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let bytes = resp.bytes().await.ok()?;
    let img = image::load_from_memory(&bytes).ok()?;
    let w = img.width();
    let h = img.height();
    if w == 0 || h == 0 {
        return None;
    }

    // Standard `i.ytimg.com/vi/.../hqdefault.jpg` (480x360) embeds 45px black letterbox bars top & bottom.
    // Cropping a 75% center square removes the black bars and centers the square cover cleanly.
    let side = if fetch_url.contains("i.ytimg.com/vi/") && w > h && (w * 3 == h * 4) {
        ((h * 3) / 4).max(1)
    } else {
        w.min(h)
    };
    let crop_x = (w - side) / 2;
    let crop_y = (h - side) / 2;
    let cropped = img.crop_imm(crop_x, crop_y, side, side);
    let resized = cropped.resize_exact(sz, sz, FilterType::Triangle).to_rgba8();
    let rgba = resized.into_raw();
    let accent_rgb = dominant_accent_rgb(&rgba, sz, sz);

    let art = DecodedArtwork {
        url: canonical.to_string(),
        width: sz,
        height: sz,
        rgba,
        accent_rgb,
    };
    cache.insert(art.clone());
    Some(art)
}
