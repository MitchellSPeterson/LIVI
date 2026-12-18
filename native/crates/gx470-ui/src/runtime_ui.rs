// SPDX-FileCopyrightText: 2025-2026 Lasse Heitgres & Contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use gx470_canbox::state::SteeringKey;
use gx470_runtime::bridge::{BridgeConfig, PreviewInputEvent, RuntimeHandle, RuntimeUiEvent};
use gx470_runtime::comms::{
    AudioRoute, BridgeMode, CallPhase, CommsSnapshot, format_call_duration, format_phone_number,
    normalize_digits,
};
use gx470_runtime::gpsd::GpsFix;
use gx470_runtime::map_state::{
    ActiveRoute, DroppedPin, MapLayer, QueuedDestination, RouteOptions, RouteWaypoint,
    SearchPlace, haversine_meters,
};
use gx470_runtime::places::{PlacesStore, SavedPlace};
use gx470_runtime::routing::{RouteIndex, compute_route_progress, compute_route_progress_indexed};
use gx470_runtime::tiles::{TileCache, lat_lon_to_world, world_to_lat_lon};
use gx470_runtime::ytm::{YtmCommand, YtmSearchFilter, YtmSnapshot};
use image::codecs::jpeg::JpegEncoder;
use image::{ExtendedColorType, ImageEncoder};
use slint::platform::{Key, PointerEventButton, WindowEvent};
use slint::{
    Color, ComponentHandle, LogicalPosition, ModelRc, Rgba8Pixel, SharedPixelBuffer,
    SharedString, Timer, TimerMode, VecModel,
};
use tiny_skia::Pixmap;

use crate::map_renderer::{
    CameraMode, MapCamera, SavedMapMarker, SavedMarkerKind, render_map_image,
};
use crate::{
    AppWindow, CommsCallRecordItem, CommsContactItem, CommsMessageItem, CommsThreadItem,
    Gx470CommsState, Gx470MapState, Gx470State, Gx470YtmState, GxTheme, Keyboard, KeyboardMode,
    MapAltRouteItem, MapLaneItem, MapSavedPlaceItem, MapSearchItem, MapStepItem,
    MapWaypointItem, YtmPlaylistItem, YtmTrackItem, clock,
};

static RUNTIME_HANDLE: OnceLock<Mutex<Option<RuntimeHandle>>> = OnceLock::new();
static YTM_ACTIVE: AtomicBool = AtomicBool::new(true);
static VOICE_PROMPT_SEQ: AtomicU64 = AtomicU64::new(0);

struct MapRendererState {
    camera: MapCamera,
    pixmap: Pixmap,
    tiles: Arc<TileCache>,
    rt: tokio::runtime::Handle,
    layer: MapLayer,
    dark: bool,
    gps: GpsFix,
    active_route: Option<Arc<ActiveRoute>>,
    route_index: Option<Arc<RouteIndex>>,
    preview_routes: Vec<(Arc<ActiveRoute>, Arc<RouteIndex>)>,
    preview_selected_idx: usize,
    preview_sig: Option<(String, usize, usize, u32)>,
    dropped_pin: Option<(f64, f64)>,
    places: PlacesStore,
    last_search_places: Vec<SearchPlace>,
    closest_coord_idx: usize,
    last_upcoming_step_idx: Option<usize>,
    dirty: bool,
    viewport: (f32, f32),
    last_tick: Instant,
    last_render: Instant,
    drag_prev: Option<(f32, f32, Instant)>,
    press_origin: Option<(f32, f32)>,
    press_moved: bool,
    press_seq: u64,
    camera_snapped_gps: bool,
    multitouch_active: bool,
    suppress_single_pan_until_up: bool,
}

thread_local! {
    static MAP_STATE: RefCell<Option<MapRendererState>> = const { RefCell::new(None) };
    static MAP_TIMER: RefCell<Option<Timer>> = const { RefCell::new(None) };
    static PREVIEW_TIMER: RefCell<Option<Timer>> = const { RefCell::new(None) };
    static YTM_ART_CACHE: RefCell<HashMap<String, (slint::Image, [u8; 3])>> =
        RefCell::new(HashMap::new());
    static YTM_LAST_SNAPSHOT: RefCell<Option<YtmSnapshot>> = const { RefCell::new(None) };
    static COMMS_LAST_SNAPSHOT: RefCell<Option<CommsSnapshot>> = const { RefCell::new(None) };
}

fn dispatch_char_key(ui: &AppWindow, ch: SharedString) {
    let win = ui.window();
    win.dispatch_event(WindowEvent::KeyPressed { text: ch.clone() });
    win.dispatch_event(WindowEvent::KeyReleased { text: ch });
}

fn cached_ytm_art(url: &str) -> (slint::Image, bool, Option<[u8; 3]>) {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return (slint::Image::default(), false, None);
    }
    YTM_ART_CACHE.with_borrow(|cache| {
        if let Some((img, accent)) = cache.get(trimmed) {
            (img.clone(), true, Some(*accent))
        } else {
            (slint::Image::default(), false, None)
        }
    })
}

pub fn refresh_ytm_theme(ui: &AppWindow) {
    let last = YTM_LAST_SNAPSHOT.with_borrow(|slot| slot.clone());
    if let Some(snap) = last {
        sync_ytm_to_slint(ui, &snap);
    }
}

fn map_web_key_text(key: &str) -> Option<slint::SharedString> {
    match key {
        "Backspace" => Some(Key::Backspace.into()),
        "Enter" => Some(Key::Return.into()),
        "ArrowLeft" => Some(Key::LeftArrow.into()),
        "ArrowRight" => Some(Key::RightArrow.into()),
        "ArrowUp" => Some(Key::UpArrow.into()),
        "ArrowDown" => Some(Key::DownArrow.into()),
        "Escape" => Some(Key::Escape.into()),
        "Tab" => Some(Key::Tab.into()),
        s if s.chars().count() == 1 => Some(s.into()),
        _ => None,
    }
}

fn dispatch_preview_input(ui: &AppWindow, ev: PreviewInputEvent) {
    let win = ui.window();
    let size = win.size().to_logical(win.scale_factor());
    let to_pos = |x: f32, y: f32| {
        LogicalPosition::new(
            x.clamp(0.0, 1.0) * size.width.max(1.0),
            y.clamp(0.0, 1.0) * size.height.max(1.0),
        )
    };
    match ev {
        PreviewInputEvent::PointerDown { x, y } => {
            win.dispatch_event(WindowEvent::PointerPressed {
                position: to_pos(x, y),
                button: PointerEventButton::Left,
            });
        }
        PreviewInputEvent::PointerMove { x, y } => {
            win.dispatch_event(WindowEvent::PointerMoved {
                position: to_pos(x, y),
            });
        }
        PreviewInputEvent::PointerUp { x, y } => {
            win.dispatch_event(WindowEvent::PointerReleased {
                position: to_pos(x, y),
                button: PointerEventButton::Left,
            });
        }
        PreviewInputEvent::PointerExit => {
            win.dispatch_event(WindowEvent::PointerExited);
        }
        PreviewInputEvent::Scroll {
            x,
            y,
            delta_x,
            delta_y,
        } => {
            win.dispatch_event(WindowEvent::PointerScrolled {
                position: to_pos(x, y),
                delta_x,
                delta_y,
            });
        }
        PreviewInputEvent::Key { key, down } => {
            if let Some(text) = map_web_key_text(&key) {
                if down {
                    win.dispatch_event(WindowEvent::KeyPressed { text });
                } else {
                    win.dispatch_event(WindowEvent::KeyReleased { text });
                }
            }
        }
    }
}

fn runtime_slot() -> &'static Mutex<Option<RuntimeHandle>> {
    RUNTIME_HANDLE.get_or_init(|| Mutex::new(None))
}

pub fn set_ytm_active(active: bool) {
    YTM_ACTIVE.store(active, Ordering::Relaxed);
}

pub fn notify_theme(dark: bool) {
    if let Ok(guard) = runtime_slot().lock()
        && let Some(ref handle) = *guard
    {
        handle.set_theme(dark);
    }
    MAP_STATE.with_borrow_mut(|slot| {
        if let Some(st) = slot {
            st.dark = dark;
            st.dirty = true;
        }
    });
}

/// Routes GX 470 steering wheel media keys to YouTube Music when YTM is active.
/// Returns `true` if handled so LIVI core does not double-trigger CarPlay/AUX media.
pub fn handle_steering_key(key: SteeringKey) -> bool {
    let handle = {
        let Ok(guard) = runtime_slot().lock() else {
            return false;
        };
        guard.clone()
    };
    let Some(handle) = handle else {
        return false;
    };
    match key {
        SteeringKey::Voice => {
            handle.start_voice_listening();
            return true;
        }
        SteeringKey::PhoneAccept => {
            let snap = handle.snapshot_comms();
            if snap
                .active_call
                .as_ref()
                .is_some_and(|c| c.phase == CallPhase::Incoming)
            {
                handle.comms_answer_call();
                return true;
            }
            return false;
        }
        SteeringKey::PhoneReject => {
            let snap = handle.snapshot_comms();
            if snap.active_call.as_ref().is_some_and(|c| c.phase.is_live()) {
                handle.comms_end_call();
                return true;
            }
            if snap.incoming_toast.is_some() {
                handle.comms_dismiss_toast();
                return true;
            }
            return false;
        }
        _ => {}
    }
    if !YTM_ACTIVE.load(Ordering::Relaxed) {
        return false;
    }
    let snap = handle.snapshot_ytm();
    if !snap.connected && !snap.now_playing.playing {
        return false;
    }
    let cmd = match key {
        SteeringKey::SeekUp => YtmCommand::Next,
        SteeringKey::SeekDown => YtmCommand::Prev,
        _ => return false,
    };
    handle.send_ytm_command(cmd);
    true
}

fn format_with_commas(n: i32) -> String {
    let neg = n < 0;
    let digits = n.abs().to_string();
    let mut out = String::with_capacity(digits.len() + 2);
    for (i, ch) in digits.chars().rev().enumerate() {
        if i > 0 && i % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    let mut formatted: String = out.chars().rev().collect();
    if neg {
        formatted.insert(0, '-');
    }
    formatted
}

fn map_lane_icon(ind: &str) -> &str {
    match ind {
        "left" | "right" | "slight-left" | "slight-right" | "sharp-left" | "sharp-right"
        | "uturn" => ind,
        _ => "straight",
    }
}

fn sync_gps_to_slint(ui: &AppWindow, fix: &GpsFix) {
    let g = ui.global::<Gx470MapState>();
    g.set_gps_has_fix(fix.has_fix());
    g.set_speed_num(format!("{:.0}", fix.speed_mph()).into());
    g.set_heading_cardinal(fix.compass_cardinal().into());
    g.set_elevation_text(format!("{} ft", format_with_commas(fix.elevation_ft())).into());
    g.set_gps_sat_text(fix.satellites_used.to_string().into());
}

struct SyncRouteOutcome {
    closest_idx: usize,
    snapped: Option<(f64, f64, f64)>,
    next_turn_dist_m: Option<f64>,
    next_turn_is_maneuver: bool,
}

fn sync_route_to_slint(
    ui: &AppWindow,
    active_route: Option<&ActiveRoute>,
    route_index: Option<&RouteIndex>,
    queued_dest: &Option<QueuedDestination>,
    gps: &GpsFix,
    prev_closest_idx: usize,
    last_upcoming_step_idx: &mut Option<usize>,
    force_steps: bool,
) -> SyncRouteOutcome {
    let g = ui.global::<Gx470MapState>();
    let mut outcome = SyncRouteOutcome {
        closest_idx: 0,
        snapped: None,
        next_turn_dist_m: None,
        next_turn_is_maneuver: false,
    };

    match active_route {
        Some(route) => {
            let progress = if let Some(idx) = route_index {
                compute_route_progress_indexed(route, idx, gps, prev_closest_idx)
            } else {
                compute_route_progress(route, gps)
            };
            outcome.closest_idx = progress.closest_coord_idx;
            if !route.is_offline && progress.cross_track_m <= 28.0 {
                outcome.snapped = Some((
                    progress.snapped_lat,
                    progress.snapped_lon,
                    progress.snapped_bearing_deg,
                ));
            }
            outcome.next_turn_dist_m = Some(progress.next_turn_distance_m);
            outcome.next_turn_is_maneuver =
                progress.next_icon != "straight" && progress.next_icon != "arrive";

            let limit_mph = progress.speed_limit_mph.unwrap_or(0);
            g.set_speed_limit_mph(i32::try_from(limit_mph).unwrap_or(0));
            let over_speed = progress
                .speed_limit_mph
                .is_some_and(|lim| gps.speed_mph() > f64::from(lim) + 5.0);
            g.set_over_speed(over_speed);

            g.set_route_active(true);
            g.set_route_dest(route.destination_name.clone().into());
            g.set_route_maneuver(progress.next_maneuver.into());
            g.set_route_street(progress.next_street.into());
            g.set_route_turn_dist(
                ActiveRoute::format_distance_imperial(progress.next_turn_distance_m).into(),
            );
            g.set_route_icon(progress.next_icon.into());
            g.set_then_maneuver(progress.then_maneuver.into());
            g.set_then_icon(progress.then_icon.into());
            g.set_route_arrival(clock::arrival_text(progress.remaining_minutes).into());
            g.set_route_eta(
                if progress.remaining_minutes >= 60 {
                    format!(
                        "{} hr {} min",
                        progress.remaining_minutes / 60,
                        progress.remaining_minutes % 60
                    )
                } else {
                    format!("{} min", progress.remaining_minutes.max(1))
                }
                .into(),
            );
            g.set_route_distance(
                ActiveRoute::format_distance_imperial(progress.remaining_distance_m).into(),
            );
            let (tr_sev, tr_lbl) = route.traffic_badge();
            g.set_route_traffic_severity(tr_sev.into());
            g.set_route_traffic_label(tr_lbl.into());
            g.set_route_offline(route.is_offline);

            if force_steps || *last_upcoming_step_idx != Some(progress.upcoming_step_idx) {
                *last_upcoming_step_idx = Some(progress.upcoming_step_idx);
                let steps: Vec<MapStepItem> = route
                    .steps
                    .iter()
                    .skip(progress.upcoming_step_idx)
                    .map(|st| MapStepItem {
                        instruction: st.instruction.clone().into(),
                        street: st.street_name.clone().into(),
                        distance: st.distance_label().into(),
                        icon: st.icon_key.clone().into(),
                    })
                    .collect();
                g.set_route_steps(ModelRc::from(Rc::new(VecModel::from(steps))));

                g.set_route_exit_info(progress.exit_info.clone().into());
                let lanes: Vec<MapLaneItem> = progress
                    .lanes
                    .iter()
                    .take(7)
                    .map(|l| MapLaneItem {
                        icon: map_lane_icon(&l.indication).into(),
                        active: l.valid,
                    })
                    .collect();
                g.set_route_lanes(ModelRc::from(Rc::new(VecModel::from(lanes))));
                if force_steps {
                    let wps: Vec<MapWaypointItem> = route
                        .waypoints
                        .iter()
                        .enumerate()
                        .map(|(i, wp)| MapWaypointItem {
                            idx: i as i32,
                            name: wp.name.clone().into(),
                        })
                        .collect();
                    g.set_active_waypoints(ModelRc::from(Rc::new(VecModel::from(wps))));
                }
            }
        }
        None => {
            *last_upcoming_step_idx = None;
            g.set_route_active(false);
            g.set_route_dest("".into());
            g.set_route_maneuver("".into());
            g.set_route_street("".into());
            g.set_route_turn_dist("".into());
            g.set_route_icon("straight".into());
            g.set_then_maneuver("".into());
            g.set_then_icon("".into());
            g.set_route_arrival("".into());
            g.set_route_eta("".into());
            g.set_route_distance("".into());
            g.set_route_traffic_severity("".into());
            g.set_route_traffic_label("".into());
            g.set_route_offline(false);
            g.set_steps_open(false);
            g.set_route_exit_info("".into());
            g.set_speed_limit_mph(0);
            g.set_over_speed(false);
            g.set_rerouting(false);
            if force_steps {
                g.set_route_steps(ModelRc::from(Rc::new(VecModel::<MapStepItem>::default())));
                g.set_route_lanes(ModelRc::from(Rc::new(VecModel::<MapLaneItem>::default())));
                g.set_active_waypoints(ModelRc::from(Rc::new(
                    VecModel::<MapWaypointItem>::default(),
                )));
            }
        }
    }

    match queued_dest {
        Some(dest) => {
            g.set_has_queued_dest(true);
            g.set_queued_dest_name(dest.name.clone().into());
        }
        None => {
            g.set_has_queued_dest(false);
            g.set_queued_dest_name("".into());
        }
    }

    outcome
}

fn sync_search_results_to_slint(ui: &AppWindow, places: &[SearchPlace], store: &PlacesStore) {
    let items: Vec<MapSearchItem> = places
        .iter()
        .map(|p| MapSearchItem {
            id: p.id.clone().into(),
            name: p.name.clone().into(),
            subtitle: p.subtitle.clone().into(),
            distance: p.distance_label().into(),
            detour: p.detour_label().into(),
            lat: p.lat as f32,
            lon: p.lon as f32,
            is_favorite: store.is_favorite(p.lat, p.lon),
        })
        .collect();
    ui.global::<Gx470MapState>()
        .set_search_results(ModelRc::from(Rc::new(VecModel::from(items))));
}

fn sync_places_to_slint(ui: &AppWindow, store: &PlacesStore, gps: &GpsFix) {
    let g = ui.global::<Gx470MapState>();
    g.set_has_home(store.home.is_some());
    g.set_home_subtitle(
        store
            .home
            .as_ref()
            .map(|h| h.subtitle.as_str())
            .unwrap_or("")
            .into(),
    );
    g.set_has_work(store.work.is_some());
    g.set_work_subtitle(
        store
            .work
            .as_ref()
            .map(|w| w.subtitle.as_str())
            .unwrap_or("")
            .into(),
    );

    let to_item = |p: &gx470_runtime::places::SavedPlace| MapSavedPlaceItem {
        id: p.id.clone().into(),
        name: p.name.clone().into(),
        subtitle: p.subtitle.clone().into(),
        distance: ActiveRoute::format_distance_imperial(haversine_meters(
            gps.lat, gps.lon, p.lat, p.lon,
        ))
        .into(),
        lat: p.lat as f32,
        lon: p.lon as f32,
        is_favorite: store.is_favorite(p.lat, p.lon),
    };

    let favs: Vec<MapSavedPlaceItem> = store.favorites.iter().map(to_item).collect();
    let recs: Vec<MapSavedPlaceItem> = store.recents.iter().map(to_item).collect();
    g.set_saved_favorites(ModelRc::from(Rc::new(VecModel::from(favs))));
    g.set_saved_recents(ModelRc::from(Rc::new(VecModel::from(recs))));

    if g.get_has_dropped_pin() {
        let plat = f64::from(g.get_pin_lat());
        let plon = f64::from(g.get_pin_lon());
        g.set_pin_is_favorite(store.is_favorite(plat, plon));
    }
}

fn sync_dropped_pin_to_slint(ui: &AppWindow, pin: Option<&DroppedPin>, store: &PlacesStore) {
    let g = ui.global::<Gx470MapState>();
    match pin {
        Some(p) => {
            g.set_has_dropped_pin(true);
            g.set_pin_name(p.name.clone().into());
            g.set_pin_subtitle(p.subtitle.clone().into());
            g.set_pin_distance(ActiveRoute::format_distance_imperial(p.distance_m).into());
            g.set_pin_lat(p.lat as f32);
            g.set_pin_lon(p.lon as f32);
            g.set_pin_is_favorite(store.is_favorite(p.lat, p.lon));
            g.set_pin_resolving(p.resolving);
        }
        None => {
            g.set_has_dropped_pin(false);
            g.set_pin_name("".into());
            g.set_pin_subtitle("".into());
            g.set_pin_distance("".into());
            g.set_pin_is_favorite(false);
            g.set_pin_resolving(false);
        }
    }
}

fn sync_ytm_to_slint(ui: &AppWindow, snap: &YtmSnapshot) {
    YTM_LAST_SNAPSHOT.with_borrow_mut(|slot| {
        *slot = Some(snap.clone());
    });

    let g = ui.global::<Gx470YtmState>();
    let dark = ui.global::<GxTheme>().get_dark();
    g.set_connected(snap.connected);
    g.set_video_id(snap.now_playing.video_id.clone().into());
    g.set_title(snap.now_playing.title.clone().into());
    g.set_artist(snap.now_playing.artist.clone().into());
    g.set_album(snap.now_playing.album.clone().into());
    g.set_playlist(snap.now_playing.playlist.clone().into());
    g.set_playing(snap.now_playing.playing);
    g.set_liked(snap.now_playing.liked);
    g.set_shuffle(snap.now_playing.shuffle);
    g.set_repeat_mode(snap.now_playing.repeat_mode.as_i32());
    g.set_source_label(snap.source_label.clone().into());
    g.set_search_loading(snap.search_loading);
    g.set_search_filter(snap.search_filter.as_i32());
    g.set_signed_in(snap.signed_in);
    g.set_account_name(snap.account_name.clone().into());
    g.set_auth_in_progress(snap.auth_in_progress);
    g.set_auth_status(snap.auth_status.clone().into());
    g.set_has_saved_profile(snap.has_saved_profile);

    let (hero_img, hero_has_art, art_accent) = cached_ytm_art(&snap.now_playing.artwork_url);
    g.set_artwork(hero_img);
    g.set_has_artwork(hero_has_art);
    let accent = art_accent.unwrap_or(snap.now_playing.accent_rgb);
    let glow_alpha = if dark { 68 } else { 42 };
    let border_alpha = if dark { 115 } else { 85 };
    g.set_accent_glow(Color::from_argb_u8(glow_alpha, accent[0], accent[1], accent[2]));
    g.set_accent_border(Color::from_argb_u8(
        border_alpha,
        accent[0],
        accent[1],
        accent[2],
    ));

    let dur = snap.now_playing.duration_sec;
    let elapsed = snap.now_playing.elapsed_sec.min(dur.max(snap.now_playing.elapsed_sec));
    let progress = if dur > 0 {
        (elapsed as f32 / dur as f32).clamp(0.0, 1.0)
    } else {
        0.0
    };
    g.set_progress(progress);
    g.set_elapsed_text(YtmSnapshot::format_clock(elapsed).into());
    let rem = dur.saturating_sub(elapsed);
    g.set_remaining_text(format!("-{}", YtmSnapshot::format_clock(rem)).into());
    g.set_active_queue_index(i32::try_from(snap.active_queue_index).unwrap_or(0));

    let map_playlists = |items: &[gx470_runtime::ytm::YtmPlaylist]| -> Vec<YtmPlaylistItem> {
        items
            .iter()
            .map(|p| {
                let (artwork, has_artwork, _) = cached_ytm_art(&p.artwork_url);
                YtmPlaylistItem {
                    id: p.id.clone().into(),
                    browse_id: p.browse_id.clone().into(),
                    title: p.title.clone().into(),
                    subtitle: p.subtitle.clone().into(),
                    artwork,
                    has_artwork,
                    pinned: p.pinned,
                }
            })
            .collect()
    };

    let map_tracks = |items: &[gx470_runtime::ytm::YtmTrack]| -> Vec<YtmTrackItem> {
        items
            .iter()
            .map(|t| {
                let (artwork, has_artwork, _) = cached_ytm_art(&t.artwork_url);
                YtmTrackItem {
                    id: t.id.clone().into(),
                    title: t.title.clone().into(),
                    artist: t.artist.clone().into(),
                    album: t.album.clone().into(),
                    duration: t.duration.clone().into(),
                    artwork,
                    has_artwork,
                    liked: t.liked,
                }
            })
            .collect()
    };

    g.set_playlists(ModelRc::from(Rc::new(VecModel::from(map_playlists(
        &snap.playlists,
    )))));
    g.set_queue(ModelRc::from(Rc::new(VecModel::from(map_tracks(
        &snap.queue,
    )))));
    g.set_search_results(ModelRc::from(Rc::new(VecModel::from(map_tracks(
        &snap.search_results,
    )))));
    g.set_search_playlists(ModelRc::from(Rc::new(VecModel::from(map_playlists(
        &snap.search_playlists,
    )))));
    let suggestions: Vec<SharedString> = snap
        .search_suggestions
        .iter()
        .map(|s| s.clone().into())
        .collect();
    g.set_search_suggestions(ModelRc::from(Rc::new(VecModel::from(suggestions))));
    g.set_recent_tracks(ModelRc::from(Rc::new(VecModel::from(map_tracks(
        &snap.recent_tracks,
    )))));
    let recent_searches: Vec<SharedString> = snap
        .recent_searches
        .iter()
        .map(|s| s.clone().into())
        .collect();
    g.set_recent_searches(ModelRc::from(Rc::new(VecModel::from(recent_searches))));
}

fn filter_comms_contacts(
    contacts: &[gx470_runtime::comms::Contact],
    query: &str,
) -> Vec<CommsContactItem> {
    let trimmed = query.trim();
    let q_lower = trimmed.to_ascii_lowercase();
    let q_digits = normalize_digits(trimmed);
    contacts
        .iter()
        .filter(|c| {
            if q_lower.is_empty() {
                return true;
            }
            c.name.to_ascii_lowercase().contains(&q_lower)
                || c.phone_number.to_ascii_lowercase().contains(&q_lower)
                || (!q_digits.is_empty() && normalize_digits(&c.phone_number).contains(&q_digits))
        })
        .map(|c| CommsContactItem {
            id: c.id.clone().into(),
            name: c.name.clone().into(),
            phone_number: c.phone_number.clone().into(),
            label: c.label.clone().into(),
            initials: c.initials.clone().into(),
            avatar_hue: i32::from(c.avatar_hue),
            favorite: c.favorite,
        })
        .collect()
}

fn sync_comms_to_slint(ui: &AppWindow, snap: &CommsSnapshot) {
    COMMS_LAST_SNAPSHOT.with_borrow_mut(|slot| {
        *slot = Some(snap.clone());
    });
    let g = ui.global::<Gx470CommsState>();
    g.set_bridge_status(snap.bridge_status_text.clone().into());
    g.set_bridge_detail(snap.bridge_detail.clone().into());
    g.set_bridge_online(!matches!(snap.bridge_mode, BridgeMode::Offline));
    g.set_bridge_connecting(snap.bridge_connecting);
    g.set_bt_map_enabled(snap.settings.bt_map_enabled);
    if !g.get_settings_keyboard_open() {
        g.set_gmessages_url(snap.settings.gmessages_url.clone().into());
    }
    g.set_unread_total(i32::try_from(snap.unread_total).unwrap_or(0));
    g.set_auto_read_incoming(snap.settings.auto_read_incoming);
    g.set_hfp_device_name(snap.settings.hfp_device_name.clone().into());
    g.set_hfp_connected(snap.settings.hfp_connected);
    g.set_hfp_battery_pct(i32::from(snap.settings.hfp_battery_pct.unwrap_or(0)));
    g.set_voice_reply_active(snap.voice_reply_thread_id.is_some());
    g.set_voice_reply_contact(snap.voice_reply_contact.clone().into());

    let thread_items: Vec<CommsThreadItem> = snap
        .threads
        .iter()
        .map(|t| {
            let preview = t
                .messages
                .last()
                .map(|m| {
                    if m.outgoing {
                        format!("You: {}", m.body)
                    } else {
                        m.body.clone()
                    }
                })
                .unwrap_or_default();
            CommsThreadItem {
                id: t.id.clone().into(),
                contact_name: t.contact_name.clone().into(),
                phone_number: t.phone_number.clone().into(),
                initials: t.initials.clone().into(),
                avatar_hue: i32::from(t.avatar_hue),
                transport: t.transport.label().into(),
                preview: preview.into(),
                time_label: t.last_time_label.clone().into(),
                unread_count: i32::try_from(t.unread_count).unwrap_or(0),
            }
        })
        .collect();
    g.set_threads(ModelRc::from(Rc::new(VecModel::from(thread_items))));

    let sel_tid = g.get_selected_thread_id().to_string();
    if !sel_tid.is_empty() {
        if let Some(t) = snap.threads.iter().find(|t| t.id == sel_tid) {
            g.set_selected_contact_name(t.contact_name.clone().into());
            g.set_selected_contact_phone(t.phone_number.clone().into());
            g.set_selected_contact_initials(t.initials.clone().into());
            g.set_selected_contact_hue(i32::from(t.avatar_hue));
            g.set_selected_transport(t.transport.label().into());
            let msgs: Vec<CommsMessageItem> = t
                .messages
                .iter()
                .map(|m| CommsMessageItem {
                    id: m.id.clone().into(),
                    sender_name: m.sender_name.clone().into(),
                    outgoing: m.outgoing,
                    body: m.body.clone().into(),
                    time_label: m.time_label.clone().into(),
                    transport: m.transport.label().into(),
                    delivery: m.delivery.label().into(),
                })
                .collect();
            g.set_active_messages(ModelRc::from(Rc::new(VecModel::from(msgs))));
        } else {
            g.set_selected_thread_id("".into());
            g.set_active_messages(ModelRc::from(Rc::new(
                VecModel::<CommsMessageItem>::default(),
            )));
        }
    } else {
        g.set_active_messages(ModelRc::from(Rc::new(
            VecModel::<CommsMessageItem>::default(),
        )));
    }

    let query = g.get_contact_query().to_string();
    let filtered_contacts = filter_comms_contacts(&snap.contacts, &query);
    g.set_contacts(ModelRc::from(Rc::new(VecModel::from(filtered_contacts))));

    let favorites: Vec<CommsContactItem> = snap
        .contacts
        .iter()
        .filter(|c| c.favorite)
        .map(|c| CommsContactItem {
            id: c.id.clone().into(),
            name: c.name.clone().into(),
            phone_number: c.phone_number.clone().into(),
            label: c.label.clone().into(),
            initials: c.initials.clone().into(),
            avatar_hue: i32::from(c.avatar_hue),
            favorite: c.favorite,
        })
        .collect();
    g.set_favorite_contacts(ModelRc::from(Rc::new(VecModel::from(favorites))));

    let recents: Vec<CommsCallRecordItem> = snap
        .recent_calls
        .iter()
        .map(|r| CommsCallRecordItem {
            id: r.id.clone().into(),
            contact_name: r.contact_name.clone().into(),
            phone_number: r.phone_number.clone().into(),
            initials: r.initials.clone().into(),
            avatar_hue: i32::from(r.avatar_hue),
            direction: r.direction.as_str().into(),
            time_label: r.time_label.clone().into(),
            duration_label: r.duration_label.clone().into(),
        })
        .collect();
    g.set_recent_calls(ModelRc::from(Rc::new(VecModel::from(recents))));

    if let Some(ref call) = snap.active_call {
        g.set_call_phase(call.phase.as_i32());
        g.set_call_name(call.contact_name.clone().into());
        g.set_call_number(call.phone_number.clone().into());
        g.set_call_label(call.phone_label.clone().into());
        g.set_call_initials(call.initials.clone().into());
        g.set_call_hue(i32::from(call.avatar_hue));
        let dur = format_call_duration(call.duration_secs);
        g.set_call_duration_text(dur.clone().into());
        let status_text = match call.phase {
            CallPhase::Incoming => "Incoming call".to_string(),
            CallPhase::Dialing => "Dialing…".to_string(),
            CallPhase::Active => {
                if call.muted {
                    format!("Muted · {dur}")
                } else {
                    format!("Connected · {dur}")
                }
            }
            CallPhase::Held => format!("On Hold · {dur}"),
            CallPhase::Idle => String::new(),
        };
        g.set_call_status_text(status_text.into());
        g.set_call_muted(call.muted);
        g.set_call_car_audio(call.audio_route == AudioRoute::CarSpeaker);
        g.set_call_dtmf_digits(call.dtmf_digits.clone().into());
        g.set_call_minimized(call.minimized);
    } else {
        g.set_call_phase(0);
        g.set_call_name("".into());
        g.set_call_number("".into());
        g.set_call_label("".into());
        g.set_call_initials("".into());
        g.set_call_hue(0);
        g.set_call_status_text("".into());
        g.set_call_duration_text("00:00".into());
        g.set_call_muted(false);
        g.set_call_car_audio(true);
        g.set_call_keypad_open(false);
        g.set_call_dtmf_digits("".into());
        g.set_call_minimized(false);
    }

    if let Some(ref toast) = snap.incoming_toast {
        g.set_toast_visible(true);
        g.set_toast_thread_id(toast.thread_id.clone().into());
        g.set_toast_sender(toast.sender_name.clone().into());
        g.set_toast_initials(toast.initials.clone().into());
        g.set_toast_hue(i32::from(toast.avatar_hue));
        g.set_toast_transport(toast.transport.label().into());
        g.set_toast_body(toast.body.clone().into());
        g.set_toast_reading(toast.reading_aloud);
    } else {
        g.set_toast_visible(false);
        g.set_toast_thread_id("".into());
        g.set_toast_sender("".into());
        g.set_toast_initials("".into());
        g.set_toast_hue(0);
        g.set_toast_transport("RCS".into());
        g.set_toast_body("".into());
        g.set_toast_reading(false);
    }
}

fn build_saved_markers(store: &PlacesStore) -> Vec<SavedMapMarker> {
    let mut out = Vec::with_capacity(2 + store.favorites.len());
    if let Some(ref h) = store.home {
        out.push(SavedMapMarker {
            kind: SavedMarkerKind::Home,
            lat: h.lat,
            lon: h.lon,
        });
    }
    if let Some(ref w) = store.work {
        out.push(SavedMapMarker {
            kind: SavedMarkerKind::Work,
            lat: w.lat,
            lon: w.lon,
        });
    }
    for fav in &store.favorites {
        out.push(SavedMapMarker {
            kind: SavedMarkerKind::Favorite,
            lat: fav.lat,
            lon: fav.lon,
        });
    }
    out
}

fn render_map_now(ui: &AppWindow, force: bool) {
    let show_map = ui.global::<Gx470State>().get_show_map();
    if !show_map && !force {
        return;
    }
    let scale_factor = ui.window().scale_factor();
    MAP_STATE.with_borrow_mut(|slot| {
        let Some(st) = slot else {
            return;
        };
        resize_pixmap_for_viewport(st, st.viewport.0, st.viewport.1, scale_factor);
        let now = Instant::now();
        let dt = now.duration_since(st.last_tick).as_secs_f64();
        st.last_tick = now;

        let pixmap_dims = (st.pixmap.width() as f32, st.pixmap.height() as f32);
        let moved = st.camera.tick(dt, &st.gps, pixmap_dims);
        if !moved && !st.dirty && !force {
            return;
        }
        st.dirty = false;
        st.last_render = now;

        let mut alt_refs: Vec<(&ActiveRoute, &RouteIndex)> = Vec::new();
        let (route_ref, index_ref, closest_idx) = if let Some(ref r) = st.active_route {
            (
                Some(r.as_ref()),
                st.route_index.as_deref(),
                st.closest_coord_idx,
            )
        } else if !st.preview_routes.is_empty() {
            let sel = st.preview_selected_idx.min(st.preview_routes.len() - 1);
            for (i, (r, idx)) in st.preview_routes.iter().enumerate() {
                if i != sel {
                    alt_refs.push((r.as_ref(), idx.as_ref()));
                }
            }
            (
                Some(st.preview_routes[sel].0.as_ref()),
                Some(st.preview_routes[sel].1.as_ref()),
                0,
            )
        } else {
            (None, None, 0)
        };

        let saved_markers = build_saved_markers(&st.places);
        let img = render_map_image(
            &mut st.pixmap,
            &st.camera,
            &st.tiles,
            &st.rt,
            st.layer,
            st.dark,
            route_ref,
            index_ref,
            &alt_refs,
            closest_idx,
            &saved_markers,
            st.dropped_pin,
        );

        let g = ui.global::<Gx470MapState>();
        g.set_map_frame(img);
        g.set_has_map_frame(true);
        g.set_follow_gps(matches!(
            st.camera.mode,
            CameraMode::Follow3D | CameraMode::FollowNorth2D
        ));
        g.set_is_3d(st.camera.target_tilt > 0.1);
        g.set_route_overview(st.camera.mode == CameraMode::RouteOverview);
    });
}

fn map_pixmap_scale(st: &MapRendererState) -> (f32, f32, f32, f32) {
    let bw = st.pixmap.width() as f32;
    let bh = st.pixmap.height() as f32;
    (bw, bh, bw / st.viewport.0.max(1.0), bh / st.viewport.1.max(1.0))
}

pub(crate) fn map_multitouch_begin(ui: &AppWindow) {
    let map_st = ui.global::<Gx470MapState>();
    map_st.set_layers_open(false);
    map_st.set_steps_open(false);
    map_st.set_voice_listening(false);
    MAP_STATE.with_borrow_mut(|slot| {
        if let Some(st) = slot {
            st.multitouch_active = true;
            st.suppress_single_pan_until_up = true;
            st.camera.dragging = true;
            st.camera.vel_x = 0.0;
            st.camera.vel_y = 0.0;
            st.drag_prev = None;
            st.press_origin = None;
            st.press_moved = true;
            st.press_seq = st.press_seq.wrapping_add(1);
        }
    });
}

pub(crate) fn map_multitouch_pinch_rotate(
    from_a: (f32, f32),
    from_b: (f32, f32),
    to_a: (f32, f32),
    to_b: (f32, f32),
    rotation_delta_deg: Option<f64>,
) {
    MAP_STATE.with_borrow_mut(|slot| {
        if let Some(st) = slot {
            let (bw, bh, sx, sy) = map_pixmap_scale(st);
            st.camera.pinch_rotate_pan(
                (from_a.0 * sx, from_a.1 * sy),
                (from_b.0 * sx, from_b.1 * sy),
                (to_a.0 * sx, to_a.1 * sy),
                (to_b.0 * sx, to_b.1 * sy),
                rotation_delta_deg,
                bw,
                bh,
            );
            st.dirty = true;
        }
    });
}

pub(crate) fn map_multitouch_pan(from: (f32, f32), to: (f32, f32)) {
    MAP_STATE.with_borrow_mut(|slot| {
        if let Some(st) = slot {
            let (bw, bh, sx, sy) = map_pixmap_scale(st);
            st.camera
                .pan_from_to(from.0 * sx, from.1 * sy, to.0 * sx, to.1 * sy, bw, bh);
            st.dirty = true;
        }
    });
}

pub(crate) fn map_multitouch_end(ui: &AppWindow, clear_single_suppress: bool) {
    MAP_STATE.with_borrow_mut(|slot| {
        if let Some(st) = slot {
            st.multitouch_active = false;
            st.camera.dragging = false;
            st.camera.vel_x = 0.0;
            st.camera.vel_y = 0.0;
            st.drag_prev = None;
            st.press_origin = None;
            if clear_single_suppress {
                st.suppress_single_pan_until_up = false;
            }
            st.dirty = true;
        }
    });
    render_map_now(ui, false);
}

/// Computes the backing map pixmap dimensions for a logical viewport size and window
/// scale factor, keeping physical-resolution framing invariant as UI scale changes.
pub(crate) fn pixmap_dimensions_for_viewport(
    lw: f32,
    lh: f32,
    scale_factor: f32,
) -> Option<(u32, u32)> {
    if lw < 20.0 || lh < 20.0 {
        return None;
    }
    let scale = scale_factor.clamp(1.0, 4.0);
    let mut tw = f64::from(lw * scale);
    let mut th = f64::from(lh * scale);
    if tw > 1080.0 {
        let r = 1080.0 / tw;
        tw *= r;
        th *= r;
    }
    if th > 1600.0 {
        let r = 1600.0 / th;
        tw *= r;
        th *= r;
    }
    let target_w = (tw.round() as u32).clamp(320, 1080);
    let target_h = (th.round() as u32).clamp(240, 1600);
    Some((target_w, target_h))
}

fn resize_pixmap_for_viewport(st: &mut MapRendererState, lw: f32, lh: f32, scale_factor: f32) {
    let Some((target_w, target_h)) = pixmap_dimensions_for_viewport(lw, lh, scale_factor) else {
        return;
    };
    st.viewport = (lw, lh);
    if st.pixmap.width() != target_w || st.pixmap.height() != target_h {
        if let Some(pm) = Pixmap::new(target_w, target_h) {
            st.pixmap = pm;
            st.dirty = true;
        }
    }
}

fn apply_runtime_event(ui: &AppWindow, ev: RuntimeUiEvent) {
    match ev {
        RuntimeUiEvent::GpsUpdated(fix) => {
            sync_gps_to_slint(ui, &fix);
            let route_info = MAP_STATE.with_borrow_mut(|slot| {
                if let Some(st) = slot {
                    if !st.camera_snapped_gps && fix.has_fix() && st.camera.mode == CameraMode::Follow3D {
                        st.camera.snap_follow_3d(&fix);
                        st.camera_snapped_gps = true;
                    }
                    let pose_changed = (st.gps.lat - fix.lat).abs() > 1e-7
                        || (st.gps.lon - fix.lon).abs() > 1e-7
                        || st.gps.heading_deg != fix.heading_deg;
                    st.gps = fix.clone();
                    if pose_changed {
                        st.dirty = true;
                    }
                    return st.active_route.as_ref().map(|r| {
                        (
                            r.clone(),
                            st.route_index.clone(),
                            st.closest_coord_idx,
                            st.last_upcoming_step_idx,
                        )
                    });
                }
                None
            });
            if let Some((route, route_index, prev_closest, mut last_step)) = route_info {
                let queued = runtime_slot()
                    .lock()
                    .ok()
                    .and_then(|g| g.as_ref().and_then(|h| h.queued_destination()));
                let out = sync_route_to_slint(
                    ui,
                    Some(route.as_ref()),
                    route_index.as_deref(),
                    &queued,
                    &fix,
                    prev_closest,
                    &mut last_step,
                    false,
                );
                MAP_STATE.with_borrow_mut(|slot| {
                    if let Some(st) = slot {
                        st.closest_coord_idx = out.closest_idx;
                        st.last_upcoming_step_idx = last_step;
                        st.camera.set_nav_dynamics(
                            fix.speed_mph(),
                            out.next_turn_dist_m,
                            out.next_turn_is_maneuver,
                            out.snapped,
                        );
                    }
                });
            } else {
                MAP_STATE.with_borrow_mut(|slot| {
                    if let Some(st) = slot {
                        st.camera
                            .set_nav_dynamics(fix.speed_mph(), None, false, None);
                    }
                });
            }
        }
        RuntimeUiEvent::MapStateChanged {
            connected: _,
            has_pmtiles: _,
            layer,
            pitch: _,
            follow: _,
            zoom: _,
        } => {
            ui.global::<Gx470MapState>().set_layer(layer.as_str().into());
            MAP_STATE.with_borrow_mut(|slot| {
                if let Some(st) = slot {
                    st.layer = layer;
                    st.dirty = true;
                }
            });
            render_map_now(ui, false);
        }
        RuntimeUiEvent::RouteUpdated {
            active_route,
            queued_dest,
            queue_len: _,
        } => {
            let route_arc = active_route.map(Arc::new);
            let index_arc = route_arc.as_ref().map(|r| Arc::new(RouteIndex::build(r)));
            let gps = MAP_STATE
                .with_borrow(|slot| slot.as_ref().map(|s| s.gps.clone()))
                .unwrap_or_default();
            let mut last_step = None;
            let out = sync_route_to_slint(
                ui,
                route_arc.as_deref(),
                index_arc.as_deref(),
                &queued_dest,
                &gps,
                0,
                &mut last_step,
                true,
            );
            if route_arc.is_some() {
                let g = ui.global::<Gx470MapState>();
                g.set_preview_open(false);
                g.set_route_arrived(false);
                g.set_arrived_dest("".into());
            }
            MAP_STATE.with_borrow_mut(|slot| {
                if let Some(st) = slot {
                    if route_arc.is_some() {
                        st.preview_routes.clear();
                        st.preview_sig = None;
                    }
                    st.active_route = route_arc;
                    st.route_index = index_arc;
                    st.closest_coord_idx = out.closest_idx;
                    st.last_upcoming_step_idx = last_step;
                    st.camera.set_nav_dynamics(
                        gps.speed_mph(),
                        out.next_turn_dist_m,
                        out.next_turn_is_maneuver,
                        out.snapped,
                    );
                    st.dirty = true;
                }
            });
            render_map_now(ui, false);
        }
        RuntimeUiEvent::RoutePreviewUpdated {
            routes,
            selected_idx,
            waypoints,
            options,
        } => {
            let indexed: Vec<(Arc<ActiveRoute>, Arc<RouteIndex>)> = routes
                .into_iter()
                .map(|r| {
                    let r_arc = Arc::new(r);
                    let idx_arc = Arc::new(RouteIndex::build(&r_arc));
                    (r_arc, idx_arc)
                })
                .collect();

            let g = ui.global::<Gx470MapState>();
            g.set_avoid_tolls(options.avoid_tolls);
            g.set_avoid_highways(options.avoid_highways);
            let wp_items: Vec<MapWaypointItem> = waypoints
                .iter()
                .enumerate()
                .map(|(i, wp)| MapWaypointItem {
                    idx: i as i32,
                    name: wp.name.clone().into(),
                })
                .collect();
            g.set_preview_waypoints(ModelRc::from(Rc::new(VecModel::from(wp_items))));

            let new_sig = indexed.first().map(|(r, _)| {
                (
                    r.destination_name.clone(),
                    indexed.len(),
                    waypoints.len(),
                    r.distance_m.round() as u32,
                )
            });

            if indexed.is_empty() {
                g.set_preview_open(false);
                g.set_preview_dest("".into());
                g.set_preview_routes(ModelRc::from(Rc::new(
                    VecModel::<MapAltRouteItem>::default(),
                )));
            } else {
                let sel = selected_idx.min(indexed.len() - 1);
                g.set_preview_open(true);
                g.set_preview_dest(indexed[sel].0.destination_name.clone().into());
                let best_eta = indexed
                    .iter()
                    .map(|(r, _)| r.eta_minutes)
                    .min()
                    .unwrap_or(0);
                let items: Vec<MapAltRouteItem> = indexed
                    .iter()
                    .enumerate()
                    .map(|(i, (r, _))| {
                        let base_label = if r.is_offline {
                            "Offline direct path".to_string()
                        } else if !r.summary.is_empty() {
                            let raw = r.summary.trim();
                            let s = raw
                                .strip_prefix("Via ")
                                .or_else(|| raw.strip_prefix("via "))
                                .unwrap_or(raw);
                            format!("via {s}")
                        } else {
                            format!("Route {}", i + 1)
                        };
                        let label = if r.has_tolls && !base_label.contains("Toll") {
                            format!("{base_label} · Tolls")
                        } else {
                            base_label
                        };
                        let diff_min = r.eta_minutes.saturating_sub(best_eta);
                        let delta = if r.is_offline {
                            "Direct".to_string()
                        } else if i == 0 || diff_min == 0 {
                            if r.has_tolls && options.avoid_tolls {
                                "Toll".to_string()
                            } else {
                                "Best".to_string()
                            }
                        } else {
                            format!("+{diff_min} min")
                        };
                        let (tr_sev, tr_lbl) = r.traffic_badge();
                        MapAltRouteItem {
                            idx: i as i32,
                            label: label.into(),
                            eta: r.eta_label().into(),
                            distance: r.distance_label().into(),
                            delta: delta.into(),
                            traffic_label: tr_lbl.into(),
                            traffic_severity: tr_sev.into(),
                            selected: i == sel,
                            has_tolls: r.has_tolls,
                            has_highways: r.has_highways,
                            offline: r.is_offline,
                        }
                    })
                    .collect();
                g.set_preview_routes(ModelRc::from(Rc::new(VecModel::from(items))));
            }

            MAP_STATE.with_borrow_mut(|slot| {
                if let Some(st) = slot {
                    let should_fit = !indexed.is_empty()
                        && (new_sig != st.preview_sig
                            || st.camera.mode != CameraMode::RouteOverview);
                    if should_fit {
                        let boxes: Vec<(f64, f64, f64, f64)> = indexed
                            .iter()
                            .map(|(_, idx)| (idx.min_wx, idx.max_wx, idx.min_wy, idx.max_wy))
                            .collect();
                        let bw = st.pixmap.width() as f32;
                        let bh = st.pixmap.height() as f32;
                        st.camera.fit_routes_bounds(&boxes, bw, bh, 0.08, 0.52);
                    }
                    st.preview_routes = indexed;
                    st.preview_selected_idx = selected_idx;
                    st.preview_sig = new_sig;
                    st.dirty = true;
                }
            });
            render_map_now(ui, false);
        }
        RuntimeUiEvent::SearchResultsUpdated(places) => {
            let store = MAP_STATE.with_borrow_mut(|slot| {
                if let Some(st) = slot {
                    st.last_search_places = places.clone();
                    st.places.clone()
                } else {
                    PlacesStore::seeded_default()
                }
            });
            sync_search_results_to_slint(ui, &places, &store);
        }
        RuntimeUiEvent::PlacesUpdated(store) => {
            let (gps, last_places) = MAP_STATE.with_borrow_mut(|slot| {
                if let Some(st) = slot {
                    st.places = store.clone();
                    (st.gps.clone(), st.last_search_places.clone())
                } else {
                    (GpsFix::default(), Vec::new())
                }
            });
            sync_places_to_slint(ui, &store, &gps);
            if !last_places.is_empty() {
                sync_search_results_to_slint(ui, &last_places, &store);
            }
        }
        RuntimeUiEvent::DroppedPinUpdated(pin) => {
            let store = MAP_STATE.with_borrow_mut(|slot| {
                if let Some(st) = slot {
                    st.dropped_pin = pin.as_ref().map(|p| (p.lat, p.lon));
                    st.dirty = true;
                    st.places.clone()
                } else {
                    PlacesStore::seeded_default()
                }
            });
            sync_dropped_pin_to_slint(ui, pin.as_ref(), &store);
            render_map_now(ui, false);
        }
        RuntimeUiEvent::SearchBusy(busy) => {
            ui.global::<Gx470MapState>().set_search_busy(busy);
        }
        RuntimeUiEvent::RouteCalculating(dest) => {
            let g = ui.global::<Gx470MapState>();
            g.set_route_calculating(dest.is_some());
            g.set_route_calculating_dest(dest.unwrap_or_default().into());
        }
        RuntimeUiEvent::Rerouting(on) => {
            ui.global::<Gx470MapState>().set_rerouting(on);
        }
        RuntimeUiEvent::RouteArrived {
            destination_name, ..
        } => {
            let g = ui.global::<Gx470MapState>();
            g.set_rerouting(false);
            g.set_route_arrived(true);
            g.set_arrived_dest(destination_name.into());
        }
        RuntimeUiEvent::WaypointReached {
            name,
            remaining_stops,
        } => {
            let msg = if remaining_stops == 0 {
                format!("Reached stop · {name}")
            } else {
                format!("Reached stop · {name} ({remaining_stops} left)")
            };
            ui.global::<Gx470MapState>().set_waypoint_toast(msg.into());
            let weak = ui.as_weak();
            Timer::single_shot(Duration::from_secs(4), move || {
                if let Some(ui) = weak.upgrade() {
                    ui.global::<Gx470MapState>().set_waypoint_toast("".into());
                }
            });
        }
        RuntimeUiEvent::YtmUpdated(snap) => sync_ytm_to_slint(ui, &snap),
        RuntimeUiEvent::YtmArtworkReady {
            url,
            width,
            height,
            rgba,
            accent_rgb,
        } => {
            if width > 0
                && height > 0
                && rgba.len() == (width as usize) * (height as usize) * 4
            {
                let buf = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&rgba, width, height);
                let img = slint::Image::from_rgba8(buf);
                YTM_ART_CACHE.with_borrow_mut(|cache| {
                    if cache.len() >= 96 && !cache.contains_key(&url) {
                        cache.clear();
                    }
                    cache.insert(url, (img, accent_rgb));
                });
                let last = YTM_LAST_SNAPSHOT.with_borrow(|slot| slot.clone());
                if let Some(snap) = last {
                    sync_ytm_to_slint(ui, &snap);
                }
            }
        }
        RuntimeUiEvent::VoiceModeChanged(mode) => {
            ui.global::<Gx470MapState>()
                .set_voice_mode(mode.as_str().into());
        }
        RuntimeUiEvent::VoicePrompt { text, .. } => {
            let g = ui.global::<Gx470MapState>();
            g.set_voice_prompt(text.into());
            let seq = VOICE_PROMPT_SEQ.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
            let weak = ui.as_weak();
            Timer::single_shot(Duration::from_millis(4500), move || {
                if VOICE_PROMPT_SEQ.load(Ordering::Relaxed) == seq
                    && let Some(ui) = weak.upgrade()
                {
                    ui.global::<Gx470MapState>().set_voice_prompt("".into());
                }
            });
        }
        RuntimeUiEvent::VoiceListeningChanged { listening, status } => {
            let status_s: SharedString = status.into();
            let g = ui.global::<Gx470MapState>();
            g.set_voice_listening(listening);
            g.set_voice_status(status_s.clone());
            let yg = ui.global::<Gx470YtmState>();
            yg.set_voice_listening(listening);
            yg.set_voice_status(status_s);
        }
        RuntimeUiEvent::CommsUpdated(snap) => sync_comms_to_slint(ui, &snap),
    }
}

pub fn wire(ui: &AppWindow, rt: &tokio::runtime::Handle, preview: bool) -> RuntimeHandle {
    let mut cfg = BridgeConfig::default();
    if let Ok(addr) = std::env::var("GX470_HTTP_ADDR")
        && !addr.is_empty()
    {
        cfg.http_addr = addr;
    }
    if let Ok(addr) = std::env::var("GX470_WS_ADDR")
        && !addr.is_empty()
    {
        cfg.ws_addr = addr;
    }
    if let Ok(dir) = std::env::var("GX470_PMTILES_DIR")
        && !dir.is_empty()
    {
        cfg.pmtiles_dir = PathBuf::from(dir);
    }
    if let Ok(path) = std::env::var("GX470_PLACES_PATH")
        && !path.is_empty()
    {
        cfg.places_path = PathBuf::from(path);
    }
    if let Ok(path) = std::env::var("GX470_YTM_STORE_PATH")
        && !path.is_empty()
    {
        cfg.ytm_store_path = PathBuf::from(path);
    }
    if let Ok(path) = std::env::var("GX470_CHROMIUM_PROFILE")
        && !path.is_empty()
    {
        cfg.chromium_profile_dir = PathBuf::from(path);
    }
    if let Ok(addr) = std::env::var("GX470_GPSD_ADDR")
        && !addr.is_empty()
    {
        cfg.gpsd_addr = addr;
    }
    cfg.mock_gps = preview || std::env::var("GX470_GPS_MOCK").is_ok_and(|v| v == "1");
    cfg.livi_telemetry_addr = if preview {
        None
    } else {
        match std::env::var("GX470_LIVI_TELEMETRY_ADDR") {
            Ok(v) if v.is_empty() => None,
            Ok(v) => Some(v),
            Err(_) => Some("127.0.0.1:4000".to_string()),
        }
    };

    let handle = gx470_runtime::bridge::start(rt, cfg);
    if let Ok(mut guard) = runtime_slot().lock() {
        *guard = Some(handle.clone());
    }

    let init_gps = handle.current_gps();
    let tiles = handle.tile_cache();
    let init_scale = ui.window().scale_factor().clamp(1.0, 4.0);
    let init_w = (540.0 * init_scale).round().clamp(320.0, 1080.0) as u32;
    let init_h = (740.0 * init_scale).round().clamp(240.0, 1600.0) as u32;
    let initial_pixmap = Pixmap::new(init_w, init_h).expect("initial map pixmap");
    let initial_dark = ui.global::<GxTheme>().get_dark();
    let mut initial_cam = MapCamera::default();
    let camera_snapped_gps = if init_gps.has_fix() {
        initial_cam.snap_follow_3d(&init_gps);
        true
    } else {
        initial_cam.set_follow_3d(true, &init_gps);
        false
    };

    let init_route = handle.active_route().map(Arc::new);
    let init_route_index = init_route.as_ref().map(|r| Arc::new(RouteIndex::build(r)));
    let mut init_last_step = None;
    let init_outcome = sync_route_to_slint(
        ui,
        init_route.as_deref(),
        init_route_index.as_deref(),
        &handle.queued_destination(),
        &init_gps,
        0,
        &mut init_last_step,
        true,
    );
    initial_cam.set_nav_dynamics(
        init_gps.speed_mph(),
        init_outcome.next_turn_dist_m,
        init_outcome.next_turn_is_maneuver,
        init_outcome.snapped,
    );

    let init_places = handle.places_snapshot();
    sync_places_to_slint(ui, &init_places, &init_gps);

    MAP_STATE.with_borrow_mut(|slot| {
        *slot = Some(MapRendererState {
            camera: initial_cam,
            pixmap: initial_pixmap,
            tiles: tiles.clone(),
            rt: rt.clone(),
            layer: MapLayer::Vector,
            dark: initial_dark,
            gps: init_gps.clone(),
            active_route: init_route,
            route_index: init_route_index,
            preview_routes: Vec::new(),
            preview_selected_idx: 0,
            preview_sig: None,
            dropped_pin: None,
            places: init_places,
            last_search_places: Vec::new(),
            closest_coord_idx: init_outcome.closest_idx,
            last_upcoming_step_idx: init_last_step,
            dirty: true,
            viewport: (540.0, 740.0),
            last_tick: Instant::now(),
            last_render: Instant::now(),
            drag_prev: None,
            press_origin: None,
            press_moved: false,
            press_seq: 0,
            camera_snapped_gps,
            multitouch_active: false,
            suppress_single_pan_until_up: false,
        });
    });

    let map_st = ui.global::<Gx470MapState>();
    map_st.set_layer("vector".into());
    map_st.set_is_3d(true);
    map_st.set_follow_gps(true);

    sync_gps_to_slint(ui, &init_gps);
    sync_ytm_to_slint(ui, &handle.snapshot_ytm());
    sync_comms_to_slint(ui, &handle.snapshot_comms());

    // Subscribe to tile completion notifications (coalesced into 16ms frame loop)
    {
        let mut tile_rx = tiles.subscribe();
        let weak = ui.as_weak();
        let pending = Arc::new(AtomicBool::new(false));
        rt.spawn(async move {
            loop {
                match tile_rx.recv().await {
                    Ok(_) => {
                        if !pending.swap(true, Ordering::AcqRel) {
                            let p = pending.clone();
                            let w = weak.clone();
                            let _ = slint::invoke_from_event_loop(move || {
                                p.store(false, Ordering::Release);
                                if w.upgrade().is_some() {
                                    MAP_STATE.with_borrow_mut(|slot| {
                                        if let Some(st) = slot {
                                            st.dirty = true;
                                        }
                                    });
                                }
                            });
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
        });
    }

    // Subscribe to runtime events (GPS, Route, Search, YTM)
    {
        let mut rx = handle.subscribe();
        let weak = ui.as_weak();
        rt.spawn(async move {
            loop {
                match rx.recv().await {
                    Ok(ev) => {
                        let w = weak.clone();
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(ui) = w.upgrade() {
                                apply_runtime_event(&ui, ev);
                            }
                        });
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
        });
    }

    // 60fps Map animation/spring loop (idles cheaply when show-map is false)
    {
        let timer = Timer::default();
        let weak = ui.as_weak();
        timer.start(TimerMode::Repeated, Duration::from_millis(16), move || {
            if let Some(ui) = weak.upgrade() {
                render_map_now(&ui, false);
            }
        });
        MAP_TIMER.with_borrow_mut(|t| *t = Some(timer));
    }

    // Pan & Zoom gestures
    {
        let weak = ui.as_weak();
        map_st.on_viewport_resized(move |lw, lh| {
            let sf = weak
                .upgrade()
                .map(|ui| ui.window().scale_factor())
                .unwrap_or(1.0);
            MAP_STATE.with_borrow_mut(|slot| {
                if let Some(st) = slot {
                    resize_pixmap_for_viewport(st, lw, lh, sf);
                }
            });
            if let Some(ui) = weak.upgrade() {
                render_map_now(&ui, false);
            }
        });
    }
    {
        let h = handle.clone();
        map_st.on_pan_start(move |lx, ly| {
            let seq = MAP_STATE.with_borrow_mut(|slot| {
                if let Some(st) = slot {
                    if st.multitouch_active {
                        return None;
                    }
                    st.suppress_single_pan_until_up = false;
                    st.camera.dragging = true;
                    st.camera.vel_x = 0.0;
                    st.camera.vel_y = 0.0;
                    st.drag_prev = Some((lx, ly, Instant::now()));
                    st.press_origin = Some((lx, ly));
                    st.press_moved = false;
                    st.press_seq = st.press_seq.wrapping_add(1);
                    Some(st.press_seq)
                } else {
                    None
                }
            });
            if let Some(seq) = seq {
                let h_timer = h.clone();
                Timer::single_shot(Duration::from_millis(520), move || {
                    let drop_coords = MAP_STATE.with_borrow_mut(|slot| {
                        let st = slot.as_mut()?;
                        if st.press_seq != seq || st.press_origin.is_none() || st.press_moved {
                            return None;
                        }
                        st.press_origin = None;
                        st.camera.dragging = false;
                        st.drag_prev = None;
                        let bw = st.pixmap.width() as f32;
                        let bh = st.pixmap.height() as f32;
                        let sx = lx * bw / st.viewport.0.max(1.0);
                        let sy = ly * bh / st.viewport.1.max(1.0);
                        let (wx, wy) = st.camera.screen_to_world(sx, sy, bw, bh);
                        Some(world_to_lat_lon(wx, wy))
                    });
                    if let Some((lat, lon)) = drop_coords {
                        h_timer.drop_pin(lat, lon);
                    }
                });
            }
        });
    }
    {
        map_st.on_pan_move(move |lx, ly| {
            MAP_STATE.with_borrow_mut(|slot| {
                if let Some(st) = slot {
                    if st.multitouch_active || st.suppress_single_pan_until_up {
                        return;
                    }
                    if let Some((ox, oy)) = st.press_origin
                        && (lx - ox).hypot(ly - oy) > 10.0
                    {
                        st.press_moved = true;
                    }
                    let now = Instant::now();
                    if let Some((px, py, pt)) = st.drag_prev {
                        let scale_x = st.pixmap.width() as f32 / st.viewport.0.max(1.0);
                        let scale_y = st.pixmap.height() as f32 / st.viewport.1.max(1.0);
                        let bw = st.pixmap.width() as f32;
                        let bh = st.pixmap.height() as f32;
                        st.camera.pan_from_to(
                            px * scale_x,
                            py * scale_y,
                            lx * scale_x,
                            ly * scale_y,
                            bw,
                            bh,
                        );

                        let dx = (lx - px) * scale_x;
                        let dy = (ly - py) * scale_y;
                        let dt = now.duration_since(pt).as_secs_f64().max(0.004);
                        let inst_vx = f64::from(dx) / dt;
                        let inst_vy = f64::from(dy) / dt;
                        st.camera.vel_x = st.camera.vel_x * 0.45 + inst_vx * 0.55;
                        st.camera.vel_y = st.camera.vel_y * 0.45 + inst_vy * 0.55;
                        st.dirty = true;
                    }
                    st.drag_prev = Some((lx, ly, now));
                }
            });
        });
    }
    {
        let h = handle.clone();
        let weak = ui.as_weak();
        map_st.on_pan_end(move |lx, ly| {
            enum TapAction {
                SavedPlace(SavedPlace),
                AltRoute(usize),
            }
            let tap_action = MAP_STATE.with_borrow_mut(|slot| {
                let st = slot.as_mut()?;
                if st.suppress_single_pan_until_up {
                    st.suppress_single_pan_until_up = false;
                    st.press_origin = None;
                    st.press_moved = false;
                    st.press_seq = st.press_seq.wrapping_add(1);
                    st.drag_prev = None;
                    if !st.multitouch_active {
                        st.camera.dragging = false;
                    }
                    return None;
                }
                let clean_tap = !st.press_moved && st.press_origin.is_some();
                let action = if clean_tap {
                    let bw = st.pixmap.width() as f32;
                    let bh = st.pixmap.height() as f32;
                    let tap_sx = lx * bw / st.viewport.0.max(1.0);
                    let tap_sy = ly * bh / st.viewport.1.max(1.0);
                    let hit_r = 28.0 * (bw / 540.0).clamp(0.75, 2.5);

                    let mut best_place: Option<(f32, SavedPlace)> = None;
                    for p in [st.places.home.as_ref(), st.places.work.as_ref()]
                        .into_iter()
                        .flatten()
                        .chain(st.places.favorites.iter())
                    {
                        let (wx, wy) = lat_lon_to_world(p.lat, p.lon);
                        if let Some((sx, sy)) = st.camera.world_to_screen(wx, wy, bw, bh) {
                            let d = (sx - tap_sx).hypot(sy - tap_sy);
                            if d <= hit_r
                                && best_place
                                    .as_ref()
                                    .is_none_or(|(best_d, _)| d < *best_d)
                            {
                                best_place = Some((d, p.clone()));
                            }
                        }
                    }

                    if let Some((_, place)) = best_place {
                        Some(TapAction::SavedPlace(place))
                    } else if !st.preview_routes.is_empty() {
                        let mut best_alt: Option<(f32, usize)> = None;
                        for (idx, (_, r_idx)) in st.preview_routes.iter().enumerate() {
                            if idx == st.preview_selected_idx || r_idx.world_coords.is_empty() {
                                continue;
                            }
                            let stride = (r_idx.world_coords.len() / 64).max(1);
                            for &(wx, wy) in r_idx.world_coords.iter().step_by(stride) {
                                if let Some((sx, sy)) = st.camera.world_to_screen(wx, wy, bw, bh) {
                                    let d = (sx - tap_sx).hypot(sy - tap_sy);
                                    if d <= hit_r
                                        && best_alt
                                            .as_ref()
                                            .is_none_or(|(best_d, _)| d < *best_d)
                                    {
                                        best_alt = Some((d, idx));
                                    }
                                }
                            }
                        }
                        best_alt.map(|(_, idx)| TapAction::AltRoute(idx))
                    } else {
                        None
                    }
                } else {
                    None
                };

                st.press_origin = None;
                st.press_moved = false;
                st.press_seq = st.press_seq.wrapping_add(1);
                st.camera.dragging = false;
                if let Some((_, _, pt)) = st.drag_prev
                    && pt.elapsed() > Duration::from_millis(80)
                {
                    st.camera.vel_x = 0.0;
                    st.camera.vel_y = 0.0;
                }
                st.drag_prev = None;
                st.dirty = true;
                action
            });
            match tap_action {
                Some(TapAction::SavedPlace(place)) => h.select_saved_pin(place),
                Some(TapAction::AltRoute(idx)) => h.select_preview_route(idx),
                None => {}
            }
            if let Some(ui) = weak.upgrade() {
                render_map_now(&ui, false);
            }
        });
    }
    {
        let weak = ui.as_weak();
        map_st.on_double_tap_zoom(move || {
            MAP_STATE.with_borrow_mut(|slot| {
                if let Some(st) = slot {
                    st.camera.zoom_by(1.0);
                    st.dirty = true;
                }
            });
            if let Some(ui) = weak.upgrade() {
                render_map_now(&ui, false);
            }
        });
    }
    {
        map_st.on_wheel_zoom(move |delta_y| {
            MAP_STATE.with_borrow_mut(|slot| {
                if let Some(st) = slot {
                    st.camera.zoom_by((f64::from(delta_y) * 0.004).clamp(-0.6, 0.6));
                    st.dirty = true;
                }
            });
        });
    }

    // Layer, 3D/2D, Zoom, Recenter, Overview callbacks
    {
        let h = handle.clone();
        map_st.on_set_layer(move |layer| {
            h.set_layer(MapLayer::from_str_lossy(layer.as_str()));
        });
    }
    {
        let weak = ui.as_weak();
        map_st.on_toggle_3d(move || {
            MAP_STATE.with_borrow_mut(|slot| {
                if let Some(st) = slot {
                    let next_3d = st.camera.target_tilt < 0.1;
                    st.camera.set_follow_3d(next_3d, &st.gps);
                    st.dirty = true;
                }
            });
            if let Some(ui) = weak.upgrade() {
                render_map_now(&ui, false);
            }
        });
    }
    {
        let weak = ui.as_weak();
        map_st.on_zoom_in(move || {
            MAP_STATE.with_borrow_mut(|slot| {
                if let Some(st) = slot {
                    st.camera.zoom_by(1.0);
                    st.dirty = true;
                }
            });
            if let Some(ui) = weak.upgrade() {
                render_map_now(&ui, false);
            }
        });
    }
    {
        let weak = ui.as_weak();
        map_st.on_zoom_out(move || {
            MAP_STATE.with_borrow_mut(|slot| {
                if let Some(st) = slot {
                    st.camera.zoom_by(-1.0);
                    st.dirty = true;
                }
            });
            if let Some(ui) = weak.upgrade() {
                render_map_now(&ui, false);
            }
        });
    }
    {
        let weak = ui.as_weak();
        map_st.on_recenter(move || {
            MAP_STATE.with_borrow_mut(|slot| {
                if let Some(st) = slot {
                    st.camera.recenter(&st.gps);
                    st.dirty = true;
                }
            });
            if let Some(ui) = weak.upgrade() {
                render_map_now(&ui, false);
            }
        });
    }
    {
        let weak = ui.as_weak();
        map_st.on_toggle_overview(move || {
            MAP_STATE.with_borrow_mut(|slot| {
                if let Some(st) = slot {
                    if st.camera.mode == CameraMode::RouteOverview {
                        st.camera.set_follow_3d(true, &st.gps);
                    } else if let Some(ref idx) = st.route_index {
                        let bw = st.pixmap.width() as f32;
                        let bh = st.pixmap.height() as f32;
                        st.camera
                            .fit_route_bounds(idx.min_wx, idx.max_wx, idx.min_wy, idx.max_wy, bw, bh);
                    } else if let Some(ref route) = st.active_route {
                        let bw = st.pixmap.width() as f32;
                        let bh = st.pixmap.height() as f32;
                        st.camera.fit_route(route, bw, bh);
                    }
                    st.dirty = true;
                }
            });
            if let Some(ui) = weak.upgrade() {
                render_map_now(&ui, false);
            }
        });
    }

    // Search & Route callbacks
    {
        let h = handle.clone();
        map_st.on_search_submit(move |q| {
            h.search_places(q.to_string());
        });
    }
    {
        let h = handle.clone();
        map_st.on_search_autocomplete(move |q| {
            let trimmed = q.trim();
            if trimmed.chars().count() < 2 {
                h.clear_search();
            } else {
                h.search_places_debounced(trimmed.to_string(), 200);
            }
        });
    }
    {
        let h = handle.clone();
        map_st.on_clear_search(move || {
            h.clear_search();
        });
    }
    {
        let weak = ui.as_weak();
        map_st.on_type_char(move |ch| {
            if let Some(ui) = weak.upgrade() {
                dispatch_char_key(&ui, ch);
            }
        });
    }
    {
        let h = handle.clone();
        let weak = ui.as_weak();
        map_st.on_voice_search(move || {
            let mut turn_on = true;
            if let Some(ui) = weak.upgrade() {
                let g = ui.global::<Gx470MapState>();
                turn_on = !g.get_voice_listening();
                if turn_on && g.get_search_open() {
                    g.set_keyboard_open(false);
                }
            }
            if turn_on {
                h.start_voice_listening();
            } else {
                h.cancel_voice_listening();
            }
        });
    }
    {
        let h = handle.clone();
        map_st.on_cancel_voice(move || {
            h.cancel_voice_listening();
        });
    }
    {
        let h = handle.clone();
        map_st.on_cycle_voice_mode(move || {
            h.cycle_voice_mode();
        });
    }
    {
        let h = handle.clone();
        map_st.on_submit_voice_command(move |cmd| {
            h.execute_voice_transcript(cmd.to_string());
        });
    }
    {
        let h = handle.clone();
        map_st.on_search_along_route(move |q| {
            let trimmed = q.trim();
            if trimmed.chars().count() < 2 {
                h.clear_search();
            } else {
                h.search_places_along_route_debounced(trimmed.to_string(), 200);
            }
        });
    }
    {
        let h = handle.clone();
        let weak = ui.as_weak();
        map_st.on_select_place(move |name, lat, lon| {
            h.navigate_to(name.to_string(), f64::from(lat), f64::from(lon));
            MAP_STATE.with_borrow_mut(|slot| {
                if let Some(st) = slot {
                    st.camera.set_follow_3d(true, &st.gps);
                    st.dirty = true;
                }
            });
            if let Some(ui) = weak.upgrade() {
                render_map_now(&ui, false);
            }
        });
    }
    {
        let h = handle.clone();
        let weak = ui.as_weak();
        map_st.on_preview_place(move |name, lat, lon| {
            h.preview_route(name.to_string(), f64::from(lat), f64::from(lon));
            MAP_STATE.with_borrow_mut(|slot| {
                if let Some(st) = slot {
                    st.dirty = true;
                }
            });
            if let Some(ui) = weak.upgrade() {
                render_map_now(&ui, false);
            }
        });
    }
    {
        let h = handle.clone();
        map_st.on_select_alt_route(move |idx| {
            if let Ok(i) = usize::try_from(idx) {
                h.select_preview_route(i);
            }
        });
    }
    {
        let h = handle.clone();
        let weak = ui.as_weak();
        map_st.on_start_preview(move || {
            h.start_preview_route();
            if let Some(ui) = weak.upgrade() {
                let g = ui.global::<Gx470MapState>();
                g.set_route_arrived(false);
                g.set_arrived_dest("".into());
                g.set_rerouting(false);
                g.set_waypoint_toast("".into());
            }
            MAP_STATE.with_borrow_mut(|slot| {
                if let Some(st) = slot {
                    st.preview_routes.clear();
                    st.preview_sig = None;
                    st.camera.set_follow_3d(true, &st.gps);
                    st.dirty = true;
                }
            });
            if let Some(ui) = weak.upgrade() {
                render_map_now(&ui, false);
            }
        });
    }
    {
        let h = handle.clone();
        let weak = ui.as_weak();
        map_st.on_cancel_preview(move || {
            h.cancel_preview_route();
            MAP_STATE.with_borrow_mut(|slot| {
                if let Some(st) = slot {
                    st.preview_routes.clear();
                    st.preview_sig = None;
                    st.camera.set_follow_3d(true, &st.gps);
                    st.dirty = true;
                }
            });
            if let Some(ui) = weak.upgrade() {
                render_map_now(&ui, false);
            }
        });
    }
    {
        let h = handle.clone();
        let weak = ui.as_weak();
        map_st.on_toggle_avoid_tolls(move || {
            if let Some(ui) = weak.upgrade() {
                let g = ui.global::<Gx470MapState>();
                let next = !g.get_avoid_tolls();
                g.set_avoid_tolls(next);
                h.set_route_options(RouteOptions {
                    avoid_tolls: next,
                    avoid_highways: g.get_avoid_highways(),
                });
            }
        });
    }
    {
        let h = handle.clone();
        let weak = ui.as_weak();
        map_st.on_toggle_avoid_highways(move || {
            if let Some(ui) = weak.upgrade() {
                let g = ui.global::<Gx470MapState>();
                let next = !g.get_avoid_highways();
                g.set_avoid_highways(next);
                h.set_route_options(RouteOptions {
                    avoid_tolls: g.get_avoid_tolls(),
                    avoid_highways: next,
                });
            }
        });
    }
    {
        let h = handle.clone();
        map_st.on_add_stop(move |name, lat, lon| {
            h.add_waypoint(RouteWaypoint {
                name: name.to_string(),
                lat: f64::from(lat),
                lon: f64::from(lon),
            });
        });
    }
    {
        let h = handle.clone();
        map_st.on_remove_stop(move |idx| {
            if let Ok(i) = usize::try_from(idx) {
                h.remove_waypoint(i);
            }
        });
    }
    {
        let h = handle.clone();
        let weak = ui.as_weak();
        map_st.on_quick_route(move |preset| {
            match preset.as_str() {
                "trailhead" => {
                    h.preview_route("Flagstaff Mtn Trailhead".to_string(), 39.9968, -105.3075)
                }
                "home" => {
                    if !h.navigate_home() {
                        h.preview_route("Home Garage".to_string(), 40.0255, -105.2520);
                    }
                }
                other => h.preview_route(other.to_string(), 40.0044, -105.2927),
            }
            MAP_STATE.with_borrow_mut(|slot| {
                if let Some(st) = slot {
                    st.dirty = true;
                }
            });
            if let Some(ui) = weak.upgrade() {
                render_map_now(&ui, false);
            }
        });
    }
    {
        let h = handle.clone();
        map_st.on_start_queued_route(move || h.start_queued_route());
    }
    {
        let h = handle.clone();
        map_st.on_dismiss_queued_route(move || h.dismiss_queued_route());
    }
    {
        let h = handle.clone();
        let weak = ui.as_weak();
        map_st.on_clear_route(move || {
            h.clear_route();
            if let Some(ui) = weak.upgrade() {
                let g = ui.global::<Gx470MapState>();
                g.set_route_arrived(false);
                g.set_arrived_dest("".into());
                g.set_rerouting(false);
                g.set_waypoint_toast("".into());
            }
            MAP_STATE.with_borrow_mut(|slot| {
                if let Some(st) = slot {
                    st.camera.set_follow_3d(true, &st.gps);
                    st.dirty = true;
                }
            });
            if let Some(ui) = weak.upgrade() {
                render_map_now(&ui, false);
            }
        });
    }
    {
        let h = handle.clone();
        let weak = ui.as_weak();
        map_st.on_dismiss_arrived(move || {
            h.clear_route();
            if let Some(ui) = weak.upgrade() {
                let g = ui.global::<Gx470MapState>();
                g.set_route_arrived(false);
                g.set_arrived_dest("".into());
                g.set_rerouting(false);
                g.set_waypoint_toast("".into());
            }
            MAP_STATE.with_borrow_mut(|slot| {
                if let Some(st) = slot {
                    st.camera.set_follow_3d(true, &st.gps);
                    st.dirty = true;
                }
            });
            if let Some(ui) = weak.upgrade() {
                render_map_now(&ui, false);
            }
        });
    }

    {
        let h = handle.clone();
        map_st.on_toggle_favorite(move |name, subtitle, lat, lon| {
            h.toggle_favorite(
                name.to_string(),
                subtitle.to_string(),
                f64::from(lat),
                f64::from(lon),
            );
        });
    }
    {
        let h = handle.clone();
        map_st.on_set_home_place(move |name, subtitle, lat, lon| {
            h.set_home_place(
                name.to_string(),
                subtitle.to_string(),
                f64::from(lat),
                f64::from(lon),
            );
        });
    }
    {
        let h = handle.clone();
        map_st.on_set_work_place(move |name, subtitle, lat, lon| {
            h.set_work_place(
                name.to_string(),
                subtitle.to_string(),
                f64::from(lat),
                f64::from(lon),
            );
        });
    }
    {
        let h = handle.clone();
        map_st.on_remove_favorite(move |id| h.remove_favorite(id.to_string()));
    }
    {
        let h = handle.clone();
        map_st.on_remove_recent(move |id| h.remove_recent(id.to_string()));
    }
    {
        let h = handle.clone();
        map_st.on_clear_pin(move || h.clear_dropped_pin());
    }
    {
        let h = handle.clone();
        map_st.on_navigate_home(move || {
            h.navigate_home();
        });
    }
    {
        let h = handle.clone();
        map_st.on_navigate_work(move || {
            h.navigate_work();
        });
    }

    // Optional deterministic demo mode for snapshot inspection
    match std::env::var("GX470_UI_MAP_DEMO").ok().as_deref() {
        Some("route") => {
            handle.navigate_to("Chautauqua Park".to_string(), 40.0044, -105.2927);
        }
        Some("preview") | Some("cp5-preview") => {
            handle.preview_route("Denver".to_string(), 39.7392, -104.9903);
        }
        Some("lanes") => {
            handle.navigate_to("Denver".to_string(), 39.7392, -104.9903);
        }
        Some("lanes-left") => {
            map_st.set_nav_card_dock_right(false);
            handle.navigate_to("Denver".to_string(), 39.7392, -104.9903);
        }
        Some("arrived") => {
            handle.navigate_to("Chautauqua Park".to_string(), 40.0044, -105.2927);
            let weak = ui.as_weak();
            Timer::single_shot(Duration::from_millis(1500), move || {
                if let Some(ui) = weak.upgrade() {
                    let g = ui.global::<Gx470MapState>();
                    g.set_route_active(true);
                    g.set_route_arrived(true);
                    g.set_arrived_dest("Chautauqua Park".into());
                }
            });
        }
        Some("pin") => {
            handle.drop_pin(40.0162, -105.2760);
        }
        Some("saved") => {
            map_st.set_search_mode("".into());
            map_st.set_keyboard_open(false);
            map_st.set_search_open(true);
        }
        Some("voice") => {
            handle.start_voice_listening();
        }
        Some("voice-nav") => {
            handle.navigate_to("Denver".to_string(), 39.7392, -104.9903);
            let weak = ui.as_weak();
            Timer::single_shot(Duration::from_millis(1650), move || {
                MAP_STATE.with_borrow_mut(|slot| {
                    if let Some(st) = slot
                        && let Some(route_arc) = st.active_route.as_ref()
                        && route_arc.segment_congestion.is_empty()
                    {
                        let mut updated = (**route_arc).clone();
                        let seg_count = updated.coordinates.len().saturating_sub(1);
                        if seg_count > 0 {
                            let mut cong = vec![0u8; seg_count];
                            for (i, c) in cong.iter_mut().enumerate() {
                                let p = (i * 100) / seg_count;
                                *c = if (20..38).contains(&p) {
                                    1
                                } else if (38..58).contains(&p) {
                                    2
                                } else if (58..72).contains(&p) {
                                    3
                                } else {
                                    0
                                };
                            }
                            updated.segment_congestion = cong;
                            st.active_route = Some(Arc::new(updated));
                            st.dirty = true;
                        }
                    }
                });
                if let Some(ui) = weak.upgrade() {
                    let g = ui.global::<Gx470MapState>();
                    g.set_voice_prompt("In 500 feet, turn right onto Arapahoe Ave".into());
                    render_map_now(&ui, true);
                }
            });
        }
        Some("sat") => {
            handle.set_layer(MapLayer::Satellite);
            map_st.set_layer("satellite".into());
            MAP_STATE.with_borrow_mut(|slot| {
                if let Some(st) = slot {
                    st.layer = MapLayer::Satellite;
                    st.dirty = true;
                }
            });
        }
        Some("search") => {
            map_st.set_search_open(true);
            map_st.set_search_query("Boulder".into());
            map_st.set_keyboard_open(true);
            ui.global::<Keyboard>().invoke_open(KeyboardMode::Text);
            handle.search_places("Boulder".to_string());
        }
        _ => {}
    }

    // Initial render
    render_map_now(ui, std::env::var("LIVI_UI_PAGE").as_deref() == Ok("map"));

    // YouTube Music callbacks
    let ytm_st = ui.global::<Gx470YtmState>();
    {
        let h = handle.clone();
        ytm_st.on_play_pause(move || {
            set_ytm_active(true);
            h.send_ytm_command(YtmCommand::PlayPause);
        });
    }
    {
        let h = handle.clone();
        ytm_st.on_prev(move || {
            set_ytm_active(true);
            h.send_ytm_command(YtmCommand::Prev);
        });
    }
    {
        let h = handle.clone();
        ytm_st.on_next(move || {
            set_ytm_active(true);
            h.send_ytm_command(YtmCommand::Next);
        });
    }
    {
        let h = handle.clone();
        ytm_st.on_seek(move |fraction| {
            set_ytm_active(true);
            h.send_ytm_command(YtmCommand::Seek { fraction });
        });
    }
    {
        let h = handle.clone();
        ytm_st.on_toggle_shuffle(move || {
            set_ytm_active(true);
            h.send_ytm_command(YtmCommand::ToggleShuffle);
        });
    }
    {
        let h = handle.clone();
        ytm_st.on_cycle_repeat(move || {
            set_ytm_active(true);
            h.send_ytm_command(YtmCommand::CycleRepeat);
        });
    }
    {
        let h = handle.clone();
        ytm_st.on_toggle_like(move || {
            set_ytm_active(true);
            h.send_ytm_command(YtmCommand::ToggleLike);
        });
    }
    {
        let h = handle.clone();
        let weak = ui.as_weak();
        ytm_st.on_start_radio(move || {
            set_ytm_active(true);
            let vid = weak
                .upgrade()
                .map(|ui| ui.global::<Gx470YtmState>().get_video_id().to_string())
                .unwrap_or_default();
            h.ytm_start_radio(vid);
        });
    }
    {
        let h = handle.clone();
        ytm_st.on_play_playlist(move |id, title, browse_id| {
            set_ytm_active(true);
            h.ytm_open_playlist(id.to_string(), title.to_string(), browse_id.to_string());
        });
    }
    {
        let h = handle.clone();
        ytm_st.on_play_queue(move |idx| {
            set_ytm_active(true);
            if let Ok(index) = usize::try_from(idx) {
                h.send_ytm_command(YtmCommand::PlayQueueIndex { index });
            }
        });
    }
    {
        let h = handle.clone();
        ytm_st.on_search_edited(move |query| {
            set_ytm_active(true);
            h.ytm_search_debounced(query.to_string(), 280);
        });
    }
    {
        let h = handle.clone();
        ytm_st.on_search_submit(move |query| {
            set_ytm_active(true);
            h.ytm_search_debounced(query.to_string(), 0);
        });
    }
    {
        let h = handle.clone();
        ytm_st.on_clear_search(move || {
            h.ytm_clear_search();
        });
    }
    {
        let h = handle.clone();
        ytm_st.on_set_search_filter(move |filter| {
            set_ytm_active(true);
            h.ytm_set_search_filter(YtmSearchFilter::from_i32(filter));
        });
    }
    {
        let h = handle.clone();
        ytm_st.on_play_search(move |id| {
            set_ytm_active(true);
            h.ytm_play_track_by_id(id.to_string());
        });
    }
    {
        let h = handle.clone();
        ytm_st.on_toggle_pin_playlist(move |id, title, subtitle, browse_id| {
            set_ytm_active(true);
            h.ytm_toggle_pin_playlist(
                id.to_string(),
                title.to_string(),
                subtitle.to_string(),
                browse_id.to_string(),
            );
        });
    }
    {
        let h = handle.clone();
        ytm_st.on_play_recent(move |id| {
            set_ytm_active(true);
            h.ytm_play_recent(id.to_string());
        });
    }
    {
        let h = handle.clone();
        let weak = ui.as_weak();
        ytm_st.on_voice_search(move || {
            let mut turn_on = true;
            if let Some(ui) = weak.upgrade() {
                let yg = ui.global::<Gx470YtmState>();
                turn_on = !yg.get_voice_listening();
                if turn_on {
                    yg.set_keyboard_open(false);
                    ui.global::<Keyboard>().invoke_close();
                }
            }
            if turn_on {
                h.start_voice_listening();
            } else {
                h.cancel_voice_listening();
            }
        });
    }
    {
        let weak = ui.as_weak();
        ytm_st.on_type_char(move |ch| {
            if let Some(ui) = weak.upgrade() {
                dispatch_char_key(&ui, ch);
            }
        });
    }
    {
        let weak = ui.as_weak();
        ytm_st.on_set_active(move |on| {
            set_ytm_active(on);
            if let Some(ui) = weak.upgrade() {
                let g = ui.global::<Gx470YtmState>();
                if !on {
                    g.set_keyboard_open(false);
                }
                g.set_active(on);
            }
        });
    }
    {
        let h = handle.clone();
        ytm_st.on_start_sign_in(move || {
            h.ytm_start_sign_in();
        });
    }
    {
        let h = handle.clone();
        ytm_st.on_connect_saved_session(move || {
            h.ytm_connect_saved_session();
        });
    }
    {
        let h = handle.clone();
        ytm_st.on_cancel_sign_in(move || {
            h.ytm_cancel_sign_in();
        });
    }
    {
        let h = handle.clone();
        ytm_st.on_sign_out(move || {
            h.ytm_sign_out(false);
        });
    }

    match std::env::var("GX470_YTM_DEMO").ok().as_deref() {
        Some("upnext") => {
            ytm_st.set_drawer_tab(1);
        }
        Some("driving") => {
            ytm_st.set_driving_focus(true);
        }
        Some("search-kb") => {
            ytm_st.set_drawer_tab(2);
            ytm_st.set_search_query("M83".into());
            ytm_st.set_keyboard_open(true);
            ui.global::<Keyboard>().invoke_open(KeyboardMode::Text);
            handle.ytm_search_debounced("M83".to_string(), 0);
        }
        _ => {}
    }

    // Communications UI callbacks
    let comms_st = ui.global::<Gx470CommsState>();
    {
        let h = handle.clone();
        let weak = ui.as_weak();
        comms_st.on_select_thread(move |tid| {
            if let Some(ui) = weak.upgrade() {
                ui.global::<Gx470CommsState>()
                    .set_selected_thread_id(tid.clone());
            }
            h.comms_mark_thread_read(tid.to_string());
            if let Some(ui) = weak.upgrade() {
                sync_comms_to_slint(&ui, &h.snapshot_comms());
            }
        });
    }
    {
        let weak = ui.as_weak();
        comms_st.on_close_thread(move || {
            if let Some(ui) = weak.upgrade() {
                let g = ui.global::<Gx470CommsState>();
                g.set_selected_thread_id("".into());
                g.set_compose_text("".into());
                g.set_keyboard_open(false);
                if let Some(snap) = COMMS_LAST_SNAPSHOT.with_borrow(|s| s.clone()) {
                    sync_comms_to_slint(&ui, &snap);
                }
            }
        });
    }
    {
        let h = handle.clone();
        let weak = ui.as_weak();
        comms_st.on_send_message(move |tid, body| {
            let trimmed = body.trim().to_string();
            if trimmed.is_empty() {
                return;
            }
            if let Some(ui) = weak.upgrade() {
                let g = ui.global::<Gx470CommsState>();
                g.set_compose_text("".into());
                g.set_keyboard_open(false);
            }
            h.comms_send_message(tid.to_string(), trimmed);
        });
    }
    {
        let h = handle.clone();
        comms_st.on_send_quick_reply(move |tid, body| {
            let trimmed = body.trim().to_string();
            if !trimmed.is_empty() {
                h.comms_send_message(tid.to_string(), trimmed);
            }
        });
    }
    {
        let h = handle.clone();
        comms_st.on_start_voice_reply(move |tid| {
            h.comms_start_voice_reply(tid.to_string());
        });
    }
    {
        let h = handle.clone();
        comms_st.on_cancel_voice_reply(move || {
            h.comms_cancel_voice_reply();
        });
    }
    {
        let h = handle.clone();
        comms_st.on_read_thread_aloud(move |tid| {
            h.comms_read_message_aloud(tid.to_string());
        });
    }
    {
        let h = handle.clone();
        let weak = ui.as_weak();
        comms_st.on_open_message_for_contact(move |name, phone| {
            let tid = h.comms_open_or_create_thread(name.to_string(), phone.to_string());
            if let Some(ui) = weak.upgrade() {
                ui.global::<Gx470MapState>().set_keyboard_open(false);
                ui.global::<Gx470YtmState>().set_keyboard_open(false);
                let shell = ui.global::<Gx470State>();
                shell.set_show_home(false);
                shell.set_show_map(false);
                shell.set_show_comms(true);
                let g = ui.global::<Gx470CommsState>();
                g.set_active_tab(0);
                g.set_selected_thread_id(tid.into());
                g.set_keyboard_open(false);
                sync_comms_to_slint(&ui, &h.snapshot_comms());
            }
        });
    }
    {
        let weak = ui.as_weak();
        comms_st.on_filter_contacts(move |q| {
            if let Some(ui) = weak.upgrade() {
                let items = COMMS_LAST_SNAPSHOT.with_borrow(|slot| {
                    slot.as_ref()
                        .map(|snap| filter_comms_contacts(&snap.contacts, q.as_str()))
                        .unwrap_or_default()
                });
                ui.global::<Gx470CommsState>()
                    .set_contacts(ModelRc::from(Rc::new(VecModel::from(items))));
            }
        });
    }
    {
        let weak = ui.as_weak();
        comms_st.on_dial_append(move |ch| {
            if let Some(ui) = weak.upgrade() {
                let g = ui.global::<Gx470CommsState>();
                let mut cur = g.get_dial_digits().to_string();
                if cur.len() < 20 {
                    cur.push_str(ch.as_str());
                    g.set_dial_formatted(format_phone_number(&cur).into());
                    g.set_dial_digits(cur.into());
                }
            }
        });
    }
    {
        let weak = ui.as_weak();
        comms_st.on_dial_backspace(move || {
            if let Some(ui) = weak.upgrade() {
                let g = ui.global::<Gx470CommsState>();
                let mut cur = g.get_dial_digits().to_string();
                cur.pop();
                g.set_dial_formatted(format_phone_number(&cur).into());
                g.set_dial_digits(cur.into());
            }
        });
    }
    {
        let weak = ui.as_weak();
        comms_st.on_dial_clear(move || {
            if let Some(ui) = weak.upgrade() {
                let g = ui.global::<Gx470CommsState>();
                g.set_dial_digits("".into());
                g.set_dial_formatted("".into());
            }
        });
    }
    {
        let h = handle.clone();
        let weak = ui.as_weak();
        comms_st.on_start_call(move |target| {
            let trimmed = target.trim().to_string();
            if trimmed.is_empty() {
                return;
            }
            if let Some(ui) = weak.upgrade() {
                let g = ui.global::<Gx470CommsState>();
                g.set_keyboard_open(false);
                if g.get_dial_digits().as_str() == trimmed {
                    g.set_dial_digits("".into());
                    g.set_dial_formatted("".into());
                }
            }
            h.comms_dial(trimmed);
        });
    }
    {
        let h = handle.clone();
        comms_st.on_answer_call(move || {
            h.comms_answer_call();
        });
    }
    {
        let h = handle.clone();
        comms_st.on_end_call(move || {
            h.comms_end_call();
        });
    }
    {
        let h = handle.clone();
        comms_st.on_decline_with_text(move |body| {
            h.comms_decline_with_text(body.to_string());
        });
    }
    {
        let h = handle.clone();
        comms_st.on_toggle_call_mute(move || {
            h.comms_toggle_mute();
        });
    }
    {
        let h = handle.clone();
        comms_st.on_toggle_call_audio_route(move || {
            h.comms_toggle_audio_route();
        });
    }
    {
        let h = handle.clone();
        comms_st.on_send_dtmf(move |digit| {
            h.comms_send_dtmf(digit.to_string());
        });
    }
    {
        let h = handle.clone();
        comms_st.on_set_call_minimized(move |min| {
            h.comms_set_call_minimized(min);
        });
    }
    {
        let h = handle.clone();
        let weak = ui.as_weak();
        comms_st.on_read_toast_aloud(move || {
            if let Some(ui) = weak.upgrade() {
                let tid = ui
                    .global::<Gx470CommsState>()
                    .get_toast_thread_id()
                    .to_string();
                if !tid.is_empty() {
                    h.comms_read_message_aloud(tid);
                }
            }
        });
    }
    {
        let h = handle.clone();
        let weak = ui.as_weak();
        comms_st.on_reply_toast_by_voice(move || {
            if let Some(ui) = weak.upgrade() {
                let tid = ui
                    .global::<Gx470CommsState>()
                    .get_toast_thread_id()
                    .to_string();
                if !tid.is_empty() {
                    h.comms_dismiss_toast();
                    h.comms_start_voice_reply(tid);
                }
            }
        });
    }
    {
        let h = handle.clone();
        let weak = ui.as_weak();
        comms_st.on_quick_reply_toast(move |body| {
            if let Some(ui) = weak.upgrade() {
                let tid = ui
                    .global::<Gx470CommsState>()
                    .get_toast_thread_id()
                    .to_string();
                if !tid.is_empty() {
                    h.comms_send_message(tid, body.to_string());
                }
            }
        });
    }
    {
        let h = handle.clone();
        let weak = ui.as_weak();
        comms_st.on_open_toast_thread(move || {
            if let Some(ui) = weak.upgrade() {
                let g = ui.global::<Gx470CommsState>();
                let tid = g.get_toast_thread_id().to_string();
                if !tid.is_empty() {
                    h.comms_mark_thread_read(tid.clone());
                    ui.global::<Gx470MapState>().set_keyboard_open(false);
                    ui.global::<Gx470YtmState>().set_keyboard_open(false);
                    let shell = ui.global::<Gx470State>();
                    shell.set_show_home(false);
                    shell.set_show_map(false);
                    shell.set_show_comms(true);
                    g.set_active_tab(0);
                    g.set_selected_thread_id(tid.into());
                    g.set_keyboard_open(false);
                    sync_comms_to_slint(&ui, &h.snapshot_comms());
                }
            }
        });
    }
    {
        let h = handle.clone();
        comms_st.on_dismiss_toast(move || {
            h.comms_dismiss_toast();
        });
    }
    {
        let h = handle.clone();
        comms_st.on_set_auto_read(move |on| {
            h.comms_set_auto_read(on);
        });
    }
    {
        let h = handle.clone();
        comms_st.on_simulate_incoming_text(move || {
            h.comms_simulate_incoming_text();
        });
    }
    {
        let h = handle.clone();
        comms_st.on_simulate_incoming_call(move || {
            h.comms_simulate_incoming_call();
        });
    }
    {
        let h = handle.clone();
        comms_st.on_save_bridge_config(move |url, auto_read, bt_map| {
            h.comms_update_config(url.to_string(), None, bt_map, auto_read);
        });
    }
    {
        let h = handle.clone();
        comms_st.on_reconnect_bridge(move || {
            h.comms_trigger_reconnect();
        });
    }
    {
        let h = handle.clone();
        let weak = ui.as_weak();
        comms_st.on_clear_bridge_url(move || {
            if let Some(ui) = weak.upgrade() {
                let g = ui.global::<Gx470CommsState>();
                g.set_gmessages_url("".into());
                g.set_settings_keyboard_open(false);
                h.comms_update_config(
                    String::new(),
                    None,
                    g.get_bt_map_enabled(),
                    g.get_auto_read_incoming(),
                );
            }
        });
    }
    {
        let weak = ui.as_weak();
        comms_st.on_type_char(move |ch| {
            if let Some(ui) = weak.upgrade() {
                dispatch_char_key(&ui, ch);
            }
        });
    }

    match std::env::var("GX470_COMMS_DEMO").ok().as_deref() {
        Some("incoming-call") => {
            handle.comms_simulate_incoming_call();
        }
        Some("active-call") => {
            handle.comms_dial("Alex Rivera".to_string());
        }
        Some("incoming-text") => {
            handle.comms_simulate_incoming_text();
        }
        Some("phone") => {
            comms_st.set_active_tab(1);
        }
        _ => {}
    }

    // Live interactive browser preview mirror (`/preview` on :18470)
    if preview || std::env::var("GX470_UI_WEB_PREVIEW").is_ok_and(|v| v == "1") {
        let preview_timer = Timer::default();
        let weak = ui.as_weak();
        let h_stream = handle.clone();
        let rt_stream = rt.clone();
        let encoding = Arc::new(AtomicBool::new(false));
        preview_timer.start(TimerMode::Repeated, Duration::from_millis(33), move || {
            if !h_stream.preview_has_active_viewer() || encoding.load(Ordering::Acquire) {
                return;
            }
            let Some(ui) = weak.upgrade() else {
                return;
            };
            let Ok(buf) = ui.window().take_snapshot() else {
                return;
            };
            let w = buf.width();
            let h = buf.height();
            if w == 0 || h == 0 {
                return;
            }
            let raw = buf.as_bytes().to_vec();
            encoding.store(true, Ordering::Release);
            let enc_flag = encoding.clone();
            let h_pub = h_stream.clone();
            rt_stream.spawn_blocking(move || {
                let mut rgb = Vec::with_capacity((w as usize) * (h as usize) * 3);
                for px in raw.chunks_exact(4) {
                    rgb.push(px[0]);
                    rgb.push(px[1]);
                    rgb.push(px[2]);
                }
                let mut jpeg = Vec::with_capacity((w as usize) * (h as usize) / 2);
                if JpegEncoder::new_with_quality(&mut jpeg, 85)
                    .write_image(&rgb, w, h, ExtendedColorType::Rgb8)
                    .is_ok()
                {
                    h_pub.publish_preview_jpeg(jpeg);
                }
                enc_flag.store(false, Ordering::Release);
            });
        });
        PREVIEW_TIMER.with_borrow_mut(|t| *t = Some(preview_timer));

        let mut input_rx = handle.subscribe_preview_input();
        let weak = ui.as_weak();
        rt.spawn(async move {
            loop {
                match input_rx.recv().await {
                    Ok(ev) => {
                        let w = weak.clone();
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(ui) = w.upgrade() {
                                dispatch_preview_input(&ui, ev);
                            }
                        });
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
        });
    }

    handle
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pixmap_dimensions_stay_invariant_across_ui_scales() {
        for (lw, lh, scale) in [
            (1080.0, 1920.0, 1.0),
            (864.0, 1536.0, 1.25),
            (720.0, 1280.0, 1.5),
            (540.0, 960.0, 2.0),
            (432.0, 768.0, 2.5),
        ] {
            assert_eq!(
                pixmap_dimensions_for_viewport(lw, lh, scale),
                Some((900, 1600)),
                "mismatch for logical ({lw}x{lh}) at scale {scale}"
            );
        }
        assert_eq!(pixmap_dimensions_for_viewport(10.0, 960.0, 1.25), None);
    }
}
