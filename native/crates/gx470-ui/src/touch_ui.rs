// SPDX-FileCopyrightText: 2025-2026 Lasse Heitgres & Contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::cell::{Cell, RefCell};
use std::time::Duration;

use livi_core_client::Client;
use livi_core_proto::input::{Input, Point};
use livi_core_proto::state::Screen;
use livi_ui_model::touch::{Change, Fingers};
use slint::ComponentHandle;
#[cfg(winit)]
use slint::winit_030::winit;

use crate::{
    AppWindow, Gx470MapState, Gx470State, Page, PhoneState, TouchCalibrationState,
};

const MOVE_EVERY: Duration = Duration::from_millis(16);
const MAP_TOP_BAR_LOGICAL: f32 = 42.0;
const MIN_PINCH_SPAN_LOGICAL: f32 = 18.0;
const ROTATION_UNLOCK_DEG: f64 = 7.0;

#[derive(Debug, Clone, Copy, PartialEq)]
enum MapGestureEvent {
    PassThrough,
    Swallow,
    Begin,
    PinchRotatePan {
        from_a: (f32, f32),
        from_b: (f32, f32),
        to_a: (f32, f32),
        to_b: (f32, f32),
        apply_rotation: bool,
        rotation_delta_deg: f64,
    },
    ContinuePan {
        from: (f32, f32),
        to: (f32, f32),
    },
    FingerLifted {
        pass_to_slint: bool,
    },
    End {
        pass_to_slint: bool,
    },
}

fn shortest_angle_delta_deg(from_deg: f64, to_deg: f64) -> f64 {
    let mut d = (to_deg - from_deg).rem_euclid(360.0);
    if d > 180.0 {
        d -= 360.0;
    }
    d
}

#[derive(Default)]
struct MapGestureTracker {
    slots: Vec<(u64, f32, f32)>,
    primary_id: Option<u64>,
    gesture_active: bool,
    pair_ids: Option<(u64, u64)>,
    prev_pair: Option<((f32, f32), (f32, f32))>,
    single_prev: Option<(u64, f32, f32)>,
    rotation_unlocked: bool,
    rotation_accum_deg: f64,
}

impl MapGestureTracker {
    fn reset(&mut self) -> bool {
        let was_active = self.gesture_active;
        self.slots.clear();
        self.primary_id = None;
        self.gesture_active = false;
        self.pair_ids = None;
        self.prev_pair = None;
        self.single_prev = None;
        self.rotation_unlocked = false;
        self.rotation_accum_deg = 0.0;
        was_active
    }

    fn slot_pos(&self, id: u64) -> Option<(f32, f32)> {
        self.slots
            .iter()
            .find(|(sid, _, _)| *sid == id)
            .map(|&(_, x, y)| (x, y))
    }

    fn handle(
        &mut self,
        id: u64,
        x: f32,
        y: f32,
        change: Change,
        can_start_on_map: bool,
    ) -> MapGestureEvent {
        if !self.gesture_active {
            match change {
                Change::Down => {
                    if !can_start_on_map {
                        return MapGestureEvent::PassThrough;
                    }
                    if let Some(slot) = self.slots.iter_mut().find(|(sid, _, _)| *sid == id) {
                        slot.1 = x;
                        slot.2 = y;
                    } else {
                        self.slots.push((id, x, y));
                    }
                    if self.slots.len() == 1 {
                        self.primary_id = Some(id);
                        return MapGestureEvent::PassThrough;
                    }
                    let a = self.slots[0];
                    let b = self.slots[1];
                    self.gesture_active = true;
                    self.pair_ids = Some((a.0, b.0));
                    self.prev_pair = Some(((a.1, a.2), (b.1, b.2)));
                    self.single_prev = None;
                    self.rotation_unlocked = false;
                    self.rotation_accum_deg = 0.0;
                    MapGestureEvent::Begin
                }
                Change::Move => {
                    if let Some(slot) = self.slots.iter_mut().find(|(sid, _, _)| *sid == id) {
                        slot.1 = x;
                        slot.2 = y;
                    }
                    MapGestureEvent::PassThrough
                }
                Change::Up => {
                    self.slots.retain(|(sid, _, _)| *sid != id);
                    if self.primary_id == Some(id) {
                        self.primary_id = self.slots.first().map(|(sid, _, _)| *sid);
                    }
                    MapGestureEvent::PassThrough
                }
            }
        } else {
            match change {
                Change::Down => {
                    if let Some(slot) = self.slots.iter_mut().find(|(sid, _, _)| *sid == id) {
                        slot.1 = x;
                        slot.2 = y;
                    } else {
                        self.slots.push((id, x, y));
                    }
                    if self.pair_ids.is_none() && self.slots.len() >= 2 {
                        let a = self.slots[0];
                        let b = self.slots[1];
                        self.pair_ids = Some((a.0, b.0));
                        self.prev_pair = Some(((a.1, a.2), (b.1, b.2)));
                        self.single_prev = None;
                    }
                    MapGestureEvent::Swallow
                }
                Change::Move => {
                    let Some(slot) = self.slots.iter_mut().find(|(sid, _, _)| *sid == id) else {
                        return MapGestureEvent::PassThrough;
                    };
                    slot.1 = x;
                    slot.2 = y;

                    if let Some((id_a, id_b)) = self.pair_ids {
                        if id != id_a && id != id_b {
                            return MapGestureEvent::Swallow;
                        }
                        let (Some(cur_a), Some(cur_b)) = (self.slot_pos(id_a), self.slot_pos(id_b))
                        else {
                            return MapGestureEvent::Swallow;
                        };
                        let Some((from_a, from_b)) = self.prev_pair else {
                            self.prev_pair = Some((cur_a, cur_b));
                            return MapGestureEvent::Swallow;
                        };
                        if from_a == cur_a && from_b == cur_b {
                            return MapGestureEvent::Swallow;
                        }

                        let prev_dx = f64::from(from_b.0 - from_a.0);
                        let prev_dy = f64::from(from_b.1 - from_a.1);
                        let cur_dx = f64::from(cur_b.0 - cur_a.0);
                        let cur_dy = f64::from(cur_b.1 - cur_a.1);
                        let prev_span = prev_dx.hypot(prev_dy);
                        let cur_span = cur_dx.hypot(cur_dy);

                        let (apply_rotation, rotation_delta_deg) =
                            if prev_span >= f64::from(MIN_PINCH_SPAN_LOGICAL)
                                && cur_span >= f64::from(MIN_PINCH_SPAN_LOGICAL)
                            {
                                let raw_da = shortest_angle_delta_deg(
                                    prev_dy.atan2(prev_dx).to_degrees(),
                                    cur_dy.atan2(cur_dx).to_degrees(),
                                );
                                if !self.rotation_unlocked {
                                    self.rotation_accum_deg += raw_da;
                                    if self.rotation_accum_deg.abs() >= ROTATION_UNLOCK_DEG {
                                        self.rotation_unlocked = true;
                                        (true, raw_da)
                                    } else {
                                        (false, 0.0)
                                    }
                                } else {
                                    (true, raw_da)
                                }
                            } else {
                                (false, 0.0)
                            };

                        self.prev_pair = Some((cur_a, cur_b));
                        return MapGestureEvent::PinchRotatePan {
                            from_a,
                            from_b,
                            to_a: cur_a,
                            to_b: cur_b,
                            apply_rotation,
                            rotation_delta_deg,
                        };
                    }

                    if let Some((prev_id, px, py)) = self.single_prev
                        && prev_id == id
                    {
                        self.single_prev = Some((id, x, y));
                        return MapGestureEvent::ContinuePan {
                            from: (px, py),
                            to: (x, y),
                        };
                    }
                    MapGestureEvent::Swallow
                }
                Change::Up => {
                    if !self.slots.iter().any(|(sid, _, _)| *sid == id) {
                        return MapGestureEvent::PassThrough;
                    }
                    self.slots.retain(|(sid, _, _)| *sid != id);
                    let was_primary = self.primary_id == Some(id);
                    if was_primary {
                        self.primary_id = None;
                    }

                    if self.slots.is_empty() {
                        self.gesture_active = false;
                        self.pair_ids = None;
                        self.prev_pair = None;
                        self.single_prev = None;
                        self.rotation_unlocked = false;
                        self.rotation_accum_deg = 0.0;
                        MapGestureEvent::End {
                            pass_to_slint: was_primary,
                        }
                    } else if self.slots.len() == 1 {
                        let rem = self.slots[0];
                        self.pair_ids = None;
                        self.prev_pair = None;
                        self.single_prev = Some(rem);
                        MapGestureEvent::FingerLifted {
                            pass_to_slint: was_primary,
                        }
                    } else {
                        if self
                            .pair_ids
                            .is_some_and(|(a, b)| a == id || b == id)
                        {
                            let a = self.slots[0];
                            let b = self.slots[1];
                            self.pair_ids = Some((a.0, b.0));
                            self.prev_pair = Some(((a.1, a.2), (b.1, b.2)));
                            self.single_prev = None;
                        }
                        MapGestureEvent::FingerLifted {
                            pass_to_slint: was_primary,
                        }
                    }
                }
            }
        }
    }
}

thread_local! {
    static FINGERS: RefCell<Fingers> = RefCell::new(Fingers::default());
    static FLUSH_DUE: Cell<bool> = const { Cell::new(false) };
    static MAP_GESTURE: RefCell<MapGestureTracker> = RefCell::new(MapGestureTracker::default());
}

pub fn in_climate_dock(y: f64, window_height: f64, scale_factor: f64, dock_open: bool) -> bool {
    let dock_logical = f64::from(if dock_open {
        crate::DOCK_OPEN_LOGICAL
    } else {
        crate::DOCK_COLLAPSED_LOGICAL
    });
    let dock_top = window_height - dock_logical * scale_factor;
    y >= dock_top
}

fn picture(ui: &AppWindow, x: f64, y: f64) -> Option<(f64, f64)> {
    let size = ui.window().size();
    let (ww, wh) = (f64::from(size.width), f64::from(size.height));
    let (sw, sh) = (
        f64::from(ui.get_stream_width().max(1)),
        f64::from(ui.get_stream_height().max(1)),
    );
    let pw = ww.min(wh * sw / sh);
    let ph = wh.min(ww * sh / sw);
    let (lx, ly) = (x - (ww - pw) / 2.0, y - (wh - ph) / 2.0);
    (pw > 0.0 && ph > 0.0 && (0.0..=pw).contains(&lx) && (0.0..=ph).contains(&ly))
        .then(|| (lx / pw, ly / ph))
}

fn send(client: &Client, points: Vec<Point>) {
    client.input(Input::Pointer {
        screen: Screen::Main,
        points,
    });
}

#[cfg(winit)]
pub fn winit(ui: &AppWindow, client: &Client, touch: &winit::event::Touch) -> bool {
    use winit::event::TouchPhase;
    if touch.phase == TouchPhase::Started {
        crate::keys_ui::touched(ui);
    }
    let change = match touch.phase {
        TouchPhase::Started => Change::Down,
        TouchPhase::Moved => Change::Move,
        TouchPhase::Ended | TouchPhase::Cancelled => Change::Up,
    };
    handle(
        ui,
        client,
        touch.id,
        (touch.location.x, touch.location.y),
        change,
    )
}

#[cfg(not(winit))]
pub fn wire(ui: &AppWindow, client: &Client) {
    let weak = ui.as_weak();
    let client = client.clone();
    i_slint_backend_android_activity::set_touch_handler(move |id, phase, x, y| {
        use i_slint_backend_android_activity::Touch;
        let Some(ui) = weak.upgrade() else {
            return false;
        };
        if phase == Touch::Started {
            crate::keys_ui::touched(&ui);
        }
        let change = match phase {
            Touch::Started => Change::Down,
            Touch::Moved => Change::Move,
            Touch::Ended | Touch::Cancelled => Change::Up,
        };
        let finger = u64::try_from(id).unwrap_or_default();
        handle(&ui, &client, finger, (f64::from(x), f64::from(y)), change)
    });
}

fn handle_map_touch(
    ui: &AppWindow,
    finger: u64,
    (px, py): (f64, f64),
    change: Change,
) -> bool {
    let gx = ui.global::<Gx470State>();
    let on_map = gx.get_show_map()
        && !gx.get_show_home()
        && !gx.get_show_comms()
        && ui.get_page() != Page::Interaction
        && !ui.global::<TouchCalibrationState>().get_active();

    if !on_map {
        if MAP_GESTURE.with_borrow_mut(MapGestureTracker::reset) {
            crate::runtime_ui::map_multitouch_end(ui, true);
        }
        return false;
    }

    let scale = f64::from(ui.window().scale_factor().max(0.1));
    let win_lx = (px / scale) as f32;
    let win_ly = (py / scale) as f32;
    let map_lx = win_lx - ui.get_content_left();
    let map_ly = win_ly - ui.get_content_top();

    let map_st = ui.global::<Gx470MapState>();
    let can_start_on_map = !map_st.get_search_open()
        && !map_st.get_layers_open()
        && win_ly >= MAP_TOP_BAR_LOGICAL
        && !in_climate_dock(
            py,
            f64::from(ui.window().size().height),
            scale,
            gx.get_dock_open(),
        );

    let ev = MAP_GESTURE.with_borrow_mut(|tracker| {
        tracker.handle(finger, map_lx, map_ly, change, can_start_on_map)
    });

    match ev {
        MapGestureEvent::PassThrough => false,
        MapGestureEvent::Swallow => true,
        MapGestureEvent::Begin => {
            crate::runtime_ui::map_multitouch_begin(ui);
            true
        }
        MapGestureEvent::PinchRotatePan {
            from_a,
            from_b,
            to_a,
            to_b,
            apply_rotation,
            rotation_delta_deg,
        } => {
            crate::runtime_ui::map_multitouch_pinch_rotate(
                from_a,
                from_b,
                to_a,
                to_b,
                apply_rotation.then_some(rotation_delta_deg),
            );
            true
        }
        MapGestureEvent::ContinuePan { from, to } => {
            crate::runtime_ui::map_multitouch_pan(from, to);
            true
        }
        MapGestureEvent::FingerLifted { pass_to_slint } => !pass_to_slint,
        MapGestureEvent::End { pass_to_slint } => {
            crate::runtime_ui::map_multitouch_end(ui, !pass_to_slint);
            !pass_to_slint
        }
    }
}

fn handle(
    ui: &AppWindow,
    client: &Client,
    finger: u64,
    (x, y): (f64, f64),
    change: Change,
) -> bool {
    if handle_map_touch(ui, finger, (x, y), change) {
        return true;
    }
    let dock_open = ui.global::<Gx470State>().get_dock_open();
    let show_home = ui.global::<Gx470State>().get_show_home();
    let show_map = ui.global::<Gx470State>().get_show_map();
    let on_picture = !show_home
        && !show_map
        && ui.get_page() == Page::Projection
        && ui.get_phone() == PhoneState::Streaming
        && !ui.get_video_shown()
        && !ui.get_mirrored();
    let held = FINGERS.with_borrow(|f| f.holds(finger));
    if !held {
        let size = ui.window().size();
        let scale = f64::from(ui.window().scale_factor());
        if in_climate_dock(y, f64::from(size.height), scale, dock_open) {
            return false;
        }
    }
    if !on_picture && !held {
        return false;
    }
    let change = if on_picture { change } else { Change::Up };
    let at = picture(ui, x, y);
    if let Some(points) = FINGERS.with_borrow_mut(|f| f.touch(finger, at, change)) {
        send(client, points);
    } else if change == Change::Move && !FLUSH_DUE.replace(true) {
        let client = client.clone();
        slint::Timer::single_shot(MOVE_EVERY, move || {
            FLUSH_DUE.set(false);
            if let Some(points) = FINGERS.with_borrow_mut(Fingers::flush) {
                send(&client, points);
            }
        });
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dock_hit_test_guards_bottom_region() {
        // 1080x1920 physical at scale 2.0 => open dock is 388px tall (y >= 1532).
        assert!(!in_climate_dock(1531.0, 1920.0, 2.0, true));
        assert!(in_climate_dock(1532.0, 1920.0, 2.0, true));
        // Collapsed dock is 172px tall (y >= 1748).
        assert!(!in_climate_dock(1747.0, 1920.0, 2.0, false));
        assert!(in_climate_dock(1748.0, 1920.0, 2.0, false));
    }

    #[test]
    fn map_gesture_tracks_pinch_rotation_deadzone_and_release_order() {
        let mut t = MapGestureTracker::default();

        // Touch starting outside map (e.g. dock/top bar) always passes through
        assert_eq!(
            t.handle(9, 270.0, 900.0, Change::Down, false),
            MapGestureEvent::PassThrough
        );
        assert_eq!(
            t.handle(9, 270.0, 880.0, Change::Move, false),
            MapGestureEvent::PassThrough
        );
        assert_eq!(
            t.handle(9, 270.0, 880.0, Change::Up, false),
            MapGestureEvent::PassThrough
        );

        // Single finger lifecycle stays PassThrough so Slint handles single-finger pan/tap
        assert_eq!(
            t.handle(1, 200.0, 400.0, Change::Down, true),
            MapGestureEvent::PassThrough
        );
        assert_eq!(
            t.handle(1, 210.0, 400.0, Change::Move, true),
            MapGestureEvent::PassThrough
        );
        assert_eq!(
            t.handle(1, 210.0, 400.0, Change::Up, true),
            MapGestureEvent::PassThrough
        );

        // Scenario A: Finger 1 down -> Finger 2 down -> pure pinch + rotation -> lift Finger 1 first
        assert_eq!(
            t.handle(1, 200.0, 400.0, Change::Down, true),
            MapGestureEvent::PassThrough
        );
        assert_eq!(
            t.handle(2, 300.0, 400.0, Change::Down, true),
            MapGestureEvent::Begin
        );

        // Move Finger 2 outward with ~2.9° wobble -> stays locked behind 7° rotation deadzone
        match t.handle(2, 340.0, 407.0, Change::Move, true) {
            MapGestureEvent::PinchRotatePan {
                apply_rotation,
                rotation_delta_deg,
                ..
            } => {
                assert!(!apply_rotation);
                assert_eq!(rotation_delta_deg, 0.0);
            }
            other => panic!("expected PinchRotatePan, got {other:?}"),
        }

        // Twist further past 7° -> unlocks and reports incremental delta (no sudden snap)
        let dy = (140.0_f32) * 10.0_f32.to_radians().tan();
        match t.handle(2, 340.0, 400.0 + dy, Change::Move, true) {
            MapGestureEvent::PinchRotatePan {
                apply_rotation,
                rotation_delta_deg,
                ..
            } => {
                assert!(apply_rotation);
                assert!(
                    rotation_delta_deg > 5.0 && rotation_delta_deg < 9.0,
                    "expected incremental delta (~7 deg) on unlock, got {rotation_delta_deg}"
                );
            }
            other => panic!("expected PinchRotatePan, got {other:?}"),
        }

        // Lift primary Finger 1 first -> must pass_to_slint so Slint releases map-ta.pressed
        assert_eq!(
            t.handle(1, 200.0, 400.0, Change::Up, true),
            MapGestureEvent::FingerLifted {
                pass_to_slint: true
            }
        );
        // Remaining Finger 2 continues as single-finger pan
        assert_eq!(
            t.handle(2, 345.0, 430.0, Change::Move, true),
            MapGestureEvent::ContinuePan {
                from: (340.0, 400.0 + dy),
                to: (345.0, 430.0),
            }
        );
        // Lift Finger 2 -> gesture ends without passing to Slint
        assert_eq!(
            t.handle(2, 345.0, 430.0, Change::Up, true),
            MapGestureEvent::End {
                pass_to_slint: false
            }
        );

        // Scenario B: Finger 1 down -> Finger 2 down -> lift secondary Finger 2 first
        assert_eq!(
            t.handle(1, 180.0, 400.0, Change::Down, true),
            MapGestureEvent::PassThrough
        );
        assert_eq!(
            t.handle(2, 320.0, 400.0, Change::Down, true),
            MapGestureEvent::Begin
        );
        assert_eq!(
            t.handle(2, 330.0, 400.0, Change::Up, true),
            MapGestureEvent::FingerLifted {
                pass_to_slint: false
            }
        );
        assert_eq!(
            t.handle(1, 195.0, 415.0, Change::Move, true),
            MapGestureEvent::ContinuePan {
                from: (180.0, 400.0),
                to: (195.0, 415.0),
            }
        );
        assert_eq!(
            t.handle(1, 195.0, 415.0, Change::Up, true),
            MapGestureEvent::End {
                pass_to_slint: true
            }
        );
    }
}
