// SPDX-FileCopyrightText: 2025-2026 Lasse Heitgres & Contributors
// SPDX-License-Identifier: GPL-3.0-or-later

pub mod bridge;
pub mod comms;
pub mod comms_bridge;
pub mod gpsd;
pub mod map_state;
pub mod places;
pub mod routing;
pub mod tiles;
pub mod voice;
pub mod ytm;
pub mod ytm_api;
pub mod ytm_audio;
pub mod ytm_auth;
pub mod ytm_store;

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};
    use std::time::{SystemTime, UNIX_EPOCH};

    use futures_util::{SinkExt, StreamExt};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};
    use tokio::sync::{broadcast, mpsc, watch};
    use tokio_tungstenite::connect_async;
    use tokio_tungstenite::tungstenite::Message;

    use crate::bridge::{
        BridgeAppState, BridgeConfig, BridgeState, PreviewBridge, PreviewInputEvent, RuntimeHandle,
        RuntimeUiEvent, build_http_router, handle_ws_stream, scan_pmtiles_dir,
    };
    use crate::comms::{
        AudioRoute, CallDirection, CallPhase, CommsStore, MessageDelivery, MessageTransport,
        format_call_duration, format_phone_number, initials_for, normalize_digits,
    };
    use crate::comms_bridge::{
        BridgeProtocol, BridgeWsEvent, detect_bridge_protocol, dispatch_outgoing_message,
        normalize_bridge_url, parse_bluetoothctl_devices, parse_gmessages_threads_json,
        parse_gmessages_ws_event, parse_livi_status_phone_active, parse_matrix_sync_json,
        parse_ofono_calls_output, run_comms_bridge_loop, sync_remote_bridge, ws_events_url,
    };
    use crate::gpsd::{GpsFix, GpsState, MockDriver, MockRouteTrack, parse_gpsd_line};
    use crate::map_state::{
        ActiveRoute, MapLayer, QueuedDestination, RouteOptions, RouteStep, RouteWaypoint,
        build_offline_route, haversine_meters, initial_bearing_deg,
    };
    use crate::places::{PlacesStore, SavedPlace};
    use crate::routing::{
        OffRouteAction, OffRouteTracker, RouteIndex, compute_route_progress,
        compute_route_progress_indexed, decode_polyline6, estimate_route_detour_minutes,
        parse_mapbox_search_response, parse_osrm_route, parse_osrm_routes, parse_photon_response,
        parse_valhalla_routes, rank_routes_for_options,
    };
    use crate::tiles::{
        DecodedTile, TileCache, TileKey, TileStyle, grade_apple_topo_dark_pixel,
        grade_apple_topo_light_pixel, lat_lon_to_world, world_to_lat_lon,
    };
    use crate::voice::{
        TtsSpeaker, VoiceIntent, VoiceMode, VoicePromptEngine, VoiceUrgency, parse_voice_intent,
    };
    use crate::ytm::{YtmCommand, YtmPlaylist, YtmRepeatMode, YtmSnapshot, YtmTrack};
    use crate::ytm_api::{
        ArtworkCache, dominant_accent_rgb, parse_innertube_playlist_search,
        parse_innertube_playlist_tracks, parse_innertube_radio_queue,
        parse_innertube_song_search, parse_innertube_suggestions, upgrade_artwork_url,
    };
    use crate::ytm_audio::{
        NavidromeConfig, StandaloneAudioPlayer, parse_subsonic_playlist_tracks,
        parse_subsonic_playlists, parse_subsonic_search,
    };
    use crate::ytm_auth::{YtmAuthConfig, YtmAuthManager};
    use crate::ytm_store::YtmLibraryStore;

    #[test]
    fn parses_gpsd_tpv_and_sky_reports() {
        let mut state = GpsState::default();
        assert_eq!(
            parse_gpsd_line(r#"{"class":"VERSION","release":"3.25"}"#, &mut state),
            None
        );
        assert!(state.connected);

        assert_eq!(
            parse_gpsd_line(
                r#"{"class":"SKY","uSat":9,"satellites":[{"PRN":1,"used":true}]}"#,
                &mut state
            ),
            None
        );
        assert_eq!(state.satellites_used, 9);

        let fix = parse_gpsd_line(
            r#"{"class":"TPV","mode":3,"lat":40.015,"lon":-105.2705,"altMSL":1655.0,"speed":20.0,"track":315.0,"epx":2.5,"epy":3.8}"#,
            &mut state,
        )
        .expect("expected TPV fix");

        assert!(fix.has_fix());
        assert_eq!(fix.fix_mode, 3);
        assert_eq!(fix.satellites_used, 9);
        assert!((fix.speed_mph() - 44.7387).abs() < 0.05);
        assert_eq!(fix.elevation_ft(), 5430);
        assert_eq!(fix.compass_cardinal(), "NW");
        assert_eq!(fix.accuracy_m, Some(3.8));
        assert_eq!(fix.fix_label(), "3D · 9 SAT");
        assert!(fix.to_livi_gps_push().is_some());
    }

    #[test]
    fn haversine_and_offline_route_math() {
        // Denver to Boulder (~39 km)
        let d = haversine_meters(39.7392, -104.9903, 40.0150, -105.2705);
        assert!((d - 38_900.0).abs() < 1_500.0, "got {d}");

        let bearing = initial_bearing_deg(39.7392, -104.9903, 40.0150, -105.2705);
        assert!((bearing - 322.0).abs() < 5.0, "got {bearing}");

        let from = GpsFix {
            lat: 39.7392,
            lon: -104.9903,
            fix_mode: 3,
            connected: true,
            ..GpsFix::default()
        };
        let dest = QueuedDestination {
            id: "boulder".into(),
            name: "Boulder Trailhead".into(),
            lat: 40.0150,
            lon: -105.2705,
            source: "phone".into(),
            queued_at_ms: 1,
        };
        let route = build_offline_route(&from, &dest);
        assert_eq!(route.destination_name, "Boulder Trailhead");
        assert!(route.next_maneuver.contains("NW"));
        assert!(route.coordinates.len() >= 2);
        assert_eq!(route.coordinates.first(), Some(&[-104.9903, 39.7392]));
        assert_eq!(route.coordinates.last(), Some(&[-105.2705, 40.0150]));
        assert!(route.eta_minutes >= 25);
    }

    #[test]
    fn ytm_local_demo_commands_update_state() {
        let mut snap = YtmSnapshot::demo_default();
        assert!(!snap.now_playing.playing);
        assert_eq!(snap.now_playing.title, "Midnight City");

        snap.apply_local_command(&YtmCommand::PlayPause);
        assert!(snap.now_playing.playing);

        snap.apply_local_command(&YtmCommand::Next);
        assert_eq!(snap.active_queue_index, 1);
        assert_eq!(snap.now_playing.title, "Nightcall");

        snap.apply_local_command(&YtmCommand::Seek { fraction: 0.5 });
        assert_eq!(snap.now_playing.elapsed_sec, 129);

        snap.apply_local_command(&YtmCommand::Search {
            query: "Resonance".into(),
        });
        assert_eq!(snap.search_results.len(), 1);
        assert_eq!(snap.search_results[0].id, "8GW6sLrK40k");

        snap.apply_local_command(&YtmCommand::PlayPlaylist {
            id: "overland-mix".into(),
        });
        assert_eq!(snap.now_playing.playlist, "Overland Mix");
        assert!(snap.now_playing.playing);
    }

    async fn raw_http_request(addr: std::net::SocketAddr, req: &str) -> (u16, String, Vec<u8>) {
        let mut stream = TcpStream::connect(addr).await.unwrap();
        stream.write_all(req.as_bytes()).await.unwrap();
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).await.unwrap();
        let split = raw
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .expect("http header separator");
        let head = String::from_utf8_lossy(&raw[..split]).to_string();
        let status = head
            .lines()
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|c| c.parse::<u16>().ok())
            .unwrap();
        let body = raw[split + 4..].to_vec();
        (status, head, body)
    }

    fn make_test_app(pmtiles_dir: std::path::PathBuf) -> BridgeAppState {
        let files = scan_pmtiles_dir(&pmtiles_dir);
        let (_gps_tx, gps_rx) = watch::channel(GpsFix::default());
        let (map_cmd_tx, _) = broadcast::channel(32);
        let (ytm_cmd_tx, _) = broadcast::channel(32);
        let (ui_events_tx, _) = broadcast::channel(64);
        let mut cfg = BridgeConfig::default();
        cfg.pmtiles_dir = pmtiles_dir;

        let mut st = BridgeState::new(files.clone());
        st.has_pmtiles = !files.is_empty();

        BridgeAppState {
            cfg,
            state: Arc::new(Mutex::new(st)),
            gps_rx,
            map_cmd_tx,
            ytm_cmd_tx,
            ui_events_tx,
            tiles: Arc::new(TileCache::default()),
            http_client: reqwest::Client::new(),
            rt: tokio::runtime::Handle::current(),
            mock_route_tx: watch::channel(None).0,
            mock_cmd_tx: mpsc::unbounded_channel().0,
            preview: PreviewBridge::default(),
            tts: TtsSpeaker::disabled(),
            ytm_artwork: Arc::new(ArtworkCache::default()),
            ytm_audio: StandaloneAudioPlayer::new(None),
            ytm_auth: YtmAuthManager::new(YtmAuthConfig::default()),
            navidrome: None,
            comms_notify: Arc::new(tokio::sync::Notify::new()),
        }
    }

    #[tokio::test]
    async fn http_route_queue_and_pmtiles_range_serving() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("gx470-pmtiles-test-{nanos}"));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("colorado.pmtiles"), b"PMTILE_HEADER_DATA").unwrap();
        std::fs::write(dir.join("secret.txt"), b"not-a-tile").unwrap();

        let app = make_test_app(dir.clone());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router = build_http_router(app.clone());
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });

        let payload = r#"{"id":"pin-1","name":"Imogene Pass","lat":37.933,"lon":-107.736,"source":"ios"}"#;
        let post_req = format!(
            "POST /api/route-queue HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
            payload.len()
        );
        let (status, _, _) = raw_http_request(addr, &post_req).await;
        assert_eq!(status, 201);

        let (status, _, status_body) = raw_http_request(
            addr,
            &format!("GET /api/status HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n"),
        )
        .await;
        assert_eq!(status, 200);
        let status_text = String::from_utf8(status_body).unwrap();
        assert!(status_text.contains("colorado.pmtiles"));
        assert!(status_text.contains("Imogene Pass"));

        // Byte range request on valid .pmtiles
        let (status, head, body) = raw_http_request(
            addr,
            &format!(
                "GET /tiles/colorado.pmtiles HTTP/1.1\r\nHost: {addr}\r\nRange: bytes=4-11\r\nConnection: close\r\n\r\n"
            ),
        )
        .await;
        assert_eq!(status, 206);
        assert!(head.to_ascii_lowercase().contains("content-range: bytes 4-11/18"));
        assert_eq!(&body, b"LE_HEADE");

        // Reject path traversal and non-.pmtiles
        let (bad_ext, _, _) = raw_http_request(
            addr,
            &format!("GET /tiles/secret.txt HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n"),
        )
        .await;
        assert_eq!(bad_ext, 400);

        let (bad_trav, _, _) = raw_http_request(
            addr,
            &format!(
                "GET /tiles/..%2Fsecret.pmtiles HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n"
            ),
        )
        .await;
        assert_eq!(bad_trav, 400);

        server.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn ws_map_and_ytm_roundtrip() {
        let app = make_test_app(std::env::temp_dir().join("gx470-nonexistent-maps"));
        let mut ui_rx = app.ui_events_tx.subscribe();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let ws_app = app.clone();
        let server = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(handle_ws_stream(stream, ws_app.clone()));
            }
        });

        // Connect MapLibre WS client
        let (mut map_ws, _) = connect_async(format!("ws://{addr}/ws/map"))
            .await
            .expect("map ws connect");

        // Server sends initial SetTheme, SetLayer, SetFollow, GpsUpdate, SetRoute
        let first_msg = map_ws.next().await.unwrap().unwrap();
        assert!(first_msg.into_text().unwrap().contains("setTheme"));

        map_ws
            .send(Message::text(
                r#"{"type":"ready","hasPmtiles":false,"activeLayer":"topo"}"#,
            ))
            .await
            .unwrap();

        // Wait until UI receives updated MapStateChanged with Topo layer
        let mut saw_topo = false;
        for _ in 0..10 {
            if let Ok(ev) = tokio::time::timeout(
                std::time::Duration::from_millis(500),
                ui_rx.recv(),
            )
            .await
                && let Ok(RuntimeUiEvent::MapStateChanged {
                    connected, layer, ..
                }) = ev
                && connected
                && layer == MapLayer::Topo
            {
                saw_topo = true;
                break;
            }
        }
        assert!(saw_topo);

        // Connect YouTube Music WS client
        let (mut ytm_ws, _) = connect_async(format!("ws://{addr}/ws/ytm"))
            .await
            .expect("ytm ws connect");

        let sync_req = ytm_ws.next().await.unwrap().unwrap();
        assert!(sync_req.into_text().unwrap().contains("requestSync"));

        ytm_ws
            .send(Message::text(
                r#"{"type":"stateSync","nowPlaying":{"title":"Sandstorm","artist":"Darude","album":"Before the Storm","playlist":"Overland Mix","artworkUrl":"","playing":true,"elapsedSec":15,"durationSec":225},"playlists":[],"queue":[],"activeQueueIndex":0}"#,
            ))
            .await
            .unwrap();

        let mut saw_ytm = false;
        for _ in 0..10 {
            if let Ok(ev) = tokio::time::timeout(
                std::time::Duration::from_millis(500),
                ui_rx.recv(),
            )
            .await
                && let Ok(RuntimeUiEvent::YtmUpdated(snap)) = ev
                && snap.connected
                && snap.now_playing.title == "Sandstorm"
            {
                saw_ytm = true;
                break;
            }
        }
        assert!(saw_ytm);

        // Dispatch command from runtime -> received by YTM WS client
        let _ = app.ytm_cmd_tx.send(YtmCommand::Next);
        let next_msg = ytm_ws.next().await.unwrap().unwrap();
        assert!(next_msg.into_text().unwrap().contains("next"));

        server.abort();
    }

    #[test]
    fn mercator_world_roundtrip_and_tile_fallback() {
        let (wx, wy) = lat_lon_to_world(40.015, -105.2705);
        let (lat, lon) = world_to_lat_lon(wx, wy);
        assert!((lat - 40.015).abs() < 1e-6);
        assert!((lon - -105.2705).abs() < 1e-6);

        let cache = TileCache::new(std::env::temp_dir().join("gx470-tile-unit-test"));
        let parent_key = TileKey {
            style: TileStyle::VectorDark,
            z: 10,
            x: 212,
            y: 387,
        };
        cache.insert_for_test(
            parent_key,
            DecodedTile {
                width: 4,
                height: 4,
                rgba: Arc::new(vec![255; 4 * 4 * 4]),
                has_opaque_pixels: true,
            },
        );

        // Child at z=12 (4x4 grid inside z=10) at (212*4 + 3, 387*4 + 1)
        let child_key = TileKey {
            style: TileStyle::VectorDark,
            z: 12,
            x: 212 * 4 + 3,
            y: 387 * 4 + 1,
        };
        let (_tile, u0, v0, scale) = cache.get_or_parent(child_key).expect("parent fallback");
        assert!((scale - 0.25).abs() < 1e-6);
        assert!((u0 - 0.75).abs() < 1e-6);
        assert!((v0 - 0.25).abs() < 1e-6);

        let batch = cache.resolve_batch(&[parent_key, child_key]);
        assert_eq!(batch.len(), 2);
        let (_, bu0, bv0, bscale) = batch[1].clone().expect("batch child fallback");
        assert!((bscale - 0.25).abs() < 1e-6);
        assert!((bu0 - 0.75).abs() < 1e-6);
        assert!((bv0 - 0.25).abs() < 1e-6);

        for style in [
            TileStyle::VectorDark,
            TileStyle::VectorDarkLabels,
            TileStyle::VectorLight,
            TileStyle::VectorLightLabels,
            TileStyle::Satellite,
            TileStyle::SatelliteLabels,
            TileStyle::TopoLight,
            TileStyle::TopoDark,
        ] {
            let url = style.url(15, 6802, 12403);
            assert!(!url.contains("cartocdn"), "unexpected watermarked URL: {url}");
        }
        assert_eq!(TileStyle::VectorDark.max_zoom(), 16);
        assert_eq!(TileStyle::VectorLight.max_zoom(), 16);
    }

    #[test]
    fn parses_photon_search_results() {
        let sample = br#"{
          "type": "FeatureCollection",
          "features": [
            {
              "geometry": { "coordinates": [-105.2927, 40.0044] },
              "properties": {
                "name": "Chautauqua Park",
                "street": "Baseline Rd",
                "city": "Boulder",
                "state": "Colorado",
                "osm_value": "park"
              }
            },
            {
              "geometry": { "coordinates": [-105.2927, 40.0044] },
              "properties": {
                "name": "Chautauqua Park",
                "street": "Baseline Rd",
                "city": "Boulder",
                "state": "Colorado",
                "osm_value": "park"
              }
            }
          ]
        }"#;
        let places = parse_photon_response(sample, 40.015, -105.2705);
        assert_eq!(places.len(), 1);
        assert_eq!(places[0].name, "Chautauqua Park");
        assert_eq!(places[0].subtitle, "Baseline Rd, Boulder, Colorado");
        assert!(places[0].distance_m > 1500.0);
    }

    #[test]
    fn parses_osrm_turn_by_turn_route_and_progress() {
        let sample = br#"{
          "code": "Ok",
          "routes": [{
            "distance": 2400.0,
            "duration": 300.0,
            "geometry": {
              "coordinates": [[-105.2705, 40.0150], [-105.2705, 40.0100], [-105.2800, 40.0100], [-105.2927, 40.0044]]
            },
            "legs": [{
              "steps": [
                {
                  "name": "Broadway",
                  "distance": 555.0,
                  "maneuver": { "type": "depart", "modifier": "straight", "location": [-105.2705, 40.0150] }
                },
                {
                  "name": "Baseline Rd",
                  "distance": 810.0,
                  "maneuver": { "type": "turn", "modifier": "right", "location": [-105.2705, 40.0100] }
                },
                {
                  "name": "Flagstaff Rd",
                  "distance": 0.0,
                  "maneuver": { "type": "arrive", "modifier": "straight", "location": [-105.2927, 40.0044] }
                }
              ]
            }]
          }]
        }"#;

        let route = parse_osrm_route(sample, "Chautauqua Park").expect("valid osrm");
        assert!(!route.is_offline);
        assert_eq!(route.coordinates.len(), 4);
        assert_eq!(route.steps.len(), 3);
        assert_eq!(route.next_maneuver, "Turn right onto Baseline Rd");
        assert_eq!(route.next_icon, "right");
        assert_eq!(route.then_maneuver, "Arrive at Chautauqua Park");

        let gps = GpsFix {
            lat: 40.0149,
            lon: -105.2705,
            fix_mode: 3,
            connected: true,
            ..GpsFix::default()
        };
        let progress = compute_route_progress(&route, &gps);
        assert_eq!(progress.next_maneuver, "Turn right onto Baseline Rd");
        assert_eq!(progress.next_icon, "right");
        assert!(progress.remaining_distance_m > 1800.0);
        assert!(progress.next_turn_distance_m > 400.0);
    }

    #[test]
    fn mock_driver_parks_when_idle_and_follows_route_with_forward_bearing() {
        let mut driver = MockDriver::default();
        assert!(!driver.is_moving());
        let parked_a = driver.step(0.5);
        let parked_b = driver.step(0.5);
        assert_eq!(parked_a.speed_ms, Some(0.0));
        assert!((parked_a.lat - parked_b.lat).abs() < 1e-12);
        assert!((parked_a.lon - parked_b.lon).abs() < 1e-12);
        assert_eq!(parked_a.heading_deg, parked_b.heading_deg);

        // L-shaped route: East ~500m, then North ~400m
        driver.set_route(Some(MockRouteTrack {
            id: "route-1".to_string(),
            coords: vec![
                [-105.2785, 40.0150],
                [-105.2726, 40.0150],
                [-105.2726, 40.0186],
            ],
            point_speeds_ms: Vec::new(),
        }));
        assert!(driver.is_moving());

        let start = driver.current_fix();
        let h_east = start.heading_deg.expect("heading");
        assert!((h_east - 90.0).abs() < 2.0, "expected ~90 deg East, got {h_east}");

        let f1 = driver.step(1.0);
        assert!(f1.speed_ms.unwrap_or(0.0) > 10.0);
        assert!(f1.lon > start.lon, "expected eastward travel along segment 1");

        // Advance around the corner onto northbound segment
        for _ in 0..80 {
            driver.step(0.5);
        }
        let mid_north = driver.current_fix();
        if driver.is_moving() {
            let h_north = mid_north.heading_deg.expect("north heading");
            assert!(
                h_north < 25.0 || h_north > 335.0,
                "expected ~0 deg North after turn, got {h_north}"
            );
        }

        // Complete route and verify clean park at destination
        for _ in 0..120 {
            driver.step(0.5);
        }
        assert!(!driver.is_moving());
        let arrived = driver.step(0.5);
        assert_eq!(arrived.speed_ms, Some(0.0));
        assert!((arrived.lat - 40.0186).abs() < 1e-5);
        assert!((arrived.lon - (-105.2726)).abs() < 1e-5);
    }

    #[tokio::test]
    async fn search_places_empty_and_clear_search_increment_seq_and_reset_results() {
        let app = make_test_app(std::env::temp_dir());
        let mut rx = app.ui_events_tx.subscribe();
        let handle = crate::bridge::RuntimeHandle {
            http_addr: app.cfg.http_addr.clone(),
            ws_addr: app.cfg.ws_addr.clone(),
            inner: app.clone(),
        };

        handle.search_places("   ".to_string());
        match rx.recv().await.unwrap() {
            RuntimeUiEvent::SearchResultsUpdated(v) => assert!(v.is_empty()),
            other => panic!("unexpected event: {other:?}"),
        }
        match rx.recv().await.unwrap() {
            RuntimeUiEvent::SearchBusy(b) => assert!(!b),
            other => panic!("unexpected event: {other:?}"),
        }
        assert_eq!(app.state.lock().unwrap().search_request_seq, 1);

        handle.clear_search();
        match rx.recv().await.unwrap() {
            RuntimeUiEvent::SearchResultsUpdated(v) => assert!(v.is_empty()),
            other => panic!("unexpected event: {other:?}"),
        }
        match rx.recv().await.unwrap() {
            RuntimeUiEvent::SearchBusy(b) => assert!(!b),
            other => panic!("unexpected event: {other:?}"),
        }
        assert_eq!(app.state.lock().unwrap().search_request_seq, 2);

        // A debounced search canceled immediately by clear_search never fires SearchBusy(true).
        handle.search_places_debounced("Chautauqua".to_string(), 80);
        assert_eq!(app.state.lock().unwrap().search_request_seq, 3);
        handle.clear_search();
        assert_eq!(app.state.lock().unwrap().search_request_seq, 4);
        match rx.recv().await.unwrap() {
            RuntimeUiEvent::SearchResultsUpdated(v) => assert!(v.is_empty()),
            other => panic!("unexpected event: {other:?}"),
        }
        match rx.recv().await.unwrap() {
            RuntimeUiEvent::SearchBusy(b) => assert!(!b),
            other => panic!("unexpected event: {other:?}"),
        }
        tokio::time::sleep(std::time::Duration::from_millis(120)).await;
        assert!(
            matches!(rx.try_recv(), Err(tokio::sync::broadcast::error::TryRecvError::Empty)),
            "superseded debounced search must not emit events"
        );
    }

    #[test]
    fn route_index_long_route_progress_is_accurate_and_fast() {
        // 30,000-point synthetic cross-country route with 120 steps (~250 coords per step)
        let n = 30_000usize;
        let coords: Vec<[f64; 2]> = (0..n)
            .map(|i| {
                let t = i as f64 / (n - 1) as f64;
                [-122.4 + t * 48.0, 37.7 + (t * 6.0).sin() * 2.5]
            })
            .collect();
        let total_dist: f64 = coords
            .windows(2)
            .map(|w| haversine_meters(w[0][1], w[0][0], w[1][1], w[1][0]))
            .sum();

        let step_count = 120usize;
        let mut steps = Vec::with_capacity(step_count);
        for s in 0..step_count {
            let idx = (s * (n - 1)) / (step_count - 1);
            let next_idx = (((s + 1) * (n - 1)) / (step_count - 1)).min(n - 1);
            let seg_dist = haversine_meters(
                coords[idx][1],
                coords[idx][0],
                coords[next_idx][1],
                coords[next_idx][0],
            );
            steps.push(RouteStep {
                instruction: format!("Step {s}"),
                street_name: format!("US-{s}"),
                maneuver_type: if s == step_count - 1 {
                    "arrive".to_string()
                } else {
                    "turn".to_string()
                },
                modifier: "right".to_string(),
                icon_key: if s == step_count - 1 {
                    "arrive".to_string()
                } else {
                    "right".to_string()
                },
                distance_m: seg_dist,
                location: coords[idx],
                ..RouteStep::default()
            });
        }

        let route = ActiveRoute {
            destination_name: "New York".to_string(),
            distance_m: total_dist,
            eta_minutes: 2400,
            next_maneuver: "Head East".to_string(),
            next_street: "US-1".to_string(),
            coordinates: coords.clone(),
            duration_s: 144_000.0,
            next_icon: "right".to_string(),
            next_turn_distance_m: 1000.0,
            then_maneuver: "Step 2".to_string(),
            then_icon: "right".to_string(),
            steps,
            is_offline: false,
            ..ActiveRoute::default()
        };

        let index = RouteIndex::build(&route);
        assert_eq!(index.world_coords.len(), n);
        assert_eq!(index.cum_dist_m.len(), n);
        assert_eq!(index.step_coords.len(), step_count);
        assert!(index.min_wx < index.max_wx);

        let mid_idx = 15_000usize;
        let gps = GpsFix {
            lat: coords[mid_idx][1],
            lon: coords[mid_idx][0],
            fix_mode: 3,
            connected: true,
            ..GpsFix::default()
        };
        let p = compute_route_progress_indexed(&route, &index, &gps, 14_980);
        assert_eq!(p.closest_coord_idx, mid_idx);
        assert!(p.upcoming_step_idx >= 55 && p.upcoming_step_idx <= 65);
        let baseline = compute_route_progress(&route, &gps);
        assert_eq!(baseline.closest_coord_idx, p.closest_coord_idx);
        assert_eq!(baseline.upcoming_step_idx, p.upcoming_step_idx);
    }

    #[tokio::test]
    async fn web_preview_routes_serve_html_frames_and_input() {
        let app = make_test_app(std::env::temp_dir());
        let handle = RuntimeHandle {
            http_addr: app.cfg.http_addr.clone(),
            ws_addr: app.cfg.ws_addr.clone(),
            inner: app.clone(),
        };
        let mut input_rx = handle.subscribe_preview_input();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router = build_http_router(app);
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });

        let (status, _head, html_body) =
            raw_http_request(addr, "GET /preview HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n").await;
        assert_eq!(status, 200);
        assert!(String::from_utf8_lossy(&html_body).contains("<canvas id=\"screen\""));
        assert!(!handle.preview_has_active_viewer());

        let body_json = r#"{"kind":"pointer_down","x":0.5,"y":0.25}"#;
        let req = format!(
            "POST /preview/input HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body_json.len(),
            body_json
        );
        let (post_status, _, _) = raw_http_request(addr, &req).await;
        assert_eq!(post_status, 204);
        assert!(handle.preview_has_active_viewer());
        match input_rx.recv().await.unwrap() {
            PreviewInputEvent::PointerDown { x, y } => {
                assert!((x - 0.5).abs() < 1e-5 && (y - 0.25).abs() < 1e-5);
            }
            other => panic!("unexpected input event: {other:?}"),
        }

        handle.publish_preview_jpeg(vec![0xFF, 0xD8, 0xFF, 0xD9]);
        let (img_status, img_head, img_body) = raw_http_request(
            addr,
            "GET /preview/frame.jpg?after=0 HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert_eq!(img_status, 200);
        assert!(img_head.to_ascii_lowercase().contains("x-frame-seq: 1"));
        assert_eq!(img_body, vec![0xFF, 0xD8, 0xFF, 0xD9]);
    }

    #[test]
    fn parses_alternatives_multi_leg_lanes_and_options_ranking() {
        let osrm_json = br#"{
          "code": "Ok",
          "routes": [
            {
              "distance": 12000.0,
              "duration": 600.0,
              "geometry": { "type": "LineString", "coordinates": [[-105.278, 40.015], [-105.260, 40.015], [-105.250, 40.025]] },
              "legs": [
                {
                  "summary": "E-470 Tollway",
                  "steps": [
                    {
                      "name": "Canyon Blvd",
                      "distance": 400.0,
                      "maneuver": { "type": "depart", "modifier": "straight", "location": [-105.278, 40.015] },
                      "intersections": [
                        { "classes": [] },
                        { "lanes": [
                          { "valid": false, "indications": ["left"] },
                          { "valid": true, "indications": ["straight"] },
                          { "valid": true, "indications": ["straight", "right"] }
                        ]}
                      ]
                    },
                    {
                      "name": "E-470 Express Toll",
                      "destinations": "Denver Airport; Pena Blvd",
                      "distance": 6000.0,
                      "maneuver": { "type": "turn", "modifier": "right", "location": [-105.260, 40.015] },
                      "intersections": [{ "classes": ["toll", "motorway"] }]
                    }
                  ]
                },
                {
                  "summary": "Baseline Rd",
                  "steps": [
                    {
                      "name": "Baseline Rd",
                      "exits": "14B",
                      "distance": 5600.0,
                      "maneuver": { "type": "off ramp", "modifier": "slight right", "location": [-105.250, 40.025] },
                      "intersections": [{ "lanes": [{ "valid": true, "indications": ["slight right"] }] }]
                    }
                  ]
                }
              ]
            },
            {
              "distance": 14500.0,
              "duration": 780.0,
              "geometry": { "type": "LineString", "coordinates": [[-105.278, 40.015], [-105.250, 40.025]] },
              "legs": [
                {
                  "summary": "Arapahoe Rd",
                  "steps": [
                    { "name": "Arapahoe Rd", "distance": 14500.0, "maneuver": { "type": "depart", "modifier": "straight", "location": [-105.278, 40.015] } }
                  ]
                }
              ]
            }
          ]
        }"#;

        let wps = vec![RouteWaypoint {
            name: "Coffee Stop".into(),
            lat: 40.015,
            lon: -105.260,
        }];
        let routes = parse_osrm_routes(osrm_json, "Denver", &wps);
        assert_eq!(routes.len(), 2);
        assert!(routes[0].has_tolls);
        assert!(routes[0].has_highways);
        assert!(!routes[1].has_tolls);
        assert_eq!(routes[0].summary, "Via E-470 Tollway · Baseline Rd");
        assert_eq!(routes[0].steps.len(), 3);
        assert_eq!(routes[0].steps[1].exit_info, "Denver Airport");
        assert_eq!(routes[0].steps[2].exit_info, "Exit 14B");
        assert_eq!(routes[0].steps[1].lanes.len(), 3);
        assert!(!routes[0].steps[1].lanes[0].valid);
        assert!(routes[0].steps[1].lanes[2].valid);
        assert_eq!(routes[0].steps[1].lanes[2].indication, "right");

        let ranked = rank_routes_for_options(
            routes,
            RouteOptions {
                avoid_tolls: true,
                avoid_highways: false,
            },
        );
        assert_eq!(ranked[0].summary, "Via Arapahoe Rd");
    }

    #[test]
    fn segment_projection_snaps_vehicle_and_computes_cross_track_and_arrival() {
        let route = ActiveRoute {
            destination_name: "Test Dest".to_string(),
            distance_m: 1000.0,
            eta_minutes: 2,
            next_maneuver: "Head E".to_string(),
            next_street: "Canyon".to_string(),
            coordinates: vec![[-105.2800, 40.0150], [-105.2700, 40.0150]],
            duration_s: 120.0,
            ..Default::default()
        };
        let index = RouteIndex::build(&route);
        // Vehicle ~18m north of midpoint between -105.2800 and -105.2700
        let off_fix = GpsFix {
            lat: 40.01516,
            lon: -105.2750,
            heading_deg: Some(85.0),
            speed_ms: Some(12.0),
            ..Default::default()
        };
        let prog = compute_route_progress_indexed(&route, &index, &off_fix, 0);
        assert!(
            (prog.snapped_lat - 40.0150).abs() < 1e-5,
            "expected snapped_lat onto E-W road, got {}",
            prog.snapped_lat
        );
        assert!((prog.cross_track_m - 17.8).abs() < 2.5);
        assert!((prog.snapped_bearing_deg - 90.0).abs() < 1.5);
        assert!(!prog.arrived);

        let end_fix = GpsFix {
            lat: 40.0150,
            lon: -105.2701,
            heading_deg: Some(90.0),
            speed_ms: Some(2.0),
            ..Default::default()
        };
        let end_prog = compute_route_progress_indexed(&route, &index, &end_fix, 0);
        assert!(end_prog.arrived);
    }

    #[test]
    fn off_route_tracker_debounces_reroutes_and_respects_cooldown() {
        let mut tracker = OffRouteTracker::default();
        assert_eq!(
            tracker.evaluate(1, 1000, false, false, 60.0, Some(90.0), 90.0, 12.0),
            OffRouteAction::OffRoutePending
        );
        // Recovered before 2.5s -> stays OnRoute
        assert_eq!(
            tracker.evaluate(1, 2200, false, false, 10.0, Some(90.0), 90.0, 12.0),
            OffRouteAction::OnRoute
        );
        // Sustained > 45m for >= 2.5s -> triggers Reroute
        assert_eq!(
            tracker.evaluate(1, 3000, false, false, 52.0, Some(90.0), 90.0, 12.0),
            OffRouteAction::OffRoutePending
        );
        assert_eq!(
            tracker.evaluate(1, 5600, false, false, 55.0, Some(90.0), 90.0, 12.0),
            OffRouteAction::Reroute
        );
        // Cooldown (< 8s) blocks immediate second reroute
        assert_eq!(
            tracker.evaluate(1, 9000, false, false, 120.0, Some(270.0), 90.0, 12.0),
            OffRouteAction::OffRoutePending
        );
        // Wrong-way after cooldown (> 22m + 180 deg offset) reroutes once sustained
        assert_eq!(
            tracker.evaluate(1, 14_000, false, false, 30.0, Some(270.0), 90.0, 12.0),
            OffRouteAction::OffRoutePending
        );
        assert_eq!(
            tracker.evaluate(1, 16_600, false, false, 30.0, Some(270.0), 90.0, 12.0),
            OffRouteAction::Reroute
        );
    }

    #[test]
    fn parses_speed_limits_from_mapbox_maxspeed_and_osrm_classes() {
        let json = br#"{
          "code": "Ok",
          "routes": [{
            "distance": 5000.0,
            "duration": 200.0,
            "geometry": { "type": "LineString", "coordinates": [[-105.28, 40.01], [-105.25, 40.02], [-105.22, 40.03]] },
            "legs": [{
              "summary": "US 36",
              "annotation": {
                "maxspeed": [{ "speed": 55, "unit": "mph" }, { "speed": 105, "unit": "km/h" }]
              },
              "steps": [
                {
                  "name": "Denver-Boulder Turnpike",
                  "ref": "US 36",
                  "distance": 3000.0,
                  "duration": 100.0,
                  "geometry": { "type": "LineString", "coordinates": [[-105.28, 40.01], [-105.25, 40.02]] },
                  "maneuver": { "type": "depart", "modifier": "straight", "location": [-105.28, 40.01] },
                  "intersections": [{ "classes": ["motorway"] }]
                },
                {
                  "name": "Local St",
                  "distance": 2000.0,
                  "duration": 150.0,
                  "maneuver": { "type": "turn", "modifier": "left", "location": [-105.25, 40.02] },
                  "intersections": [{ "classes": [] }]
                }
              ]
            }]
          }]
        }"#;
        let route = parse_osrm_route(json, "Boulder").expect("route");
        assert_eq!(route.steps[0].speed_limit_mph, Some(55));
        assert_eq!(route.steps[1].speed_limit_mph, Some(35));
    }

    #[test]
    fn places_store_persists_home_work_favorites_and_recents_atomically() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("gx470-places-test-{nanos}"));
        let path = dir.join("places.json");

        let mut store = PlacesStore::load_or_default(&path);
        assert!(store.home.is_some());
        assert!(store.work.is_none());
        assert_eq!(store.favorites.len(), 2);

        store.set_work(SavedPlace::new("work", "Work", "1700 Lincoln St, Denver", 39.743, -104.986));
        assert!(store.toggle_favorite(SavedPlace::from_coords(
            "fav",
            "Red Rocks",
            "Morrison, CO",
            39.6654,
            -105.2057,
        )));
        assert!(store.is_favorite(39.6654, -105.2057));
        assert_eq!(store.favorites.len(), 3);

        for i in 0..15 {
            store.record_recent(SavedPlace::from_coords(
                "rec",
                format!("Trail {i}"),
                "CO",
                40.0 + f64::from(i) * 0.01,
                -105.2,
            ));
        }
        assert_eq!(store.recents.len(), 12);

        store.save(&path).expect("save places.json");
        let reloaded = PlacesStore::load_or_default(&path);
        assert_eq!(
            reloaded.work.as_ref().map(|p| p.subtitle.as_str()),
            Some("1700 Lincoln St, Denver")
        );
        assert!(reloaded.is_favorite(39.6654, -105.2057));
        assert_eq!(reloaded.recents.len(), 12);

        // Toggle off existing favorite by nearby coordinates (< 45m)
        let mut reloaded = reloaded;
        assert!(!reloaded.toggle_favorite(SavedPlace::from_coords(
            "fav",
            "Red Rocks",
            "Morrison, CO",
            39.66545,
            -105.2057,
        )));
        assert!(!reloaded.is_favorite(39.6654, -105.2057));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn http_places_endpoint_and_reverse_geocode_parser() {
        let rev_json = br#"{
          "type": "FeatureCollection",
          "features": [{
            "type": "Feature",
            "geometry": { "type": "Point", "coordinates": [-105.2942, 40.0048] },
            "properties": { "name": "Panorama Trail", "county": "Boulder", "state": "Colorado", "osm_value": "path" }
          }]
        }"#;
        let places = parse_photon_response(rev_json, 40.015, -105.278);
        assert_eq!(places.len(), 1);
        assert_eq!(places[0].name, "Panorama Trail");
        assert!(places[0].subtitle.contains("Boulder"));

        let app = make_test_app(std::env::temp_dir().join("gx470-nonexistent-maps"));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router = build_http_router(app);
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });

        let (status, _, body) = raw_http_request(
            addr,
            &format!("GET /api/places HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n"),
        )
        .await;
        assert_eq!(status, 200);
        let parsed: PlacesStore = serde_json::from_slice(&body).expect("json places");
        assert!(parsed.home.is_some());
        assert!(!parsed.favorites.is_empty());

        server.abort();
    }

    #[test]
    fn voice_prompt_engine_thresholds_dedup_and_modes() {
        let mut engine = VoicePromptEngine::default();
        // Beyond 1700m: silent
        assert_eq!(
            engine.evaluate(1, 2200.0, "Turn right onto Pearl St", None, None),
            None
        );

        // Advance stage (~1 mile / 1400m) -> Routine
        let (msg1, urg1) = engine
            .evaluate(1, 1400.0, "Turn right onto Pearl St", None, None)
            .expect("1 mile prompt");
        assert_eq!(urg1, VoiceUrgency::Routine);
        assert!(msg1.contains("In 1 mile"));
        assert!(msg1.contains("turn right onto Pearl St"));

        // Duplicate distance inside same stage does not repeat
        assert_eq!(
            engine.evaluate(1, 900.0, "Turn right onto Pearl St", None, None),
            None
        );

        // 500ft stage -> Alert + chained short 'then' step
        let (msg2, urg2) = engine
            .evaluate(
                1,
                145.0,
                "Turn right onto Pearl St",
                Some("Turn left onto 15th St"),
                Some(90.0),
            )
            .expect("500ft prompt");
        assert_eq!(urg2, VoiceUrgency::Alert);
        assert!(msg2.contains("In 500 feet"));
        assert!(msg2.contains("then turn left onto 15th St"));

        // Imminent stage (<=45m) -> Alert
        let (msg3, urg3) = engine
            .evaluate(1, 30.0, "Turn right onto Pearl St", None, None)
            .expect("imminent prompt");
        assert_eq!(urg3, VoiceUrgency::Alert);
        assert_eq!(msg3, "Turn right onto Pearl St now");

        // Mode filtering checks
        assert!(VoiceMode::On.should_speak(VoiceUrgency::Routine));
        assert!(VoiceMode::On.should_speak(VoiceUrgency::Alert));
        assert!(!VoiceMode::AlertsOnly.should_speak(VoiceUrgency::Routine));
        assert!(VoiceMode::AlertsOnly.should_speak(VoiceUrgency::Alert));
        assert!(!VoiceMode::Muted.should_speak(VoiceUrgency::Alert));
    }

    #[test]
    fn voice_intent_parser_covers_navigation_stops_and_settings() {
        assert_eq!(parse_voice_intent("Hey Tesla, take me home!"), Some(VoiceIntent::NavigateHome));
        assert_eq!(parse_voice_intent("go to work"), Some(VoiceIntent::NavigateWork));
        assert_eq!(
            parse_voice_intent("Navigate to Red Rocks Amphitheatre"),
            Some(VoiceIntent::NavigateTo("Red Rocks Amphitheatre".into()))
        );
        assert_eq!(
            parse_voice_intent("Add coffee along the route"),
            Some(VoiceIntent::AddStop("coffee".into()))
        );
        assert_eq!(
            parse_voice_intent("add stop Starbucks"),
            Some(VoiceIntent::AddStop("Starbucks".into()))
        );
        assert_eq!(parse_voice_intent("mute guidance"), Some(VoiceIntent::SetVoiceMode(VoiceMode::Muted)));
        assert_eq!(parse_voice_intent("alerts only"), Some(VoiceIntent::SetVoiceMode(VoiceMode::AlertsOnly)));
        assert_eq!(parse_voice_intent("avoid tolls"), Some(VoiceIntent::SetAvoidTolls(true)));
        assert_eq!(parse_voice_intent("cancel navigation"), Some(VoiceIntent::CancelRoute));
    }

    #[test]
    fn parses_mapbox_congestion_and_detour_minutes() {
        let json = br#"{
          "code": "Ok",
          "routes": [{
            "distance": 1200.0,
            "duration": 95.0,
            "geometry": {
              "type": "LineString",
              "coordinates": [[-105.280, 40.015], [-105.275, 40.015], [-105.270, 40.015], [-105.265, 40.015]]
            },
            "legs": [{
              "summary": "Arapahoe Rd",
              "annotation": {
                "congestion": ["low", "heavy", "severe"]
              },
              "steps": [{
                "name": "Arapahoe Rd",
                "distance": 1200.0,
                "duration": 95.0,
                "maneuver": { "type": "depart", "modifier": "straight", "location": [-105.280, 40.015] }
              }]
            }]
          }]
        }"#;
        let route = parse_osrm_route(json, "Boulder").expect("mapbox route");
        assert_eq!(route.segment_congestion, vec![0, 2, 3]);

        // Place directly on the route -> +1 min
        let (d_on, min_on) = estimate_route_detour_minutes(&route, 0, 40.015, -105.275);
        assert!(d_on < 5.0);
        assert_eq!(min_on, 1);

        // Place ~1.1km (~0.01 deg lat) off route -> several extra minutes
        let (d_off, min_off) = estimate_route_detour_minutes(&route, 0, 40.025, -105.275);
        assert!(d_off > 900.0);
        assert!(min_off >= 4);
    }

    #[tokio::test]
    async fn http_voice_transcript_executes_command_and_updates_status() {
        let app = make_test_app(std::env::temp_dir().join("gx470-nonexistent-voice"));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router = build_http_router(app.clone());
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });

        let payload = br#"{"transcript":"alerts only"}"#;
        let req = format!(
            "POST /api/voice/transcript HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            payload.len(),
            std::str::from_utf8(payload).unwrap()
        );
        let (status, _, body) = raw_http_request(addr, &req).await;
        assert_eq!(status, 200);
        let resp: serde_json::Value = serde_json::from_slice(&body).expect("json");
        assert_eq!(resp["accepted"], true);
        assert_eq!(resp["intent"], "voice_mode");

        let (st_code, _, st_body) = raw_http_request(
            addr,
            &format!("GET /api/status HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n"),
        )
        .await;
        assert_eq!(st_code, 200);
        let status_json: serde_json::Value = serde_json::from_slice(&st_body).expect("status");
        assert_eq!(status_json["voiceMode"], "alerts");

        server.abort();
    }

    #[test]
    fn parses_mapbox_searchbox_and_geocode_v6_responses() {
        let searchbox_json = br#"{
          "type": "FeatureCollection",
          "features": [
            {
              "type": "Feature",
              "geometry": { "type": "Point", "coordinates": [-105.2755, 40.0085] },
              "properties": {
                "mapbox_id": "poi.123",
                "name": "Starbucks",
                "full_address": "1352 College Avenue, Boulder, Colorado 80302, United States",
                "place_formatted": "Boulder, Colorado 80302, United States",
                "poi_category": ["coffee shop", "cafe"]
              }
            },
            {
              "type": "Feature",
              "geometry": { "type": "Point", "coordinates": [-105.2785, 40.0159] },
              "properties": {
                "mapbox_id": "addr.456",
                "name": "1212 Canyon Boulevard",
                "full_address": "1212 Canyon Boulevard, Boulder, Colorado 80302, United States",
                "place_formatted": "Boulder, Colorado 80302, United States",
                "feature_type": "address"
              }
            }
          ]
        }"#;
        let places = parse_mapbox_search_response(searchbox_json, 40.015, -105.278);
        assert_eq!(places.len(), 2);
        assert_eq!(places[0].id, "poi.123");
        assert_eq!(places[0].name, "Starbucks");
        assert_eq!(places[0].subtitle, "1352 College Avenue, Boulder, Colorado 80302");
        assert_eq!(places[0].category, "coffee shop");

        // Address result strips redundant repeating street name from subtitle
        assert_eq!(places[1].name, "1212 Canyon Boulevard");
        assert_eq!(places[1].subtitle, "Boulder, Colorado 80302");
        assert_eq!(places[1].category, "address");
    }

    #[test]
    fn mapbox_tile_style_urls_cache_keys_and_zoom_limits() {
        assert_eq!(TileStyle::VectorDark.cache_key_for(false), "esri-dark-base-v2");
        assert_eq!(TileStyle::VectorDark.cache_key_for(true), "mb-dark-v11-2x");
        assert_eq!(TileStyle::VectorLight.cache_key_for(true), "mb-light-v11-2x");
        assert_eq!(TileStyle::Satellite.cache_key_for(true), "mb-sat-streets-2x");
        assert_eq!(TileStyle::TopoLight.cache_key_for(true), "mb-outdoors-2x");
        assert_eq!(TileStyle::TopoDark.cache_key_for(true), "mb-outdoors-2x");
        assert_eq!(TileStyle::TopoLight.cache_key_for(false), "esri-topo");
        assert_eq!(TileStyle::TopoDark.cache_key_for(false), "esri-topo");

        assert_eq!(TileStyle::VectorDark.max_zoom_for(false), 16);
        assert_eq!(TileStyle::VectorDark.max_zoom_for(true), 18);

        let url = TileStyle::VectorDark.url_for(15, 6802, 12405, Some("pk.test-token"));
        assert_eq!(
            url,
            "https://api.mapbox.com/styles/v1/mapbox/dark-v11/tiles/256/15/6802/12405@2x?access_token=pk.test-token"
        );
        let fallback = TileStyle::VectorDark.url_for(15, 6802, 12405, None);
        assert!(fallback.contains("arcgisonline.com"));

        let dir = std::env::temp_dir();
        assert!(!TileCache::new_with_mapbox(dir.clone(), None).uses_mapbox());
        assert!(!TileCache::new_with_mapbox(dir.clone(), Some("   ".into())).uses_mapbox());
        assert!(TileCache::new_with_mapbox(dir, Some("pk.test-token".into())).uses_mapbox());
    }

    #[test]
    fn parses_mapbox_traffic_delay_and_clear_status() {
        let heavy_json = br#"{
          "code": "Ok",
          "routes": [{
            "distance": 16000.0,
            "duration": 1500.0,
            "duration_typical": 960.0,
            "geometry": { "type": "LineString", "coordinates": [[-105.28, 40.01], [-105.10, 39.95]] },
            "legs": [{
              "summary": "US-36 E",
              "annotation": { "congestion": ["low", "heavy"] },
              "steps": [{ "name": "US-36", "distance": 16000.0, "maneuver": { "type": "depart", "modifier": "straight", "location": [-105.28, 40.01] } }]
            }]
          }]
        }"#;
        let heavy = parse_osrm_route(heavy_json, "Denver").expect("heavy route");
        assert!(heavy.has_traffic_data);
        assert_eq!(heavy.traffic_delay_minutes, 9);
        assert_eq!(heavy.traffic_badge(), ("heavy", "+9 min traffic".to_string()));

        let clear_json = br#"{
          "code": "Ok",
          "routes": [{
            "distance": 8000.0,
            "duration": 600.0,
            "duration_typical": 590.0,
            "geometry": { "type": "LineString", "coordinates": [[-105.28, 40.01], [-105.20, 40.01]] },
            "legs": [{
              "summary": "Arapahoe Rd",
              "annotation": { "congestion": ["low", "low"] },
              "steps": [{ "name": "Arapahoe Rd", "distance": 8000.0, "maneuver": { "type": "depart", "modifier": "straight", "location": [-105.28, 40.01] } }]
            }]
          }]
        }"#;
        let clear = parse_osrm_route(clear_json, "Lafayette").expect("clear route");
        assert!(clear.has_traffic_data);
        assert_eq!(clear.traffic_delay_minutes, 0);
        assert_eq!(clear.traffic_badge(), ("clear", "Clear traffic".to_string()));
    }

    #[test]
    fn decodes_valhalla_polyline6_and_parses_valhalla_route() {
        // Precision-6 encoded points: (40.015000, -105.278000) -> (40.016000, -105.270000)
        // Lat1=40015000 (idx*2=80030000 -> `g{p`nA`), Lon1=-105278000 -> `xiyjdD`
        let encode6 = |pts: &[[f64; 2]]| -> String {
            let mut s = String::new();
            let mut plat = 0_i64;
            let mut plon = 0_i64;
            let mut push_val = |v: i64| {
                let mut u = if v < 0 { !(v << 1) } else { v << 1 };
                while u >= 0x20 {
                    s.push((((u & 0x1f) | 0x20) as u8 + 63) as char);
                    u >>= 5;
                }
                s.push((u as u8 + 63) as char);
            };
            for pt in pts {
                let lat = (pt[1] * 1e6).round() as i64;
                let lon = (pt[0] * 1e6).round() as i64;
                push_val(lat - plat);
                push_val(lon - plon);
                plat = lat;
                plon = lon;
            }
            s
        };

        let sample = vec![[-105.278, 40.015], [-105.274, 40.0155], [-105.270, 40.016]];
        let shape = encode6(&sample);
        let decoded = decode_polyline6(&shape);
        assert_eq!(decoded.len(), 3);
        assert!((decoded[0][0] - (-105.278)).abs() < 1e-5);
        assert!((decoded[2][1] - 40.016).abs() < 1e-5);

        let valhalla_json = serde_json::json!({
            "trip": {
                "units": "miles",
                "summary": { "length": 1.5, "time": 180.0 },
                "legs": [{
                    "shape": shape,
                    "maneuvers": [
                        {
                            "type": 1,
                            "instruction": "Drive east on Canyon Blvd.",
                            "street_names": ["Canyon Blvd"],
                            "length": 0.9,
                            "time": 110.0,
                            "begin_shape_index": 0
                        },
                        {
                            "type": 10,
                            "instruction": "Turn right onto 28th St.",
                            "street_names": ["28th St"],
                            "length": 0.6,
                            "time": 70.0,
                            "begin_shape_index": 1
                        }
                    ]
                }]
            },
            "alternates": [{
                "trip": {
                    "units": "miles",
                    "summary": { "length": 1.8, "time": 210.0 },
                    "legs": [{
                        "shape": shape,
                        "maneuvers": [
                            { "type": 1, "instruction": "Head north", "street_names": ["Pearl St"], "length": 1.8, "time": 210.0, "begin_shape_index": 0 }
                        ]
                    }]
                }
            }]
        });
        let bytes = serde_json::to_vec(&valhalla_json).unwrap();
        let routes = parse_valhalla_routes(&bytes, "28th St", &[]);
        assert_eq!(routes.len(), 2);
        assert_eq!(routes[0].eta_minutes, 3);
        assert_eq!(routes[0].steps.len(), 2);
        assert_eq!(routes[0].next_street, "28th St");
        assert!((routes[0].distance_m - 2414.0).abs() < 5.0);
    }

    #[test]
    fn places_store_offline_search_matches_home_work_favorites_and_recents() {
        let mut store = PlacesStore::seeded_default();
        store.set_work(SavedPlace::new("work", "Office", "1700 Lincoln St, Denver", 39.743, -104.986));
        store.record_recent(SavedPlace::new("rec-1", "Pearl Street Mall", "Downtown Boulder", 40.018, -105.279));

        let bldr = store.search_local("chautauqua", 40.015, -105.278);
        assert_eq!(bldr.len(), 1);
        assert_eq!(bldr[0].name, "Chautauqua Park");

        let denver = store.search_local("lincoln", 40.015, -105.278);
        assert_eq!(denver.len(), 1);
        assert_eq!(denver[0].category, "work");

        let recent = store.search_local("pearl", 40.015, -105.278);
        assert_eq!(recent.len(), 1);
        assert_eq!(recent[0].category, "recent");
    }

    #[test]
    fn corridor_tile_keys_bounds_count_and_deduplicates() {
        let coords: Vec<[f64; 2]> = (0..120)
            .map(|i| [-105.28 + (i as f64) * 0.003, 40.015 - (i as f64) * 0.002])
            .collect();
        let keys = TileCache::corridor_tile_keys(&coords, TileStyle::VectorDark, true);
        assert!(!keys.is_empty());
        assert!(keys.len() <= 48);
        let unique: std::collections::HashSet<_> = keys.iter().copied().collect();
        assert_eq!(unique.len(), keys.len());
    }

    #[test]
    fn ytm_upgrade_artwork_url_normalizes_google_and_ytimg() {
        assert_eq!(
            upgrade_artwork_url(
                "https://yt3.googleusercontent.com/abc123=w120-h120-l90-rj",
                544
            ),
            "https://yt3.googleusercontent.com/abc123=w544-h544-l90-rj"
        );
        assert_eq!(
            upgrade_artwork_url("https://lh3.googleusercontent.com/xyz=s64-c-mo", 256),
            "https://lh3.googleusercontent.com/xyz=s256-c-l90-rj"
        );
        assert_eq!(
            upgrade_artwork_url(
                "https://i.ytimg.com/vi/K8v_DaCcORQ/hqdefault.jpg?sqp=-oaymwE",
                256
            ),
            "https://i.ytimg.com/vi/K8v_DaCcORQ/hqdefault.jpg"
        );
        assert_eq!(upgrade_artwork_url("   ", 256), "");
    }

    #[test]
    fn ytm_dominant_accent_extracts_vibrant_color_and_falls_back_for_grey() {
        let w = 24u32;
        let h = 24u32;
        let mut orange = Vec::with_capacity((w * h * 4) as usize);
        let mut grey = Vec::with_capacity((w * h * 4) as usize);
        for _ in 0..(w * h) {
            orange.extend_from_slice(&[215, 92, 34, 255]);
            grey.extend_from_slice(&[90, 92, 95, 255]);
        }
        let vibrant = dominant_accent_rgb(&orange, w, h);
        assert!(vibrant[0] > 170 && vibrant[0] > vibrant[1] && vibrant[1] > vibrant[2]);
        let neutral = dominant_accent_rgb(&grey, w, h);
        assert_eq!(neutral, [200, 169, 126]);
    }

    #[test]
    fn ytm_parses_innertube_search_suggestions_radio_and_playlist_browse() {
        let song_json = serde_json::json!({
            "contents": {
                "musicResponsiveListItemRenderer": {
                    "playlistItemData": { "videoId": "K8v_DaCcORQ" },
                    "flexColumns": [
                        { "musicResponsiveListItemFlexColumnRenderer": { "text": { "runs": [{"text": "Midnight City"}] } } },
                        { "musicResponsiveListItemFlexColumnRenderer": { "text": { "runs": [{"text": "M83 • Hurry Up, We're Dreaming • 4:04"}] } } },
                        { "musicResponsiveListItemFlexColumnRenderer": { "text": { "runs": [{"text": "808M plays"}] } } }
                    ],
                    "thumbnail": { "musicThumbnailRenderer": { "thumbnail": { "thumbnails": [
                        { "url": "https://yt3.googleusercontent.com/art=w120-h120-l90-rj" }
                    ] } } }
                }
            }
        });
        let songs = parse_innertube_song_search(&song_json);
        assert_eq!(songs.len(), 1);
        assert_eq!(songs[0].id, "K8v_DaCcORQ");
        assert_eq!(songs[0].title, "Midnight City");
        assert_eq!(songs[0].artist, "M83");
        assert_eq!(songs[0].album, "Hurry Up, We're Dreaming");
        assert_eq!(songs[0].duration_sec, 244);
        assert!(songs[0].artwork_url.contains("w544-h544-l90-rj"));

        let sug_json = serde_json::json!({
            "contents": [
                { "searchSuggestionRenderer": { "suggestion": { "runs": [{"text": "midnight"}, {"text": " city"}] } } },
                { "searchSuggestionRenderer": { "suggestion": { "runs": [{"text": "Midnight City"}] } } },
                { "searchSuggestionRenderer": { "suggestion": { "runs": [{"text": "midnight city m83"}] } } }
            ]
        });
        let sugs = parse_innertube_suggestions(&sug_json);
        assert_eq!(sugs, vec!["midnight city", "midnight city m83"]);

        let radio_json = serde_json::json!({
            "contents": [
                {
                    "playlistPanelVideoRenderer": {
                        "videoId": "oEEI6wDOKks",
                        "title": { "runs": [{"text": "My Tears Are Becoming a Sea"}] },
                        "longBylineText": { "runs": [{"text": "M83 • Hurry Up, We're Dreaming • 2011"}] },
                        "lengthText": { "runs": [{"text": "2:32"}] },
                        "thumbnail": { "thumbnails": [{"url": "https://yt3.googleusercontent.com/r1=w120-h120-l90-rj"}] }
                    }
                }
            ]
        });
        let radio = parse_innertube_radio_queue(&radio_json);
        assert_eq!(radio.len(), 1);
        assert_eq!(radio[0].id, "oEEI6wDOKks");
        assert_eq!(radio[0].duration_sec, 152);

        let pl_search_json = serde_json::json!({
            "contents": {
                "musicResponsiveListItemRenderer": {
                    "navigationEndpoint": { "browseEndpoint": { "browseId": "VLPL123" } },
                    "flexColumns": [
                        { "musicResponsiveListItemFlexColumnRenderer": { "text": { "runs": [{"text": "Late Night Drive"}] } } },
                        { "musicResponsiveListItemFlexColumnRenderer": { "text": { "runs": [{"text": "Synthwave · 28K views"}] } } }
                    ],
                    "thumbnail": { "musicThumbnailRenderer": { "thumbnail": { "thumbnails": [{"url": "https://i.ytimg.com/vi/abc/hqdefault.jpg?sqp=-o"}] } } }
                }
            }
        });
        let pls = parse_innertube_playlist_search(&pl_search_json);
        assert_eq!(pls.len(), 1);
        assert_eq!(pls[0].id, "PL123");
        assert_eq!(pls[0].browse_id, "VLPL123");
        assert_eq!(pls[0].artwork_url, "https://i.ytimg.com/vi/abc/hqdefault.jpg");

        let pl_tracks_json = serde_json::json!({
            "contents": {
                "musicResponsiveListItemRenderer": {
                    "playlistItemData": { "videoId": "85Z4NGO1lk8" },
                    "flexColumns": [
                        { "musicResponsiveListItemFlexColumnRenderer": { "text": { "runs": [{"text": "Release"}] } } },
                        { "musicResponsiveListItemFlexColumnRenderer": { "text": { "runs": [{"text": "Adieu Aru"}] } } },
                        { "musicResponsiveListItemFlexColumnRenderer": { "text": { "runs": [{"text": "Release"}] } } }
                    ],
                    "fixedColumns": [
                        { "musicResponsiveListItemFixedColumnRenderer": { "text": { "runs": [{"text": "3:41"}] } } }
                    ]
                }
            }
        });
        let tracks = parse_innertube_playlist_tracks(&pl_tracks_json);
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].duration_sec, 221);
        assert_eq!(tracks[0].artist, "Adieu Aru");
    }

    #[test]
    fn ytm_local_playback_shuffle_repeat_like_and_one_second_tick() {
        let mut snap = YtmSnapshot::demo_default();
        assert!(!snap.now_playing.shuffle);
        snap.apply_local_command(&YtmCommand::ToggleShuffle);
        assert!(snap.now_playing.shuffle);

        snap.apply_local_command(&YtmCommand::CycleRepeat);
        assert_eq!(snap.now_playing.repeat_mode, YtmRepeatMode::All);
        snap.apply_local_command(&YtmCommand::CycleRepeat);
        assert_eq!(snap.now_playing.repeat_mode, YtmRepeatMode::One);

        let before_like = snap.now_playing.liked;
        snap.apply_local_command(&YtmCommand::ToggleLike);
        assert_ne!(snap.now_playing.liked, before_like);
        assert_eq!(snap.queue[0].liked, snap.now_playing.liked);

        snap.apply_local_command(&YtmCommand::PlayPause);
        assert!(snap.now_playing.playing);
        snap.now_playing.elapsed_sec = snap.now_playing.duration_sec - 1;
        assert!(snap.tick_one_second());
        // RepeatOne loops back to 0 without changing track
        assert_eq!(snap.now_playing.elapsed_sec, 0);
        assert_eq!(snap.active_queue_index, 0);

        // RepeatOff at last track advances or stops cleanly
        snap.apply_local_command(&YtmCommand::CycleRepeat);
        assert_eq!(snap.now_playing.repeat_mode, YtmRepeatMode::Off);
        snap.apply_local_command(&YtmCommand::ToggleShuffle);
        assert!(!snap.now_playing.shuffle);
        let last = snap.queue.len() - 1;
        snap.apply_local_command(&YtmCommand::PlayQueueIndex { index: last });
        snap.now_playing.elapsed_sec = snap.now_playing.duration_sec - 1;
        assert!(snap.tick_one_second());
        assert!(!snap.now_playing.playing);
        assert_eq!(snap.now_playing.elapsed_sec, snap.now_playing.duration_sec);
    }

    #[test]
    fn voice_intent_parser_handles_music_commands_without_breaking_nav() {
        assert_eq!(
            parse_voice_intent("play Midnight City"),
            Some(VoiceIntent::MusicPlayQuery("Midnight City".into()))
        );
        assert_eq!(
            parse_voice_intent("Hey Car, put on Khruangbin"),
            Some(VoiceIntent::MusicPlayQuery("Khruangbin".into()))
        );
        assert_eq!(parse_voice_intent("pause music"), Some(VoiceIntent::MusicPause));
        assert_eq!(parse_voice_intent("resume"), Some(VoiceIntent::MusicResume));
        assert_eq!(parse_voice_intent("next song"), Some(VoiceIntent::MusicNext));
        assert_eq!(parse_voice_intent("previous track"), Some(VoiceIntent::MusicPrev));
        assert_eq!(parse_voice_intent("shuffle on"), Some(VoiceIntent::MusicSetShuffle(true)));
        assert_eq!(parse_voice_intent("turn off shuffle"), Some(VoiceIntent::MusicSetShuffle(false)));
        assert_eq!(parse_voice_intent("like this song"), Some(VoiceIntent::MusicLike));
        assert_eq!(parse_voice_intent("start radio"), Some(VoiceIntent::MusicStartRadio));
        assert_eq!(parse_voice_intent("play radio"), Some(VoiceIntent::MusicStartRadio));

        // Existing navigation intents remain intact
        assert_eq!(parse_voice_intent("stop"), Some(VoiceIntent::CancelRoute));
        assert_eq!(parse_voice_intent("cancel navigation"), Some(VoiceIntent::CancelRoute));
        assert_eq!(parse_voice_intent("navigate home"), Some(VoiceIntent::NavigateHome));
        assert_eq!(
            parse_voice_intent("navigate to Boulder Bookstore"),
            Some(VoiceIntent::NavigateTo("Boulder Bookstore".into()))
        );
    }

    #[tokio::test]
    async fn ytm_ws_roundtrip_preserves_accent_and_syncs_extended_fields() {
        let app = make_test_app(std::env::temp_dir().join("gx470-ytm-ws-test"));
        {
            let mut st = app.state.lock().expect("state lock");
            st.ytm_snapshot.now_playing.accent_rgb = [165, 57, 85];
        }
        let mut ui_rx = app.ui_events_tx.subscribe();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let ws_app = app.clone();
        let server = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                tokio::spawn(handle_ws_stream(stream, ws_app.clone()));
            }
        });

        let (mut ytm_ws, _) = connect_async(format!("ws://{addr}/ws/ytm"))
            .await
            .expect("ytm ws connect");

        // Server asks extension to sync on connect
        let init_cmd = ytm_ws.next().await.unwrap().unwrap().into_text().unwrap();
        assert!(init_cmd.contains("requestSync"));

        // Send StateSync matching current artwork_url with liked/shuffle/repeat fields
        let payload = serde_json::json!({
            "type": "stateSync",
            "nowPlaying": {
                "videoId": "K8v_DaCcORQ",
                "title": "Midnight City",
                "artist": "M83",
                "album": "Hurry Up, We're Dreaming",
                "playlist": "",
                "artworkUrl": "https://i.ytimg.com/vi/K8v_DaCcORQ/hqdefault.jpg",
                "playing": true,
                "elapsedSec": 45,
                "durationSec": 244,
                "liked": true,
                "shuffle": true,
                "repeatMode": "all"
            },
            "playlists": [],
            "queue": [],
            "activeQueueIndex": 0
        });
        ytm_ws
            .send(Message::text(payload.to_string()))
            .await
            .unwrap();

        let mut synced = None;
        for _ in 0..10 {
            if let Ok(Ok(RuntimeUiEvent::YtmUpdated(snap))) =
                tokio::time::timeout(std::time::Duration::from_millis(500), ui_rx.recv()).await
                && snap.now_playing.playing
                && snap.connected
            {
                synced = Some(snap);
                break;
            }
        }
        let synced = synced.expect("expected synced YTM state");
        assert_eq!(synced.source_label, "Live Bridge");
        assert_eq!(synced.now_playing.accent_rgb, [165, 57, 85]);
        assert_eq!(synced.now_playing.playlist, "Late Night Drive");
        assert!(synced.now_playing.shuffle);
        assert_eq!(synced.now_playing.repeat_mode, YtmRepeatMode::All);

        // Verify new idempotent SetPlaying command serializes and arrives over WS
        RuntimeHandle::from_app(app).send_ytm_command(YtmCommand::SetPlaying { playing: false });
        let ws_cmd = tokio::time::timeout(std::time::Duration::from_millis(500), ytm_ws.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap()
            .into_text()
            .unwrap();
        assert!(ws_cmd.contains("setPlaying"));
        assert!(ws_cmd.contains("\"playing\":false"));

        drop(ytm_ws);
        server.abort();
    }

    #[tokio::test]
    async fn ytm_library_store_persists_likes_pins_recents_and_searches_locally() {
        let temp_dir = std::env::temp_dir().join(format!(
            "gx470-ytm-store-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::create_dir_all(&temp_dir).unwrap();
        let store_path = temp_dir.join("ytm_library.json");

        let mut store = YtmLibraryStore::load_or_default(&store_path);
        let custom_track = YtmTrack {
            id: "test-vid-99".to_string(),
            title: "Red Eyes".to_string(),
            artist: "The War on Drugs".to_string(),
            album: "Lost in the Dream".to_string(),
            duration: "4:59".to_string(),
            duration_sec: 299,
            artwork_url: String::new(),
            liked: false,
        };
        store.set_liked(&custom_track, true);
        assert!(store.is_liked("test-vid-99"));

        store.record_recent_track(custom_track.clone());
        store.record_recent_search("War on Drugs");

        let custom_pl = YtmPlaylist {
            id: "pl-trail-mix".to_string(),
            title: "Mountain Pass Mix".to_string(),
            subtitle: "8 tracks • Custom".to_string(),
            track_count: 8,
            artwork_url: String::new(),
            browse_id: "VLPLtrailmix".to_string(),
            pinned: false,
        };
        assert!(store.toggle_pin_playlist(custom_pl.clone()));
        assert!(store.is_pinned("pl-trail-mix", "VLPLtrailmix"));

        // Reload fresh from disk and assert persistence
        let reloaded = YtmLibraryStore::load_or_default(&store_path);
        assert!(reloaded.is_liked("test-vid-99"));
        assert!(reloaded.is_pinned("pl-trail-mix", "VLPLtrailmix"));
        assert_eq!(reloaded.recent_tracks()[0].id, "test-vid-99");
        assert_eq!(reloaded.recent_searches()[0], "War on Drugs");

        let merged = reloaded.merged_playlists(&[custom_pl.clone()]);
        assert_eq!(merged[0].id, "liked-songs");
        assert!(merged.iter().any(|p| p.id == "pl-trail-mix" && p.pinned));
        assert_eq!(
            merged.iter().filter(|p| p.id == "pl-trail-mix").count(),
            1,
            "duplicate pinned playlist should be deduplicated"
        );

        let (found_tracks, found_playlists) = reloaded.search_local("mountain");
        assert!(found_tracks.is_empty());
        assert_eq!(found_playlists.len(), 1);
        assert_eq!(found_playlists[0].title, "Mountain Pass Mix");

        let (found_songs, _) = reloaded.search_local("red eyes");
        assert_eq!(found_songs.len(), 1);
        assert!(found_songs[0].liked);

        // Toggle pin off and persist
        let mut mut_store = reloaded;
        assert!(!mut_store.toggle_pin_playlist(custom_pl));
        let reloaded_again = YtmLibraryStore::load_or_default(&store_path);
        assert!(!reloaded_again.is_pinned("pl-trail-mix", "VLPLtrailmix"));

        // Check /api/ytm/library endpoint & test audio guard
        assert!(StandaloneAudioPlayer::is_audio_disabled());
        let app = make_test_app(temp_dir.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router = build_http_router(app);
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        let (status, _, body) = raw_http_request(
            addr,
            &format!("GET /api/ytm/library HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n"),
        )
        .await;
        assert_eq!(status, 200);
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert!(json["likedTracks"].is_array());
        assert!(json["pinnedPlaylists"].is_array());
        assert!(json["recentTracks"].is_array());
        assert!(json["recentSearches"].is_array());
        server.abort();

        let _ = std::fs::remove_dir_all(temp_dir);
    }

    #[test]
    fn navidrome_subsonic_parsers_and_stream_urls_work() {
        let cfg = NavidromeConfig::new("http://127.0.0.1:4533/", "mitchell", "s3cr&t");
        assert_eq!(cfg.base_url, "http://127.0.0.1:4533");

        let stream = cfg.stream_url("subsonic:tr-42");
        assert!(stream.starts_with("http://127.0.0.1:4533/rest/stream.view?id=tr-42&"));
        assert!(stream.contains("u=mitchell"));
        assert!(stream.contains("p=s3cr%26t"));
        assert!(stream.contains("c=gx470"));

        let cover = cfg.cover_art_url("al-77");
        assert!(cover.starts_with("http://127.0.0.1:4533/rest/getCoverArt.view?id=al-77&size=512&"));

        let search_json = br#"{
          "subsonic-response": {
            "status": "ok",
            "searchResult3": {
              "song": [
                {
                  "id": "tr-1",
                  "title": "Texas Sun",
                  "artist": "Khruangbin",
                  "album": "Texas Sun",
                  "duration": 252,
                  "coverArt": "al-9"
                },
                {
                  "id": 9001,
                  "title": "Midnight Pass",
                  "artist": "",
                  "duration": 185
                }
              ]
            }
          }
        }"#;
        let songs = parse_subsonic_search(search_json, &cfg);
        assert_eq!(songs.len(), 2);
        assert_eq!(songs[0].id, "subsonic:tr-1");
        assert_eq!(songs[0].duration, "4:12");
        assert!(songs[0].artwork_url.contains("/rest/getCoverArt.view?id=al-9"));
        assert_eq!(songs[1].id, "subsonic:9001");
        assert_eq!(songs[1].artist, "Unknown Artist");
        assert_eq!(songs[1].artwork_url, "");

        let playlists_json = br#"{
          "subsonic-response": {
            "status": "ok",
            "playlists": {
              "playlist": [
                {
                  "id": "pl-overland",
                  "name": "Overland Classics",
                  "songCount": 18,
                  "owner": "mitchell",
                  "coverArt": "pl-overland"
                }
              ]
            }
          }
        }"#;
        let playlists = parse_subsonic_playlists(playlists_json, &cfg);
        assert_eq!(playlists.len(), 1);
        assert_eq!(playlists[0].id, "subsonic:pl-overland");
        assert_eq!(playlists[0].browse_id, "subsonic:pl-overland");
        assert_eq!(playlists[0].track_count, 18);
        assert!(playlists[0].subtitle.contains("Navidrome (mitchell)"));

        let playlist_tracks_json = br#"{
          "subsonic-response": {
            "status": "ok",
            "playlist": {
              "id": "pl-overland",
              "entry": [
                {
                  "id": "tr-1",
                  "title": "Texas Sun",
                  "artist": "Khruangbin",
                  "duration": 252
                }
              ]
            }
          }
        }"#;
        let pl_tracks = parse_subsonic_playlist_tracks(playlist_tracks_json, &cfg);
        assert_eq!(pl_tracks.len(), 1);
        assert_eq!(pl_tracks[0].title, "Texas Sun");

        let failed_json = br#"{"subsonic-response":{"status":"failed"}}"#;
        assert!(parse_subsonic_search(failed_json, &cfg).is_empty());
        assert!(parse_subsonic_playlists(failed_json, &cfg).is_empty());
    }

    #[test]
    fn ytm_auth_config_builds_signin_args_and_detects_saved_profile() {
        let temp_dir = std::env::temp_dir().join(format!(
            "gx470-ytm-auth-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let profile_dir = temp_dir.join("chromium-profile");
        let ext_dir = temp_dir.join("ext");
        std::fs::create_dir_all(&ext_dir).unwrap();

        let cfg = YtmAuthConfig {
            profile_dir: profile_dir.clone(),
            extension_dir: ext_dir.clone(),
            chromium_bin: None,
        };
        assert!(!cfg.has_saved_profile());

        let signin_args = cfg.build_chromium_args(true);
        assert!(signin_args.iter().any(|a| a == "--window-size=960,1280"));
        assert!(signin_args
            .iter()
            .any(|a| a.starts_with("--app=https://accounts.google.com/ServiceLogin")));
        assert!(signin_args
            .iter()
            .any(|a| a == &format!("--user-data-dir={}", profile_dir.display())));
        assert!(signin_args
            .iter()
            .any(|a| a == &format!("--load-extension={}", ext_dir.display())));

        let home_args = cfg.build_chromium_args(false);
        assert!(!home_args.iter().any(|a| a.starts_with("--window-size=")));
        assert!(home_args
            .iter()
            .any(|a| a == "--app=https://music.youtube.com"));

        std::fs::create_dir_all(profile_dir.join("Default/Network")).unwrap();
        std::fs::write(profile_dir.join("Default/Network/Cookies"), b"sqlite").unwrap();
        assert!(cfg.has_saved_profile());

        assert!(YtmAuthManager::is_launch_disabled());
        let mgr = YtmAuthManager::new(cfg);
        assert!(mgr.has_saved_profile());
        assert!(mgr.launch_browser(true).is_ok());
        mgr.clear_saved_profile().unwrap();
        assert!(!mgr.has_saved_profile());

        let _ = std::fs::remove_dir_all(temp_dir);
    }

    #[tokio::test]
    async fn ytm_ws_auth_flow_updates_signed_in_and_clears_auth_in_progress() {
        let temp_dir = std::env::temp_dir().join(format!(
            "gx470-ytm-ws-auth-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::create_dir_all(&temp_dir).unwrap();
        let app = make_test_app(temp_dir.clone());
        let router = build_http_router(app.clone());
        let http_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let http_addr = http_listener.local_addr().unwrap();
        let http_server = tokio::spawn(async move {
            let _ = axum::serve(http_listener, router).await;
        });

        let ws_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let ws_addr = ws_listener.local_addr().unwrap();
        let ws_app = app.clone();
        let ws_server = tokio::spawn(async move {
            while let Ok((stream, _)) = ws_listener.accept().await {
                tokio::spawn(handle_ws_stream(stream, ws_app.clone()));
            }
        });

        let (mut ytm_ws, _) = connect_async(format!("ws://{ws_addr}/ws/ytm"))
            .await
            .expect("ytm ws connect");
        let _init_cmd = ytm_ws.next().await.unwrap().unwrap().into_text().unwrap();

        // Trigger sign-in over HTTP endpoint -> WS receives openSignIn and authInProgress turns true
        let (status, _, body) = raw_http_request(
            http_addr,
            &format!(
                "POST /api/ytm/auth/signin HTTP/1.1\r\nHost: {http_addr}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            ),
        )
        .await;
        assert_eq!(status, 200);
        let snap_after_start: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(snap_after_start["authInProgress"], true);

        let ws_cmd = tokio::time::timeout(std::time::Duration::from_millis(500), ytm_ws.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap()
            .into_text()
            .unwrap();
        assert!(ws_cmd.contains("openSignIn"));

        // Send StateSync reporting successful Google sign-in
        let mut ui_rx = app.ui_events_tx.subscribe();
        let payload = serde_json::json!({
            "type": "stateSync",
            "nowPlaying": {
                "videoId": "K8v_DaCcORQ",
                "title": "Midnight City",
                "artist": "M83",
                "playing": true,
                "elapsedSec": 12,
                "durationSec": 244
            },
            "playlists": [],
            "queue": [],
            "activeQueueIndex": 0,
            "signedIn": true,
            "accountName": "Mitchell Peterson"
        });
        ytm_ws
            .send(Message::text(payload.to_string()))
            .await
            .unwrap();

        let mut synced = None;
        for _ in 0..10 {
            if let Ok(Ok(RuntimeUiEvent::YtmUpdated(snap))) =
                tokio::time::timeout(std::time::Duration::from_millis(500), ui_rx.recv()).await
                && snap.signed_in
            {
                synced = Some(snap);
                break;
            }
        }
        let synced = synced.expect("expected signedIn YtmUpdated event");
        assert!(synced.signed_in);
        assert!(!synced.auth_in_progress);
        assert_eq!(synced.account_name, "Mitchell Peterson");
        assert_eq!(synced.source_label, "Google Account");
        assert_eq!(synced.auth_status, "Signed in as Mitchell Peterson");

        // Trigger sign-out over HTTP endpoint
        let (out_status, _, out_body) = raw_http_request(
            http_addr,
            &format!(
                "POST /api/ytm/auth/signout HTTP/1.1\r\nHost: {http_addr}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            ),
        )
        .await;
        assert_eq!(out_status, 200);
        let snap_after_out: serde_json::Value = serde_json::from_slice(&out_body).unwrap();
        assert_eq!(snap_after_out["signedIn"], false);
        assert_eq!(snap_after_out["accountName"], "");

        let ws_signout = tokio::time::timeout(std::time::Duration::from_millis(500), ytm_ws.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap()
            .into_text()
            .unwrap();
        assert!(ws_signout.contains("signOut"));

        drop(ytm_ws);
        ws_server.abort();
        http_server.abort();
        let _ = std::fs::remove_dir_all(temp_dir);
    }

    #[test]
    fn comms_store_messages_calls_and_persistence_roundtrip() {
        assert_eq!(normalize_digits("(303) 555-0148"), "3035550148");
        assert_eq!(initials_for("Alex Rivera", ""), "AR");
        assert_eq!(initials_for("Mom", ""), "M");
        assert_eq!(initials_for("", "3035550148"), "#");
        assert_eq!(format_phone_number("3035550148"), "(303) 555-0148");
        assert_eq!(format_phone_number("13035550148"), "+1 (303) 555-0148");
        assert_eq!(format_phone_number("303555"), "(303) 555");
        assert_eq!(format_phone_number("5550148"), "555-0148");
        assert_eq!(format_call_duration(42), "00:42");
        assert_eq!(format_call_duration(3852), "1:04:12");

        let temp_dir = std::env::temp_dir().join(format!(
            "gx470-comms-test-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let path = temp_dir.join("comms.json");
        let mut store = CommsStore::load_or_seeded_default_at(&path);
        assert_eq!(store.snapshot().contacts.len(), 5);
        assert_eq!(store.snapshot().threads.len(), 4);
        assert_eq!(store.snapshot().unread_total, 2);

        assert_eq!(
            store.resolve_contact("sarah").map(|c| c.name.as_str()),
            Some("Sarah Chen")
        );
        assert_eq!(
            store.resolve_contact("7205550117").map(|c| c.name.as_str()),
            Some("Mom")
        );

        let initial_unread = store.snapshot().unread_total;
        let (tid, toast) = store.receive_incoming_message(
            "Mom",
            "(720) 555-0117",
            "Save some trail photos!",
            MessageTransport::Sms,
            1_700_001_000_000,
        );
        assert_eq!(store.snapshot().threads[0].id, tid);
        assert_eq!(toast.sender_name, "Mom");
        assert_eq!(store.snapshot().unread_total, initial_unread + 1);
        assert!(store.snapshot().incoming_toast.is_some());

        let (sent_name, sent_msg) = store
            .send_message(&tid, "Will do!", 1_700_001_005_000)
            .expect("send message");
        assert_eq!(sent_name, "Mom");
        assert_eq!(sent_msg.body, "Will do!");
        assert!(store.snapshot().incoming_toast.is_none());
        assert_eq!(store.snapshot().threads[0].unread_count, 0);

        let (_, new_name, _) = store
            .send_message_to_recipient("3035559988", "Testing new contact", 1_700_001_010_000)
            .expect("send to phone number");
        assert_eq!(new_name, "(303) 555-9988");

        // Incoming -> answer -> tick -> controls -> end
        let incoming = store.receive_incoming_call(
            "Alex Rivera",
            "(303) 555-0148",
            "Mobile",
            1_700_001_020_000,
            true,
        );
        assert_eq!(incoming.phase, CallPhase::Incoming);
        assert!(store.answer_call(1_700_001_021_000));
        assert!(store.tick_active_call(1_700_001_063_000));
        assert_eq!(store.snapshot().active_call.as_ref().unwrap().duration_secs, 42);
        assert!(store.toggle_mute());
        assert_eq!(store.toggle_audio_route(), AudioRoute::PhoneHandset);
        store.append_dtmf("5");
        store.set_call_minimized(true);
        let (rec, paused_ytm) = store.end_call(1_700_001_063_000).expect("end call");
        assert!(paused_ytm);
        assert_eq!(rec.direction, CallDirection::Incoming);
        assert_eq!(rec.duration_secs, 42);
        assert!(store.snapshot().active_call.is_none());

        // Outgoing -> connect -> end logs Outgoing
        store.start_outgoing_call("sarah", 1_700_001_070_000, false);
        assert!(store.connect_dialing_call(1_700_001_072_000));
        let (out_rec, _) = store.end_call(1_700_001_080_000).expect("end outgoing");
        assert_eq!(out_rec.direction, CallDirection::Outgoing);

        // Ringing declined before answer logs Missed
        store.receive_incoming_call("Mom", "(720) 555-0117", "Home", 1_700_001_090_000, false);
        let (missed_rec, _) = store.end_call(1_700_001_092_000).expect("decline call");
        assert_eq!(missed_rec.direction, CallDirection::Missed);
        assert_eq!(missed_rec.duration_label, "Declined");

        // Reload persisted state from disk and verify cleanup of transient overlays
        let reloaded = CommsStore::load_or_seeded_default_at(&path);
        assert!(reloaded.snapshot().active_call.is_none());
        assert!(reloaded.snapshot().incoming_toast.is_none());
        assert!(reloaded
            .snapshot()
            .threads
            .iter()
            .any(|t| t.phone_number == "(303) 555-9988"));
        assert_eq!(reloaded.snapshot().recent_calls[0].contact_name, "Mom");

        let _ = std::fs::remove_dir_all(temp_dir);
    }

    #[tokio::test]
    async fn voice_parses_communications_intents_and_executes_flows() {
        assert_eq!(
            parse_voice_intent("Hey Car, call Alex"),
            Some(VoiceIntent::CallContact("Alex".to_string()))
        );
        assert_eq!(
            parse_voice_intent("dial 303 555 0194"),
            Some(VoiceIntent::CallContact("303 555 0194".to_string()))
        );
        assert_eq!(
            parse_voice_intent("phone mom"),
            Some(VoiceIntent::CallContact("mom".to_string()))
        );
        assert_eq!(
            parse_voice_intent("text alex on my way"),
            Some(VoiceIntent::SendMessage {
                recipient: "alex".to_string(),
                body: "on my way".to_string(),
            })
        );
        assert_eq!(
            parse_voice_intent("text 303 555 0194 almost there"),
            Some(VoiceIntent::SendMessage {
                recipient: "303 555 0194".to_string(),
                body: "almost there".to_string(),
            })
        );
        assert_eq!(
            parse_voice_intent("send a text to mom be there in 10"),
            Some(VoiceIntent::SendMessage {
                recipient: "mom".to_string(),
                body: "be there in 10".to_string(),
            })
        );
        assert_eq!(
            parse_voice_intent("message sarah: grabbing coffee"),
            Some(VoiceIntent::SendMessage {
                recipient: "sarah".to_string(),
                body: "grabbing coffee".to_string(),
            })
        );
        assert_eq!(
            parse_voice_intent("read my messages"),
            Some(VoiceIntent::ReadLatestMessage)
        );
        assert_eq!(
            parse_voice_intent("read last message"),
            Some(VoiceIntent::ReadLatestMessage)
        );
        assert_eq!(
            parse_voice_intent("reply sounds good"),
            Some(VoiceIntent::ReplyMessage("sounds good".to_string()))
        );
        assert_eq!(parse_voice_intent("answer call"), Some(VoiceIntent::AnswerCall));
        assert_eq!(parse_voice_intent("pick up"), Some(VoiceIntent::AnswerCall));
        assert_eq!(parse_voice_intent("hang up"), Some(VoiceIntent::EndCall));
        assert_eq!(parse_voice_intent("end call"), Some(VoiceIntent::EndCall));

        let temp_dir = std::env::temp_dir().join(format!(
            "gx470-comms-voice-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&temp_dir).unwrap();
        let app = make_test_app(temp_dir.clone());
        let handle = RuntimeHandle::from_app(app);

        handle.comms_start_voice_reply("t-alex".to_string());
        assert_eq!(
            handle.snapshot_comms().voice_reply_thread_id.as_deref(),
            Some("t-alex")
        );
        assert_eq!(
            handle.execute_voice_transcript("Heading up the canyon now".to_string()),
            Some("comms_voice_reply")
        );
        let snap = handle.snapshot_comms();
        assert!(snap.voice_reply_thread_id.is_none());
        assert_eq!(
            snap.threads[0].messages.last().map(|m| m.body.as_str()),
            Some("Heading up the canyon now")
        );

        assert_eq!(
            handle.execute_voice_transcript("text sarah grabbing trail snacks".to_string()),
            Some("comms_send")
        );
        let snap_after_send = handle.snapshot_comms();
        assert_eq!(snap_after_send.threads[0].contact_name, "Sarah Chen");
        assert_eq!(
            snap_after_send.threads[0].messages.last().map(|m| m.body.as_str()),
            Some("grabbing trail snacks")
        );

        let _ = std::fs::remove_dir_all(temp_dir);
    }

    #[tokio::test]
    async fn http_comms_endpoints_drive_messages_and_call_actions() {
        let temp_dir = std::env::temp_dir().join(format!(
            "gx470-comms-http-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&temp_dir).unwrap();
        let app = make_test_app(temp_dir.clone());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router = build_http_router(app);
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });

        let (status, _, body) = raw_http_request(
            addr,
            &format!("GET /api/comms/status HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n"),
        )
        .await;
        assert_eq!(status, 200);
        let initial: serde_json::Value = serde_json::from_slice(&body).unwrap();
        let initial_unread = initial["unreadTotal"].as_u64().unwrap();
        assert!(initial["threads"].is_array());
        assert!(initial["contacts"].is_array());
        assert!(initial["recentCalls"].is_array());

        let inc_payload = r#"{"sender":"Sarah Chen","phone":"(303) 555-0192","body":"Coffee is ready!","transport":"rcs"}"#;
        let (status, _, body) = raw_http_request(
            addr,
            &format!(
                "POST /api/comms/messages/incoming HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{inc_payload}",
                inc_payload.len()
            ),
        )
        .await;
        assert_eq!(status, 200);
        let after_inc: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(after_inc["unreadTotal"].as_u64(), Some(initial_unread + 1));
        assert_eq!(after_inc["incomingToast"]["body"], "Coffee is ready!");
        let tid = after_inc["incomingToast"]["threadId"].as_str().unwrap().to_string();

        let send_payload = format!(r#"{{"threadId":"{tid}","body":"On my way!"}}"#);
        let (status, _, body) = raw_http_request(
            addr,
            &format!(
                "POST /api/comms/messages/send HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{send_payload}",
                send_payload.len()
            ),
        )
        .await;
        assert_eq!(status, 200);
        let after_send: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert!(after_send["incomingToast"].is_null());

        // Simulate incoming call and walk through actions
        let sim_payload = r#"{"name":"Alex Rivera","phone":"(303) 555-0148","label":"Mobile"}"#;
        let (status, _, body) = raw_http_request(
            addr,
            &format!(
                "POST /api/comms/call/simulate HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{sim_payload}",
                sim_payload.len()
            ),
        )
        .await;
        assert_eq!(status, 200);
        let ringing: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(ringing["activeCall"]["phase"], "incoming");

        for (action_json, check_field, expected) in [
            (r#"{"action":"answer"}"#, "phase", serde_json::json!("active")),
            (r#"{"action":"mute"}"#, "muted", serde_json::json!(true)),
            (r#"{"action":"route"}"#, "audioRoute", serde_json::json!("phone-handset")),
            (r#"{"action":"dtmf","digit":"9"}"#, "dtmfDigits", serde_json::json!("9")),
            (r#"{"action":"minimize","minimized":true}"#, "minimized", serde_json::json!(true)),
        ] {
            let (st, _, b) = raw_http_request(
                addr,
                &format!(
                    "POST /api/comms/call/action HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{action_json}",
                    action_json.len()
                ),
            )
            .await;
            assert_eq!(st, 200);
            let snap: serde_json::Value = serde_json::from_slice(&b).unwrap();
            assert_eq!(snap["activeCall"][check_field], expected);
        }

        let end_json = r#"{"action":"end"}"#;
        let (st, _, b) = raw_http_request(
            addr,
            &format!(
                "POST /api/comms/call/action HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{end_json}",
                end_json.len()
            ),
        )
        .await;
        assert_eq!(st, 200);
        let ended: serde_json::Value = serde_json::from_slice(&b).unwrap();
        assert!(ended["activeCall"].is_null());
        assert_eq!(ended["recentCalls"][0]["contactName"], "Alex Rivera");

        // Simulate incoming call + decline with text
        let (st, _, _) = raw_http_request(
            addr,
            &format!(
                "POST /api/comms/call/simulate HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"
            ),
        )
        .await;
        assert_eq!(st, 200);
        let decl_json = r#"{"action":"decline","message":"Driving, call you soon"}"#;
        let (st, _, b) = raw_http_request(
            addr,
            &format!(
                "POST /api/comms/call/action HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{decl_json}",
                decl_json.len()
            ),
        )
        .await;
        assert_eq!(st, 200);
        let declined: serde_json::Value = serde_json::from_slice(&b).unwrap();
        assert!(declined["activeCall"].is_null());
        assert_eq!(declined["recentCalls"][0]["durationLabel"], "Declined");

        server.abort();
        let _ = std::fs::remove_dir_all(temp_dir);
    }

    #[test]
    fn comms_bridge_parsers_handle_gmessages_matrix_bt_livi_and_ofono() {
        assert_eq!(normalize_bridge_url(""), "");
        assert_eq!(
            normalize_bridge_url("ts-home:8788/"),
            "http://ts-home:8788"
        );
        assert_eq!(
            normalize_bridge_url("https://msg.ts.net/"),
            "https://msg.ts.net"
        );
        assert_eq!(
            normalize_bridge_url("matrix://matrix.ts.net/"),
            "https://matrix.ts.net"
        );
        assert_eq!(
            normalize_bridge_url("matrix:example.ts.net"),
            "https://example.ts.net"
        );

        assert_eq!(
            detect_bridge_protocol("http://home-pi:8788"),
            BridgeProtocol::GxGmessages
        );
        assert_eq!(
            detect_bridge_protocol("https://home.ts.net/_matrix/client"),
            BridgeProtocol::Matrix
        );
        assert_eq!(
            detect_bridge_protocol("matrix://home.ts.net"),
            BridgeProtocol::Matrix
        );

        assert_eq!(
            ws_events_url("http://home-pi:8788/", ""),
            Some("ws://home-pi:8788/ws/events".to_string())
        );
        assert_eq!(
            ws_events_url("https://msg.ts.net/", "tok+1"),
            Some("wss://msg.ts.net/ws/events?token=tok%2B1".to_string())
        );

        let threads_json = serde_json::json!({
            "threads": [{
                "id": "gm-1",
                "contactName": "Alex Rivera",
                "phoneNumber": "3035550148",
                "transport": "rcs",
                "unreadCount": 2,
                "messages": [{
                    "id": "m-1",
                    "senderName": "Alex Rivera",
                    "outgoing": false,
                    "body": "Air down at the trailhead",
                    "timestampMs": 1700000001000u64,
                    "delivery": "delivered"
                }]
            }],
            "contacts": [{
                "id": "c-alex",
                "name": "Alex Rivera",
                "phoneNumber": "3035550148",
                "favorite": true
            }]
        });
        let (threads, contacts) =
            parse_gmessages_threads_json(threads_json.to_string().as_bytes()).unwrap();
        assert_eq!(threads.len(), 1);
        assert_eq!(threads[0].id, "gm-1");
        assert_eq!(threads[0].phone_number, "(303) 555-0148");
        assert_eq!(threads[0].transport, MessageTransport::Rcs);
        assert_eq!(threads[0].unread_count, 2);
        assert_eq!(threads[0].messages[0].delivery, MessageDelivery::Delivered);
        assert_eq!(contacts.len(), 1);
        assert!(contacts[0].favorite);

        assert_eq!(
            parse_gmessages_ws_event(
                r#"{"type":"message.received","threadId":"gm-1","sender":"Alex","phone":"+13035550148","body":"ETA 5m","transport":"rcs"}"#
            ),
            Some(BridgeWsEvent::MessageReceived {
                thread_id: "gm-1".to_string(),
                sender: "Alex".to_string(),
                phone: "+13035550148".to_string(),
                body: "ETA 5m".to_string(),
                transport: MessageTransport::Rcs,
            })
        );
        assert_eq!(
            parse_gmessages_ws_event(
                r#"{"type":"message.status","threadId":"gm-1","messageId":"m-1","delivery":"read"}"#
            ),
            Some(BridgeWsEvent::MessageStatus {
                thread_id: "gm-1".to_string(),
                message_id: "m-1".to_string(),
                delivery: MessageDelivery::Read,
            })
        );
        assert_eq!(
            parse_gmessages_ws_event(
                r#"{"type":"bridge.status","connected":true,"phoneName":"Pixel 9","detail":"Online"}"#
            ),
            Some(BridgeWsEvent::BridgeStatus {
                connected: true,
                phone_name: "Pixel 9".to_string(),
                detail: "Online".to_string(),
            })
        );
        assert_eq!(
            parse_gmessages_ws_event(
                r#"{"type":"call.event","phase":"incoming","name":"Alex","phone":"3035550148","label":"Mobile"}"#
            ),
            Some(BridgeWsEvent::CallEvent {
                phase: CallPhase::Incoming,
                name: "Alex".to_string(),
                phone: "3035550148".to_string(),
                label: "Mobile".to_string(),
            })
        );

        let matrix_json = serde_json::json!({
            "rooms": {
                "join": {
                    "!room1:ts.net": {
                        "state": {
                            "events": [{
                                "type": "m.room.name",
                                "content": { "name": "Trail Group" }
                            }]
                        },
                        "timeline": {
                            "events": [{
                                "type": "m.room.message",
                                "event_id": "$ev1",
                                "sender": "@alex:ts.net",
                                "origin_server_ts": 1700000002000u64,
                                "content": { "msgtype": "m.text", "body": "On channel 16" }
                            }]
                        },
                        "unread_notifications": { "notification_count": 1 }
                    }
                }
            }
        });
        let mx_threads = parse_matrix_sync_json(matrix_json.to_string().as_bytes()).unwrap();
        assert_eq!(mx_threads.len(), 1);
        assert_eq!(mx_threads[0].contact_name, "Trail Group");
        assert_eq!(mx_threads[0].unread_count, 1);
        assert_eq!(mx_threads[0].messages[0].body, "On channel 16");

        let bt = parse_bluetoothctl_devices(
            "Device AA:BB:CC:DD:EE:FF Pixel 9 Pro\nignored line\nDevice 11:22:33:44:55:66 Radio",
        );
        assert_eq!(
            bt,
            vec![
                ("AA:BB:CC:DD:EE:FF".to_string(), "Pixel 9 Pro".to_string()),
                ("11:22:33:44:55:66".to_string(), "Radio".to_string()),
            ]
        );

        assert_eq!(
            parse_livi_status_phone_active(br#"{"phone":{"active":true}}"#),
            Some(true)
        );
        assert_eq!(
            parse_livi_status_phone_active(br#"{"phone":{"active":false}}"#),
            Some(false)
        );
        assert_eq!(parse_livi_status_phone_active(b"invalid"), None);

        let ofono = parse_ofono_calls_output(
            "/modem1/voicecall01 State=\"incoming\" LineIdentification=\"+13035550199\" Name=\"Sarah\"\n",
        );
        assert_eq!(ofono.len(), 1);
        assert_eq!(ofono[0].object_path, "/modem1/voicecall01");
        assert_eq!(ofono[0].state, "incoming");
        assert_eq!(ofono[0].number, "+13035550199");
        assert_eq!(ofono[0].name, "Sarah");
    }

    #[tokio::test]
    async fn comms_bridge_http_ws_sync_and_config_endpoint() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let temp_dir = std::env::temp_dir().join(format!(
            "gx470-comms-bridge-test-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&temp_dir).unwrap();

        let sent_bodies: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let sent_bodies_srv = sent_bodies.clone();

        let mock_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mock_addr = mock_listener.local_addr().unwrap();
        let mock_url = format!("http://{mock_addr}");

        let mock_server = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = mock_listener.accept().await else {
                    break;
                };
                let sent_ref = sent_bodies_srv.clone();
                tokio::spawn(async move {
                    let mut peek = [0u8; 512];
                    let n = match stream.peek(&mut peek).await {
                        Ok(n) if n > 0 => n,
                        _ => return,
                    };
                    let head = String::from_utf8_lossy(&peek[..n]);
                    if head.starts_with("GET /ws/events") {
                        if let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await {
                            let push = serde_json::json!({
                                "type": "message.received",
                                "threadId": "gm-trail-crew",
                                "sender": "Trail Crew",
                                "phone": "+13035550177",
                                "body": "Coffee stop before air-down",
                                "transport": "rcs"
                            });
                            let _ = ws
                                .send(tokio_tungstenite::tungstenite::Message::text(
                                    push.to_string(),
                                ))
                                .await;
                            tokio::time::sleep(std::time::Duration::from_millis(400)).await;
                        }
                        return;
                    }

                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 2048];
                    let header_end = loop {
                        let r = match stream.read(&mut tmp).await {
                            Ok(0) | Err(_) => return,
                            Ok(r) => r,
                        };
                        buf.extend_from_slice(&tmp[..r]);
                        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            break pos + 4;
                        }
                    };
                    let req_head = String::from_utf8_lossy(&buf[..header_end]).to_string();
                    let content_len = req_head
                        .lines()
                        .find_map(|l| {
                            let lower = l.to_ascii_lowercase();
                            lower
                                .strip_prefix("content-length:")
                                .and_then(|v| v.trim().parse::<usize>().ok())
                        })
                        .unwrap_or(0);
                    while buf.len() < header_end + content_len {
                        let r = match stream.read(&mut tmp).await {
                            Ok(0) | Err(_) => break,
                            Ok(r) => r,
                        };
                        buf.extend_from_slice(&tmp[..r]);
                    }
                    let first_line = req_head.lines().next().unwrap_or("");
                    let body_str = if first_line.starts_with("GET /api/threads") {
                        serde_json::json!({
                            "threads": [{
                                "id": "gm-trail-crew",
                                "contactName": "Trail Crew",
                                "phoneNumber": "+13035550177",
                                "transport": "rcs",
                                "unreadCount": 0,
                                "messages": [{
                                    "id": "m-crew-1",
                                    "senderName": "Trail Crew",
                                    "outgoing": false,
                                    "body": "Meet at Rollins Pass at 9am",
                                    "timestampMs": 1700000010000u64,
                                    "delivery": "delivered"
                                }]
                            }],
                            "contacts": []
                        })
                        .to_string()
                    } else if first_line.starts_with("POST /api/messages/send") {
                        let req_body =
                            String::from_utf8_lossy(&buf[header_end..header_end + content_len])
                                .to_string();
                        sent_ref.lock().unwrap().push(req_body);
                        r#"{"ok":true}"#.to_string()
                    } else {
                        "{}".to_string()
                    };
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body_str}",
                        body_str.len()
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                    let _ = stream.shutdown().await;
                });
            }
        });

        let mut app = make_test_app(temp_dir.clone());
        app.cfg.mock_gps = true;

        // Direct sync & outgoing dispatch checks
        let (synced_threads, _, detail) =
            sync_remote_bridge(&app.http_client, &mock_url, "secret-tok")
                .await
                .unwrap();
        assert_eq!(synced_threads.len(), 1);
        assert_eq!(synced_threads[0].id, "gm-trail-crew");
        assert!(detail.contains("1 threads"));

        let delivery = dispatch_outgoing_message(
            &app.http_client,
            &mock_url,
            "secret-tok",
            false,
            "gm-trail-crew",
            "+13035550177",
            "On my way",
        )
        .await
        .unwrap();
        assert_eq!(delivery, MessageDelivery::Delivered);
        assert!(
            sent_bodies
                .lock()
                .unwrap()
                .iter()
                .any(|s| s.contains("On my way"))
        );

        // Immediately closed localhost port verifies non-blocking offline failure
        let closed_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let closed_url = format!("http://{}", closed_listener.local_addr().unwrap());
        drop(closed_listener);
        assert!(
            sync_remote_bridge(&app.http_client, &closed_url, "")
                .await
                .is_err()
        );
        assert!(
            dispatch_outgoing_message(
                &app.http_client,
                &closed_url,
                "",
                false,
                "gm-trail-crew",
                "+13035550177",
                "Fail fast",
            )
            .await
            .is_err()
        );

        // Spawn runtime router + bridge supervision loop
        let router = build_http_router(app.clone());
        let http_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let http_addr = http_listener.local_addr().unwrap();
        let http_server = tokio::spawn(async move {
            let _ = axum::serve(http_listener, router).await;
        });

        let loop_app = app.clone();
        let bridge_task = tokio::spawn(async move {
            run_comms_bridge_loop(loop_app).await;
        });

        // POST /api/comms/config points runtime at our mock HTTP+WS bridge
        let cfg_payload = serde_json::json!({
            "gmessagesUrl": mock_url,
            "gmessagesToken": "secret-tok",
            "autoReadIncoming": true,
            "btMapEnabled": false
        })
        .to_string();
        let (status, _, body) = raw_http_request(
            http_addr,
            &format!(
                "POST /api/comms/config HTTP/1.1\r\nHost: {http_addr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{cfg_payload}",
                cfg_payload.len()
            ),
        )
        .await;
        assert_eq!(status, 200);
        let cfg_snap: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(cfg_snap["settings"]["gmessagesUrl"], mock_url);
        assert_eq!(cfg_snap["settings"]["autoReadIncoming"], true);
        assert_eq!(cfg_snap["settings"]["btMapEnabled"], false);

        // Wait for WS message.received push + thread sync to land in CommsStore
        let mut saw_ws_toast = false;
        for _ in 0..40 {
            {
                let st = app.state.lock().unwrap();
                let snap = st.comms.snapshot();
                if snap.bridge_mode == crate::comms::BridgeMode::GoogleMessagesTailscale
                    && snap.threads.iter().any(|t| t.id == "gm-trail-crew")
                    && snap
                        .incoming_toast
                        .as_ref()
                        .is_some_and(|t| t.body == "Coffee stop before air-down")
                {
                    saw_ws_toast = true;
                    break;
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        assert!(
            saw_ws_toast,
            "expected bridge loop to sync HTTP threads and apply WS incoming toast"
        );

        // Pointing config at unreachable bridge falls back cleanly to Offline
        let off_payload = serde_json::json!({
            "gmessagesUrl": closed_url,
            "autoReadIncoming": false,
            "btMapEnabled": false
        })
        .to_string();
        let (off_status, _, _) = raw_http_request(
            http_addr,
            &format!(
                "POST /api/comms/config HTTP/1.1\r\nHost: {http_addr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{off_payload}",
                off_payload.len()
            ),
        )
        .await;
        assert_eq!(off_status, 200);

        let mut went_offline = false;
        for _ in 0..40 {
            {
                let st = app.state.lock().unwrap();
                if st.comms.snapshot().bridge_mode == crate::comms::BridgeMode::Offline {
                    went_offline = true;
                    break;
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        assert!(went_offline, "expected bridge loop to report Offline on closed port");

        bridge_task.abort();
        http_server.abort();
        mock_server.abort();
        let _ = std::fs::remove_dir_all(temp_dir);
    }

    #[test]
    fn apple_topo_grading_and_custom_mapbox_style_overrides() {
        assert_eq!(
            TileStyle::normalize_mapbox_style_path(" mapbox://styles/mitchell/clapple123/ "),
            Some("mitchell/clapple123".to_string())
        );
        assert_eq!(
            TileStyle::normalize_mapbox_style_path("mitchell/apple-dark"),
            Some("mitchell/apple-dark".to_string())
        );
        assert_eq!(TileStyle::normalize_mapbox_style_path("invalid-single-seg"), None);
        assert_eq!(TileStyle::normalize_mapbox_style_path("a/b/c"), None);
        assert_eq!(TileStyle::normalize_mapbox_style_path("a/b?foo=1"), None);

        let custom_url = TileStyle::TopoDark.url_for_with_override(
            14,
            3401,
            6202,
            Some("pk.test-token"),
            Some("mapbox://styles/mitchell/apple-topo-night"),
        );
        assert_eq!(
            custom_url,
            "https://api.mapbox.com/styles/v1/mitchell/apple-topo-night/tiles/256/14/3401/6202@2x?access_token=pk.test-token"
        );
        assert_eq!(
            TileStyle::TopoLight.url_for_with_override(
                14,
                3401,
                6202,
                Some("pk.test-token"),
                None,
            ),
            "https://api.mapbox.com/styles/v1/mapbox/outdoors-v12/tiles/256/14/3401/6202@2x?access_token=pk.test-token"
        );
        let dir_light = TileStyle::TopoLight.cache_dir_name(true, Some("mitchell/apple-topo-day"));
        let dir_dark = TileStyle::TopoDark.cache_dir_name(true, Some("mitchell/apple-topo-night"));
        assert!(dir_light.starts_with("mb-custom-"));
        assert_ne!(dir_light, dir_dark);
        assert_eq!(TileStyle::TopoDark.cache_dir_name(true, None), "mb-outdoors-2x");

        let luma = |px: &[u8; 4]| -> f32 {
            0.299 * f32::from(px[0]) + 0.587 * f32::from(px[1]) + 0.114 * f32::from(px[2])
        };

        // Dark Apple Maps topo palette verification
        let mut land_d = [240, 236, 225, 255];
        grade_apple_topo_dark_pixel(&mut land_d);
        assert!(luma(&land_d) < 65.0, "expected dark charcoal land, got {land_d:?}");

        let mut text_d = [46, 51, 58, 255];
        grade_apple_topo_dark_pixel(&mut text_d);
        assert!(luma(&text_d) > 180.0, "expected crisp off-white label, got {text_d:?}");

        let mut park_d = [200, 228, 176, 255];
        grade_apple_topo_dark_pixel(&mut park_d);
        assert!(
            park_d[1] > park_d[0] && park_d[1] > park_d[2] && luma(&park_d) < 85.0,
            "expected deep pine park, got {park_d:?}"
        );

        let mut water_d = [122, 203, 232, 255];
        grade_apple_topo_dark_pixel(&mut water_d);
        assert!(
            water_d[2] > water_d[1] && water_d[2] > water_d[0] && luma(&water_d) < 90.0,
            "expected dark midnight-navy water, got {water_d:?}"
        );

        let mut hwy_d = [246, 160, 77, 255];
        grade_apple_topo_dark_pixel(&mut hwy_d);
        assert!(
            hwy_d[0] > hwy_d[1] && hwy_d[1] > hwy_d[2],
            "expected warm amber highway, got {hwy_d:?}"
        );

        // Light Apple Maps topo palette verification
        let mut land_l = [240, 236, 225, 255];
        grade_apple_topo_light_pixel(&mut land_l);
        assert!(luma(&land_l) > 225.0, "expected bright alabaster land, got {land_l:?}");

        let mut park_l = [200, 228, 176, 255];
        grade_apple_topo_light_pixel(&mut park_l);
        assert!(
            park_l[1] > park_l[0] && park_l[1] > park_l[2],
            "expected soft mint-sage park, got {park_l:?}"
        );

        let mut water_l = [122, 203, 232, 255];
        grade_apple_topo_light_pixel(&mut water_l);
        assert!(water_l[2] > water_l[0], "expected Apple sky-blue water, got {water_l:?}");
    }
}
