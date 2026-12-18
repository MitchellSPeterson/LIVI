// SPDX-FileCopyrightText: 2025-2026 Lasse Heitgres & Contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Communications state machine and persistent store for Google Messages (SMS/RCS),
//! Bluetooth HFP calls, contacts, recent call logs, and floating notifications.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

const MAX_THREADS: usize = 64;
const MAX_MESSAGES_PER_THREAD: usize = 100;
const MAX_RECENT_CALLS: usize = 40;

fn default_version() -> u32 {
    1
}

/// Transport backing a message or thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MessageTransport {
    #[default]
    Rcs,
    Sms,
    BluetoothMap,
    Demo,
}

impl MessageTransport {
    pub fn label(self) -> &'static str {
        match self {
            Self::Rcs | Self::Demo => "RCS",
            Self::Sms => "SMS",
            Self::BluetoothMap => "BT MAP",
        }
    }

    pub fn from_str_lossy(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "sms" | "text" => Self::Sms,
            "bt" | "bt-map" | "bt_map" | "bluetooth" | "bluetooth-map" | "map" => {
                Self::BluetoothMap
            }
            "demo" => Self::Demo,
            _ => Self::Rcs,
        }
    }
}

/// Delivery lifecycle state of an outgoing/incoming chat message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MessageDelivery {
    Sending,
    #[default]
    Sent,
    Delivered,
    Read,
    Failed,
}

impl MessageDelivery {
    pub fn label(self) -> &'static str {
        match self {
            Self::Sending => "Sending…",
            Self::Sent => "Sent",
            Self::Delivered => "Delivered",
            Self::Read => "Read",
            Self::Failed => "Failed",
        }
    }
}

/// Active messaging bridge mode surfaced in the Comms inbox header.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BridgeMode {
    GoogleMessagesTailscale,
    BluetoothMap,
    Offline,
    #[default]
    Demo,
}

impl BridgeMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::GoogleMessagesTailscale => "Google Messages · Tailscale",
            Self::BluetoothMap => "Bluetooth MAP",
            Self::Offline => "Offline",
            Self::Demo => "Messages · Demo Mode",
        }
    }
}

/// A single SMS/RCS message in a conversation thread.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatMessage {
    pub id: String,
    pub sender_name: String,
    pub outgoing: bool,
    pub body: String,
    pub timestamp_ms: u64,
    pub time_label: String,
    pub transport: MessageTransport,
    pub delivery: MessageDelivery,
}

/// Conversation thread inside the Messages inbox.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MessageThread {
    pub id: String,
    pub contact_name: String,
    pub phone_number: String,
    pub initials: String,
    pub avatar_hue: u8,
    pub transport: MessageTransport,
    pub unread_count: u32,
    pub muted: bool,
    pub pinned: bool,
    pub last_message_ms: u64,
    pub last_time_label: String,
    pub messages: Vec<ChatMessage>,
}

/// Quick-dial / messaging contact entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Contact {
    pub id: String,
    pub name: String,
    pub phone_number: String,
    pub label: String,
    pub initials: String,
    pub avatar_hue: u8,
    pub favorite: bool,
}

/// Direction classification for recent call history entries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CallDirection {
    #[default]
    Incoming,
    Outgoing,
    Missed,
}

impl CallDirection {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Incoming => "incoming",
            Self::Outgoing => "outgoing",
            Self::Missed => "missed",
        }
    }
}

/// Logged entry in the Phone Recents list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CallRecord {
    pub id: String,
    pub contact_name: String,
    pub phone_number: String,
    pub initials: String,
    pub avatar_hue: u8,
    pub direction: CallDirection,
    pub timestamp_ms: u64,
    pub time_label: String,
    pub duration_secs: u32,
    pub duration_label: String,
}

/// HFP call lifecycle state exposed to the floating call card and top-bar pill.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CallPhase {
    #[default]
    Idle,
    Incoming,
    Dialing,
    Active,
    Held,
}

impl CallPhase {
    pub fn as_i32(self) -> i32 {
        match self {
            Self::Idle => 0,
            Self::Incoming => 1,
            Self::Dialing => 2,
            Self::Active => 3,
            Self::Held => 4,
        }
    }

    pub fn is_live(self) -> bool {
        !matches!(self, Self::Idle)
    }
}

/// Output speaker selection during an active HFP call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AudioRoute {
    #[default]
    CarSpeaker,
    PhoneHandset,
}

impl AudioRoute {
    pub fn label(self) -> &'static str {
        match self {
            Self::CarSpeaker => "Car Audio",
            Self::PhoneHandset => "Handset",
        }
    }
}

/// Currently ringing, dialing, active, or held call state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActiveCall {
    pub call_id: String,
    pub contact_name: String,
    pub phone_number: String,
    pub phone_label: String,
    pub initials: String,
    pub avatar_hue: u8,
    pub phase: CallPhase,
    pub started_at_ms: u64,
    pub connected_at_ms: Option<u64>,
    pub duration_secs: u32,
    pub muted: bool,
    pub audio_route: AudioRoute,
    pub dtmf_digits: String,
    pub minimized: bool,
    pub paused_ytm: bool,
}

/// Floating incoming SMS/RCS notification toast shown across screens.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IncomingToast {
    pub id: String,
    pub thread_id: String,
    pub sender_name: String,
    pub phone_number: String,
    pub initials: String,
    pub avatar_hue: u8,
    pub body: String,
    pub transport: MessageTransport,
    pub received_at_ms: u64,
    pub reading_aloud: bool,
}

/// Persisted communications preferences and bridge metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommsSettings {
    pub auto_read_incoming: bool,
    pub gmessages_url: String,
    #[serde(default)]
    pub gmessages_token: String,
    pub bt_map_enabled: bool,
    pub hfp_device_name: String,
    pub hfp_connected: bool,
    pub hfp_battery_pct: Option<u8>,
}

impl Default for CommsSettings {
    fn default() -> Self {
        let gmessages_url = std::env::var("GX470_GMESSAGES_URL")
            .unwrap_or_default()
            .trim()
            .to_string();
        let gmessages_token = std::env::var("GX470_GMESSAGES_TOKEN")
            .unwrap_or_default()
            .trim()
            .to_string();
        Self {
            auto_read_incoming: false,
            gmessages_url,
            gmessages_token,
            bt_map_enabled: true,
            hfp_device_name: "iPhone · Bluetooth HFP".to_string(),
            hfp_connected: true,
            hfp_battery_pct: Some(88),
        }
    }
}

/// Complete serialized and runtime-synced snapshot for the Communications system.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommsSnapshot {
    #[serde(default = "default_version")]
    pub version: u32,
    pub bridge_mode: BridgeMode,
    pub bridge_status_text: String,
    #[serde(default)]
    pub bridge_detail: String,
    #[serde(default)]
    pub bridge_connecting: bool,
    pub threads: Vec<MessageThread>,
    pub contacts: Vec<Contact>,
    pub recent_calls: Vec<CallRecord>,
    pub active_call: Option<ActiveCall>,
    pub incoming_toast: Option<IncomingToast>,
    pub unread_total: u32,
    pub settings: CommsSettings,
    pub voice_reply_thread_id: Option<String>,
    pub voice_reply_contact: String,
}

impl Default for CommsSnapshot {
    fn default() -> Self {
        Self::seeded_default()
    }
}

impl CommsSnapshot {
    pub fn recompute_unread(&mut self) {
        self.unread_total = self.threads.iter().map(|t| t.unread_count).sum();
    }

    pub fn seeded_default() -> Self {
        let settings = CommsSettings::default();
        let (bridge_mode, bridge_status_text, bridge_detail) = if !settings.gmessages_url.is_empty()
        {
            (
                BridgeMode::GoogleMessagesTailscale,
                BridgeMode::GoogleMessagesTailscale.label().to_string(),
                "Connecting over Tailscale…".to_string(),
            )
        } else {
            (
                BridgeMode::Demo,
                BridgeMode::Demo.label().to_string(),
                "Demo mode · configure home server URL in Settings".to_string(),
            )
        };

        let contacts = vec![
            Contact {
                id: "c-alex".to_string(),
                name: "Alex Rivera".to_string(),
                phone_number: "(303) 555-0148".to_string(),
                label: "Mobile".to_string(),
                initials: "AR".to_string(),
                avatar_hue: 0,
                favorite: true,
            },
            Contact {
                id: "c-sarah".to_string(),
                name: "Sarah Chen".to_string(),
                phone_number: "(303) 555-0192".to_string(),
                label: "Mobile".to_string(),
                initials: "SC".to_string(),
                avatar_hue: 1,
                favorite: true,
            },
            Contact {
                id: "c-mom".to_string(),
                name: "Mom".to_string(),
                phone_number: "(720) 555-0117".to_string(),
                label: "Home".to_string(),
                initials: "M".to_string(),
                avatar_hue: 2,
                favorite: true,
            },
            Contact {
                id: "c-marcus".to_string(),
                name: "Marcus Vance".to_string(),
                phone_number: "(303) 555-0163".to_string(),
                label: "Work".to_string(),
                initials: "MV".to_string(),
                avatar_hue: 3,
                favorite: true,
            },
            Contact {
                id: "c-shop".to_string(),
                name: "Front Range Off-Road".to_string(),
                phone_number: "(303) 555-0185".to_string(),
                label: "Work".to_string(),
                initials: "FR".to_string(),
                avatar_hue: 4,
                favorite: false,
            },
        ];

        let threads = vec![
            MessageThread {
                id: "t-alex".to_string(),
                contact_name: "Alex Rivera".to_string(),
                phone_number: "(303) 555-0148".to_string(),
                initials: "AR".to_string(),
                avatar_hue: 0,
                transport: MessageTransport::Rcs,
                unread_count: 1,
                muted: false,
                pinned: true,
                last_message_ms: 1_700_000_900_000,
                last_time_label: "12:18 PM".to_string(),
                messages: vec![
                    ChatMessage {
                        id: "m-101".to_string(),
                        sender_name: "Alex Rivera".to_string(),
                        outgoing: false,
                        body: "Air down to 18 PSI at the Rollins Pass trailhead?".to_string(),
                        timestamp_ms: 1_700_000_720_000,
                        time_label: "12:14 PM".to_string(),
                        transport: MessageTransport::Rcs,
                        delivery: MessageDelivery::Read,
                    },
                    ChatMessage {
                        id: "m-102".to_string(),
                        sender_name: "You".to_string(),
                        outgoing: true,
                        body: "Sounds good, grabbing coffee and heading up I-70 now.".to_string(),
                        timestamp_ms: 1_700_000_800_000,
                        time_label: "12:16 PM".to_string(),
                        transport: MessageTransport::Rcs,
                        delivery: MessageDelivery::Read,
                    },
                    ChatMessage {
                        id: "m-103".to_string(),
                        sender_name: "Alex Rivera".to_string(),
                        outgoing: false,
                        body: "Just parked near the east pullout — let me know your ETA.".to_string(),
                        timestamp_ms: 1_700_000_900_000,
                        time_label: "12:18 PM".to_string(),
                        transport: MessageTransport::Rcs,
                        delivery: MessageDelivery::Delivered,
                    },
                ],
            },
            MessageThread {
                id: "t-sarah".to_string(),
                contact_name: "Sarah Chen".to_string(),
                phone_number: "(303) 555-0192".to_string(),
                initials: "SC".to_string(),
                avatar_hue: 1,
                transport: MessageTransport::Rcs,
                unread_count: 1,
                muted: false,
                pinned: false,
                last_message_ms: 1_700_000_600_000,
                last_time_label: "11:42 AM".to_string(),
                messages: vec![
                    ChatMessage {
                        id: "m-201".to_string(),
                        sender_name: "You".to_string(),
                        outgoing: true,
                        body: "Did you end up picking up the recovery boards?".to_string(),
                        timestamp_ms: 1_700_000_500_000,
                        time_label: "11:39 AM".to_string(),
                        transport: MessageTransport::Rcs,
                        delivery: MessageDelivery::Read,
                    },
                    ChatMessage {
                        id: "m-202".to_string(),
                        sender_name: "Sarah Chen".to_string(),
                        outgoing: false,
                        body: "Yep! Both Maxtrax and the 12V compressor are packed in the cargo box.".to_string(),
                        timestamp_ms: 1_700_000_600_000,
                        time_label: "11:42 AM".to_string(),
                        transport: MessageTransport::Rcs,
                        delivery: MessageDelivery::Delivered,
                    },
                ],
            },
            MessageThread {
                id: "t-mom".to_string(),
                contact_name: "Mom".to_string(),
                phone_number: "(720) 555-0117".to_string(),
                initials: "M".to_string(),
                avatar_hue: 2,
                transport: MessageTransport::Sms,
                unread_count: 0,
                muted: false,
                pinned: false,
                last_message_ms: 1_699_990_000_000,
                last_time_label: "9:15 AM".to_string(),
                messages: vec![
                    ChatMessage {
                        id: "m-301".to_string(),
                        sender_name: "Mom".to_string(),
                        outgoing: false,
                        body: "Text me when you get back down from the pass tonight!".to_string(),
                        timestamp_ms: 1_699_989_700_000,
                        time_label: "9:12 AM".to_string(),
                        transport: MessageTransport::Sms,
                        delivery: MessageDelivery::Read,
                    },
                    ChatMessage {
                        id: "m-302".to_string(),
                        sender_name: "You".to_string(),
                        outgoing: true,
                        body: "Will do! Back around 6:30.".to_string(),
                        timestamp_ms: 1_699_990_000_000,
                        time_label: "9:15 AM".to_string(),
                        transport: MessageTransport::Sms,
                        delivery: MessageDelivery::Sent,
                    },
                ],
            },
            MessageThread {
                id: "t-marcus".to_string(),
                contact_name: "Marcus Vance".to_string(),
                phone_number: "(303) 555-0163".to_string(),
                initials: "MV".to_string(),
                avatar_hue: 3,
                transport: MessageTransport::Rcs,
                unread_count: 0,
                muted: false,
                pinned: false,
                last_message_ms: 1_699_940_000_000,
                last_time_label: "Yesterday".to_string(),
                messages: vec![ChatMessage {
                    id: "m-401".to_string(),
                    sender_name: "Marcus Vance".to_string(),
                    outgoing: false,
                    body: "Send over that GX 470 headunit CAD bracket when you have a sec.".to_string(),
                    timestamp_ms: 1_699_940_000_000,
                    time_label: "Yesterday".to_string(),
                    transport: MessageTransport::Rcs,
                    delivery: MessageDelivery::Read,
                }],
            },
        ];

        let recent_calls = vec![
            CallRecord {
                id: "call-1".to_string(),
                contact_name: "Alex Rivera".to_string(),
                phone_number: "(303) 555-0148".to_string(),
                initials: "AR".to_string(),
                avatar_hue: 0,
                direction: CallDirection::Incoming,
                timestamp_ms: 1_700_000_400_000,
                time_label: "11:25 AM".to_string(),
                duration_secs: 194,
                duration_label: "3m 14s".to_string(),
            },
            CallRecord {
                id: "call-2".to_string(),
                contact_name: "Sarah Chen".to_string(),
                phone_number: "(303) 555-0192".to_string(),
                initials: "SC".to_string(),
                avatar_hue: 1,
                direction: CallDirection::Outgoing,
                timestamp_ms: 1_699_995_000_000,
                time_label: "10:08 AM".to_string(),
                duration_secs: 82,
                duration_label: "1m 22s".to_string(),
            },
            CallRecord {
                id: "call-3".to_string(),
                contact_name: "Front Range Off-Road".to_string(),
                phone_number: "(303) 555-0185".to_string(),
                initials: "FR".to_string(),
                avatar_hue: 4,
                direction: CallDirection::Missed,
                timestamp_ms: 1_699_985_000_000,
                time_label: "8:40 AM".to_string(),
                duration_secs: 0,
                duration_label: "Missed".to_string(),
            },
            CallRecord {
                id: "call-4".to_string(),
                contact_name: "Mom".to_string(),
                phone_number: "(720) 555-0117".to_string(),
                initials: "M".to_string(),
                avatar_hue: 2,
                direction: CallDirection::Incoming,
                timestamp_ms: 1_699_930_000_000,
                time_label: "Yesterday".to_string(),
                duration_secs: 425,
                duration_label: "7m 05s".to_string(),
            },
            CallRecord {
                id: "call-5".to_string(),
                contact_name: "Marcus Vance".to_string(),
                phone_number: "(303) 555-0163".to_string(),
                initials: "MV".to_string(),
                avatar_hue: 3,
                direction: CallDirection::Outgoing,
                timestamp_ms: 1_699_910_000_000,
                time_label: "Yesterday".to_string(),
                duration_secs: 128,
                duration_label: "2m 08s".to_string(),
            },
        ];

        let mut snap = Self {
            version: default_version(),
            bridge_mode,
            bridge_status_text,
            bridge_detail,
            bridge_connecting: false,
            threads,
            contacts,
            recent_calls,
            active_call: None,
            incoming_toast: None,
            unread_total: 0,
            settings,
            voice_reply_thread_id: None,
            voice_reply_contact: String::new(),
        };
        snap.recompute_unread();
        snap
    }
}

/// Persistent local store backing Communications threads, contacts, calls, and live overlays.
#[derive(Debug, Clone)]
pub struct CommsStore {
    path: PathBuf,
    snapshot: CommsSnapshot,
    seq: u64,
    demo_msg_cursor: usize,
    demo_call_cursor: usize,
    active_call_outgoing: bool,
}

/// Default on-disk store path from `$GX470_COMMS_STATE_PATH` or `~/.local/share/gx470-os/comms.json`.
pub fn default_comms_state_path() -> PathBuf {
    if let Ok(custom) = std::env::var("GX470_COMMS_STATE_PATH") {
        let trimmed = custom.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    let base = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join(".local/share/gx470-os/comms.json")
}

/// Strips all non-ASCII-digit characters from a phone number string.
pub fn normalize_digits(raw: &str) -> String {
    raw.chars().filter(char::is_ascii_digit).collect()
}

/// Computes 1–2 uppercase avatar initials from a display name or phone number.
pub fn initials_for(name: &str, phone: &str) -> String {
    let words: Vec<&str> = name.split_whitespace().filter(|w| !w.is_empty()).collect();
    if words.len() >= 2 {
        let a = words[0].chars().next().unwrap_or('?');
        let b = words[words.len() - 1].chars().next().unwrap_or('?');
        return format!("{}{}", a.to_ascii_uppercase(), b.to_ascii_uppercase());
    }
    if let Some(first) = words.first() {
        let c = first.chars().next().unwrap_or('?');
        if !c.is_ascii_digit() {
            return c.to_ascii_uppercase().to_string();
        }
    }
    let digits = normalize_digits(phone);
    if digits.is_empty() {
        "?".to_string()
    } else {
        "#".to_string()
    }
}

/// Formats US/North American and partial dialed phone strings cleanly.
pub fn format_phone_number(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if trimmed.contains('*') || trimmed.contains('#') {
        return trimmed
            .chars()
            .filter(|c| c.is_ascii_digit() || matches!(c, '+' | '*' | '#'))
            .collect();
    }
    let has_plus = trimmed.starts_with('+');
    let digits = normalize_digits(trimmed);
    if digits.is_empty() {
        return if has_plus {
            "+".to_string()
        } else {
            String::new()
        };
    }

    if (has_plus && digits.starts_with('1')) || (digits.len() == 11 && digits.starts_with('1')) {
        let rest = &digits[1..];
        return if rest.is_empty() {
            "+1".to_string()
        } else if rest.len() <= 3 {
            format!("+1 ({rest})")
        } else if rest.len() <= 6 {
            format!("+1 ({}) {}", &rest[..3], &rest[3..])
        } else if rest.len() <= 10 {
            format!("+1 ({}) {}-{}", &rest[..3], &rest[3..6], &rest[6..])
        } else {
            format!("+{digits}")
        };
    }

    if has_plus {
        return format!("+{digits}");
    }

    match digits.len() {
        1..=3 => digits,
        4..=6 => format!("({}) {}", &digits[..3], &digits[3..]),
        7 => format!("{}-{}", &digits[..3], &digits[3..]),
        8..=10 => format!("({}) {}-{}", &digits[..3], &digits[3..6], &digits[6..]),
        _ => format!("+{digits}"),
    }
}

/// Formats an elapsed call timer (`"00:42"` or `"1:04:12"`).
pub fn format_call_duration(secs: u32) -> String {
    let hours = secs / 3600;
    let mins = (secs % 3600) / 60;
    let rem = secs % 60;
    if hours > 0 {
        format!("{hours}:{mins:02}:{rem:02}")
    } else {
        format!("{mins:02}:{rem:02}")
    }
}

fn format_record_duration(secs: u32) -> String {
    if secs == 0 {
        return "0s".to_string();
    }
    let mins = secs / 60;
    let rem = secs % 60;
    if mins > 0 {
        format!("{mins}m {rem:02}s")
    } else {
        format!("{rem}s")
    }
}

fn hue_for_key(key: &str) -> u8 {
    let sum: usize = key.bytes().map(usize::from).sum();
    (sum % 6) as u8
}

fn phone_digits_match(a: &str, b: &str) -> bool {
    let da = normalize_digits(a);
    let db = normalize_digits(b);
    if da.is_empty() || db.is_empty() {
        return false;
    }
    if da == db {
        return true;
    }
    let tail_a = da.strip_prefix('1').filter(|_| da.len() == 11).unwrap_or(&da);
    let tail_b = db.strip_prefix('1').filter(|_| db.len() == 11).unwrap_or(&db);
    tail_a == tail_b && tail_a.len() >= 7
}

impl CommsStore {
    /// Creates an in-memory seeded store (used in tests and initial `BridgeState::new`).
    pub fn seeded_default() -> Self {
        Self {
            path: PathBuf::new(),
            snapshot: CommsSnapshot::seeded_default(),
            seq: 1,
            demo_msg_cursor: 0,
            demo_call_cursor: 0,
            active_call_outgoing: false,
        }
    }

    /// Loads persisted store from `$GX470_COMMS_STATE_PATH` or `~/.local/share/gx470-os/comms.json`,
    /// falling back to seeded defaults cleanly without clobbering user data in tests.
    pub fn load_or_seeded_default() -> Self {
        if let Ok(custom) = std::env::var("GX470_COMMS_STATE_PATH")
            && !custom.trim().is_empty()
        {
            return Self::load_or_seeded_default_at(&PathBuf::from(custom.trim()));
        }
        if cfg!(test) {
            return Self::seeded_default();
        }
        Self::load_or_seeded_default_at(&default_comms_state_path())
    }

    /// Loads persisted store from an explicit path, or seeds defaults if absent/invalid.
    pub fn load_or_seeded_default_at(path: &Path) -> Self {
        if let Ok(bytes) = std::fs::read(path)
            && let Ok(mut snapshot) = serde_json::from_slice::<CommsSnapshot>(&bytes)
        {
            // Transient call/voice overlays never survive a cold reboot as stuck calls.
            snapshot.active_call = None;
            snapshot.incoming_toast = None;
            snapshot.voice_reply_thread_id = None;
            snapshot.voice_reply_contact.clear();
            snapshot.bridge_connecting = false;
            let env_url = std::env::var("GX470_GMESSAGES_URL")
                .unwrap_or_default()
                .trim()
                .to_string();
            if snapshot.settings.gmessages_url.is_empty() && !env_url.is_empty() {
                snapshot.settings.gmessages_url = env_url;
            }
            let env_tok = std::env::var("GX470_GMESSAGES_TOKEN")
                .unwrap_or_default()
                .trim()
                .to_string();
            if snapshot.settings.gmessages_token.is_empty() && !env_tok.is_empty() {
                snapshot.settings.gmessages_token = env_tok;
            }
            if snapshot.bridge_detail.is_empty() {
                snapshot.bridge_detail = if snapshot.settings.gmessages_url.is_empty() {
                    "Demo mode · configure home server URL in Settings".to_string()
                } else {
                    "Connecting over Tailscale…".to_string()
                };
            }
            snapshot.recompute_unread();
            return Self {
                path: path.to_path_buf(),
                snapshot,
                seq: 1,
                demo_msg_cursor: 0,
                demo_call_cursor: 0,
                active_call_outgoing: false,
            };
        }

        let store = Self {
            path: path.to_path_buf(),
            snapshot: CommsSnapshot::seeded_default(),
            seq: 1,
            demo_msg_cursor: 0,
            demo_call_cursor: 0,
            active_call_outgoing: false,
        };
        store.save();
        store
    }

    pub fn snapshot(&self) -> &CommsSnapshot {
        &self.snapshot
    }

    pub fn snapshot_mut(&mut self) -> &mut CommsSnapshot {
        &mut self.snapshot
    }

    fn next_id(&mut self, prefix: &str, now_ms: u64) -> String {
        self.seq = self.seq.wrapping_add(1);
        format!("{prefix}-{now_ms}-{}", self.seq)
    }

    pub fn save(&self) {
        if self.path.as_os_str().is_empty() {
            return;
        }
        if let Some(parent) = self.path.parent()
            && !parent.as_os_str().is_empty()
        {
            let _ = std::fs::create_dir_all(parent);
        }
        let mut persisted = self.snapshot.clone();
        persisted.active_call = None;
        persisted.incoming_toast = None;
        persisted.voice_reply_thread_id = None;
        persisted.voice_reply_contact.clear();
        if let Ok(json) = serde_json::to_vec_pretty(&persisted) {
            let tmp = self.path.with_extension("json.tmp");
            if std::fs::write(&tmp, &json).is_ok() {
                let _ = std::fs::rename(&tmp, &self.path);
            }
        }
    }

    /// Resolves a contact by normalized digits or case-insensitive full/first name.
    pub fn resolve_contact(&self, query: &str) -> Option<&Contact> {
        let q = query.trim();
        if q.is_empty() {
            return None;
        }
        let q_digits = normalize_digits(q);
        if q_digits.len() >= 4
            && let Some(hit) = self
                .snapshot
                .contacts
                .iter()
                .find(|c| phone_digits_match(&c.phone_number, &q_digits))
        {
            return Some(hit);
        }
        let q_lower = q.to_ascii_lowercase();
        if let Some(hit) = self
            .snapshot
            .contacts
            .iter()
            .find(|c| c.name.eq_ignore_ascii_case(&q_lower))
        {
            return Some(hit);
        }
        if let Some(hit) = self.snapshot.contacts.iter().find(|c| {
            c.name
                .split_whitespace()
                .next()
                .is_some_and(|first| first.eq_ignore_ascii_case(&q_lower))
        }) {
            return Some(hit);
        }
        self.snapshot
            .contacts
            .iter()
            .find(|c| c.name.to_ascii_lowercase().contains(&q_lower))
    }

    fn find_thread_index(&self, target: &str) -> Option<usize> {
        let q = target.trim();
        if q.is_empty() {
            return None;
        }
        if let Some(idx) = self.snapshot.threads.iter().position(|t| t.id == q) {
            return Some(idx);
        }
        if let Some(idx) = self
            .snapshot
            .threads
            .iter()
            .position(|t| phone_digits_match(&t.phone_number, q))
        {
            return Some(idx);
        }
        let q_lower = q.to_ascii_lowercase();
        if let Some(idx) = self
            .snapshot
            .threads
            .iter()
            .position(|t| t.contact_name.eq_ignore_ascii_case(&q_lower))
        {
            return Some(idx);
        }
        self.snapshot.threads.iter().position(|t| {
            t.contact_name
                .split_whitespace()
                .next()
                .is_some_and(|first| first.eq_ignore_ascii_case(&q_lower))
        })
    }

    /// Finds an existing conversation thread or opens a new one for `name` / `phone`.
    pub fn open_or_create_thread(
        &mut self,
        name: &str,
        phone: &str,
        transport: MessageTransport,
        now_ms: u64,
    ) -> String {
        if let Some(idx) = self
            .find_thread_index(phone)
            .or_else(|| self.find_thread_index(name))
        {
            return self.snapshot.threads[idx].id.clone();
        }
        let resolved = self
            .resolve_contact(phone)
            .or_else(|| self.resolve_contact(name))
            .cloned();
        let display_name = resolved
            .as_ref()
            .map(|c| c.name.clone())
            .filter(|n| !n.trim().is_empty())
            .unwrap_or_else(|| {
                let n = name.trim();
                if n.is_empty() {
                    format_phone_number(phone)
                } else {
                    n.to_string()
                }
            });
        let display_phone = resolved
            .as_ref()
            .map(|c| c.phone_number.clone())
            .unwrap_or_else(|| {
                let formatted = format_phone_number(phone);
                if formatted.is_empty() {
                    "(000) 000-0000".to_string()
                } else {
                    formatted
                }
            });
        let initials = resolved
            .as_ref()
            .map(|c| c.initials.clone())
            .unwrap_or_else(|| initials_for(&display_name, &display_phone));
        let hue = resolved
            .as_ref()
            .map(|c| c.avatar_hue)
            .unwrap_or_else(|| hue_for_key(&display_name));
        let id = self.next_id("t", now_ms);
        self.snapshot.threads.insert(
            0,
            MessageThread {
                id: id.clone(),
                contact_name: display_name,
                phone_number: display_phone,
                initials,
                avatar_hue: hue,
                transport,
                unread_count: 0,
                muted: false,
                pinned: false,
                last_message_ms: now_ms,
                last_time_label: "Just now".to_string(),
                messages: Vec::new(),
            },
        );
        self.snapshot.threads.truncate(MAX_THREADS);
        self.save();
        id
    }

    /// Inserts an incoming SMS/RCS message, updates unread counts, raises an `IncomingToast`, and saves.
    pub fn receive_incoming_message(
        &mut self,
        sender_name: &str,
        phone_number: &str,
        body: &str,
        transport: MessageTransport,
        now_ms: u64,
    ) -> (String, IncomingToast) {
        let trimmed_body = body.trim().to_string();
        let resolved = self
            .resolve_contact(phone_number)
            .or_else(|| self.resolve_contact(sender_name))
            .cloned();
        let display_name = resolved
            .as_ref()
            .map(|c| c.name.clone())
            .unwrap_or_else(|| {
                let s = sender_name.trim();
                if s.is_empty() {
                    format_phone_number(phone_number)
                } else {
                    s.to_string()
                }
            });
        let display_phone = resolved
            .as_ref()
            .map(|c| c.phone_number.clone())
            .unwrap_or_else(|| format_phone_number(phone_number));
        let initials = resolved
            .as_ref()
            .map(|c| c.initials.clone())
            .unwrap_or_else(|| initials_for(&display_name, &display_phone));
        let hue = resolved
            .as_ref()
            .map(|c| c.avatar_hue)
            .unwrap_or_else(|| hue_for_key(&display_name));

        let tid = if let Some(idx) = self
            .find_thread_index(&display_phone)
            .or_else(|| self.find_thread_index(&display_name))
        {
            self.snapshot.threads[idx].id.clone()
        } else {
            let new_id = self.next_id("t", now_ms);
            self.snapshot.threads.insert(
                0,
                MessageThread {
                    id: new_id.clone(),
                    contact_name: display_name.clone(),
                    phone_number: display_phone.clone(),
                    initials: initials.clone(),
                    avatar_hue: hue,
                    transport,
                    unread_count: 0,
                    muted: false,
                    pinned: false,
                    last_message_ms: now_ms,
                    last_time_label: "Just now".to_string(),
                    messages: Vec::new(),
                },
            );
            new_id
        };

        let msg_id = self.next_id("m", now_ms);
        let msg = ChatMessage {
            id: msg_id.clone(),
            sender_name: display_name.clone(),
            outgoing: false,
            body: trimmed_body.clone(),
            timestamp_ms: now_ms,
            time_label: "Just now".to_string(),
            transport,
            delivery: MessageDelivery::Delivered,
        };

        if let Some(pos) = self.snapshot.threads.iter().position(|t| t.id == tid) {
            let mut thread = self.snapshot.threads.remove(pos);
            thread.transport = transport;
            thread.unread_count = thread.unread_count.saturating_add(1);
            thread.last_message_ms = now_ms;
            thread.last_time_label = "Just now".to_string();
            thread.messages.push(msg);
            if thread.messages.len() > MAX_MESSAGES_PER_THREAD {
                let drop_n = thread.messages.len() - MAX_MESSAGES_PER_THREAD;
                thread.messages.drain(0..drop_n);
            }
            self.snapshot.threads.insert(0, thread);
            self.snapshot.threads.truncate(MAX_THREADS);
        }

        self.snapshot.recompute_unread();
        let toast = IncomingToast {
            id: self.next_id("toast", now_ms),
            thread_id: tid.clone(),
            sender_name: display_name,
            phone_number: display_phone,
            initials,
            avatar_hue: hue,
            body: trimmed_body,
            transport,
            received_at_ms: now_ms,
            reading_aloud: false,
        };
        self.snapshot.incoming_toast = Some(toast.clone());
        self.save();
        (tid, toast)
    }

    /// Sends a message inside an existing thread with explicit initial delivery status,
    /// returning `(contact_name, phone_number, chat_message)`.
    pub fn send_message_with_delivery(
        &mut self,
        thread_id: &str,
        body: &str,
        delivery: MessageDelivery,
        now_ms: u64,
    ) -> Option<(String, String, ChatMessage)> {
        let trimmed = body.trim();
        if trimmed.is_empty() {
            return None;
        }
        let pos = self.snapshot.threads.iter().position(|t| t.id == thread_id)?;
        let msg_id = self.next_id("m", now_ms);
        let mut thread = self.snapshot.threads.remove(pos);
        let transport = thread.transport;
        let msg = ChatMessage {
            id: msg_id,
            sender_name: "You".to_string(),
            outgoing: true,
            body: trimmed.to_string(),
            timestamp_ms: now_ms,
            time_label: "Just now".to_string(),
            transport,
            delivery,
        };
        thread.unread_count = 0;
        thread.last_message_ms = now_ms;
        thread.last_time_label = "Just now".to_string();
        thread.messages.push(msg.clone());
        if thread.messages.len() > MAX_MESSAGES_PER_THREAD {
            let drop_n = thread.messages.len() - MAX_MESSAGES_PER_THREAD;
            thread.messages.drain(0..drop_n);
        }
        let contact_name = thread.contact_name.clone();
        let phone_number = thread.phone_number.clone();
        self.snapshot.threads.insert(0, thread);
        if self
            .snapshot
            .incoming_toast
            .as_ref()
            .is_some_and(|t| t.thread_id == thread_id)
        {
            self.snapshot.incoming_toast = None;
        }
        self.snapshot.recompute_unread();
        self.save();
        Some((contact_name, phone_number, msg))
    }

    /// Sends a message inside an existing thread by `thread_id`.
    pub fn send_message(
        &mut self,
        thread_id: &str,
        body: &str,
        now_ms: u64,
    ) -> Option<(String, ChatMessage)> {
        self.send_message_with_delivery(thread_id, body, MessageDelivery::Sent, now_ms)
            .map(|(contact, _, msg)| (contact, msg))
    }

    /// Updates a specific message's delivery lifecycle status (e.g. Sending -> Delivered/Failed).
    pub fn update_message_delivery(
        &mut self,
        thread_id: &str,
        msg_id: &str,
        delivery: MessageDelivery,
    ) -> bool {
        let Some(thread) = self
            .snapshot
            .threads
            .iter_mut()
            .find(|t| t.id == thread_id)
        else {
            return false;
        };
        let Some(msg) = thread.messages.iter_mut().find(|m| m.id == msg_id) else {
            return false;
        };
        if msg.delivery == delivery {
            return false;
        }
        msg.delivery = delivery;
        self.save();
        true
    }

    /// Applies updated Tailscale URL, optional bearer token, BT MAP fallback, and auto-read config.
    pub fn apply_bridge_config(
        &mut self,
        url: String,
        token: Option<String>,
        bt_map_enabled: bool,
        auto_read: bool,
    ) {
        let trimmed_url = url.trim().trim_end_matches('/').to_string();
        self.snapshot.settings.gmessages_url = trimmed_url.clone();
        if let Some(tok) = token {
            self.snapshot.settings.gmessages_token = tok.trim().to_string();
        }
        self.snapshot.settings.bt_map_enabled = bt_map_enabled;
        self.snapshot.settings.auto_read_incoming = auto_read;
        if trimmed_url.is_empty() {
            self.snapshot.bridge_mode = BridgeMode::Demo;
            self.snapshot.bridge_status_text = BridgeMode::Demo.label().to_string();
            self.snapshot.bridge_detail =
                "Demo mode · configure home server URL in Settings".to_string();
            self.snapshot.bridge_connecting = false;
        } else {
            self.snapshot.bridge_mode = BridgeMode::GoogleMessagesTailscale;
            self.snapshot.bridge_status_text =
                BridgeMode::GoogleMessagesTailscale.label().to_string();
            self.snapshot.bridge_detail = format!("Connecting to {trimmed_url}…");
            self.snapshot.bridge_connecting = true;
        }
        self.save();
    }

    pub fn set_bridge_state(
        &mut self,
        mode: BridgeMode,
        status_text: String,
        detail: String,
        connecting: bool,
    ) {
        self.snapshot.bridge_mode = mode;
        self.snapshot.bridge_status_text = status_text;
        self.snapshot.bridge_detail = detail;
        self.snapshot.bridge_connecting = connecting;
    }

    pub fn set_hfp_status(
        &mut self,
        connected: bool,
        device_name: String,
        battery_pct: Option<u8>,
    ) {
        self.snapshot.settings.hfp_connected = connected;
        if !device_name.trim().is_empty() {
            self.snapshot.settings.hfp_device_name = device_name;
        }
        if battery_pct.is_some() {
            self.snapshot.settings.hfp_battery_pct = battery_pct;
        }
    }

    /// Merges remote threads and contacts from Tailscale/Matrix sync without losing local ordering.
    pub fn merge_synced_threads(
        &mut self,
        synced_threads: Vec<MessageThread>,
        synced_contacts: Vec<Contact>,
    ) {
        for mut incoming in synced_threads {
            if incoming.initials.trim().is_empty() {
                incoming.initials = initials_for(&incoming.contact_name, &incoming.phone_number);
            }
            if incoming.avatar_hue > 5 {
                incoming.avatar_hue = hue_for_key(&incoming.contact_name);
            }
            let existing_pos = self.snapshot.threads.iter().position(|t| {
                t.id == incoming.id
                    || (!incoming.phone_number.is_empty()
                        && phone_digits_match(&t.phone_number, &incoming.phone_number))
            });
            if let Some(pos) = existing_pos {
                let target = &mut self.snapshot.threads[pos];
                if !incoming.contact_name.trim().is_empty() {
                    target.contact_name = incoming.contact_name.clone();
                }
                if !incoming.phone_number.trim().is_empty() {
                    target.phone_number = incoming.phone_number.clone();
                }
                target.transport = incoming.transport;
                for m in incoming.messages {
                    if let Some(existing_msg) = target.messages.iter_mut().find(|em| em.id == m.id) {
                        existing_msg.delivery = m.delivery;
                    } else {
                        target.messages.push(m);
                    }
                }
                target.messages.sort_by_key(|m| m.timestamp_ms);
                if target.messages.len() > MAX_MESSAGES_PER_THREAD {
                    let drop_n = target.messages.len() - MAX_MESSAGES_PER_THREAD;
                    target.messages.drain(0..drop_n);
                }
                if incoming.last_message_ms >= target.last_message_ms {
                    target.last_message_ms = incoming.last_message_ms;
                    if !incoming.last_time_label.is_empty() {
                        target.last_time_label = incoming.last_time_label;
                    }
                    target.unread_count = incoming.unread_count;
                }
            } else {
                self.snapshot.threads.push(incoming);
            }
        }
        self.snapshot
            .threads
            .sort_by(|a, b| b.last_message_ms.cmp(&a.last_message_ms));
        self.snapshot.threads.truncate(MAX_THREADS);

        for mut c in synced_contacts {
            if c.initials.trim().is_empty() {
                c.initials = initials_for(&c.name, &c.phone_number);
            }
            if c.avatar_hue > 5 {
                c.avatar_hue = hue_for_key(&c.name);
            }
            let pos = self.snapshot.contacts.iter().position(|ec| {
                ec.id == c.id
                    || (!c.phone_number.is_empty()
                        && phone_digits_match(&ec.phone_number, &c.phone_number))
            });
            if let Some(idx) = pos {
                self.snapshot.contacts[idx] = c;
            } else {
                self.snapshot.contacts.push(c);
            }
        }
        self.snapshot.recompute_unread();
        self.save();
    }

    /// Sends a message to a named contact, thread id, or phone number (creating a thread if needed).
    pub fn send_message_to_recipient(
        &mut self,
        name_or_phone: &str,
        body: &str,
        now_ms: u64,
    ) -> Option<(String, String, ChatMessage)> {
        let target = name_or_phone.trim();
        let trimmed_body = body.trim();
        if target.is_empty() || trimmed_body.is_empty() {
            return None;
        }
        let tid = if let Some(idx) = self.find_thread_index(target) {
            self.snapshot.threads[idx].id.clone()
        } else if let Some(c) = self.resolve_contact(target).cloned() {
            self.open_or_create_thread(&c.name, &c.phone_number, MessageTransport::Rcs, now_ms)
        } else if normalize_digits(target).len() >= 7 {
            let formatted = format_phone_number(target);
            self.open_or_create_thread(&formatted, &formatted, MessageTransport::Sms, now_ms)
        } else {
            self.open_or_create_thread(target, "", MessageTransport::Sms, now_ms)
        };
        let (contact_name, msg) = self.send_message(&tid, trimmed_body, now_ms)?;
        Some((tid, contact_name, msg))
    }

    pub fn mark_thread_read(&mut self, thread_id: &str) {
        if let Some(t) = self
            .snapshot
            .threads
            .iter_mut()
            .find(|t| t.id == thread_id)
        {
            t.unread_count = 0;
        }
        if self
            .snapshot
            .incoming_toast
            .as_ref()
            .is_some_and(|t| t.thread_id == thread_id)
        {
            self.snapshot.incoming_toast = None;
        }
        self.snapshot.recompute_unread();
        self.save();
    }

    pub fn dismiss_toast(&mut self) {
        self.snapshot.incoming_toast = None;
    }

    pub fn set_toast_reading_aloud(&mut self, thread_id: &str, reading: bool) {
        if let Some(ref mut toast) = self.snapshot.incoming_toast
            && toast.thread_id == thread_id
        {
            toast.reading_aloud = reading;
        }
    }

    pub fn set_auto_read_incoming(&mut self, enabled: bool) {
        self.snapshot.settings.auto_read_incoming = enabled;
        self.save();
    }

    /// Starts an outgoing HFP call to a contact name or dialed phone string.
    pub fn start_outgoing_call(
        &mut self,
        target: &str,
        now_ms: u64,
        paused_ytm: bool,
    ) -> ActiveCall {
        let resolved = self.resolve_contact(target).cloned();
        let (name, phone, label, initials, hue) = if let Some(c) = resolved {
            (c.name, c.phone_number, c.label, c.initials, c.avatar_hue)
        } else {
            let formatted = format_phone_number(target);
            let disp_phone = if formatted.is_empty() {
                target.trim().to_string()
            } else {
                formatted
            };
            let name = disp_phone.clone();
            let initials = initials_for(&name, &disp_phone);
            let hue = hue_for_key(&name);
            (name, disp_phone, "Bluetooth HFP".to_string(), initials, hue)
        };
        let call = ActiveCall {
            call_id: self.next_id("call", now_ms),
            contact_name: name,
            phone_number: phone,
            phone_label: label,
            initials,
            avatar_hue: hue,
            phase: CallPhase::Dialing,
            started_at_ms: now_ms,
            connected_at_ms: None,
            duration_secs: 0,
            muted: false,
            audio_route: AudioRoute::CarSpeaker,
            dtmf_digits: String::new(),
            minimized: false,
            paused_ytm,
        };
        self.active_call_outgoing = true;
        self.snapshot.active_call = Some(call.clone());
        call
    }

    /// Presents a ringing incoming HFP call card.
    pub fn receive_incoming_call(
        &mut self,
        name: &str,
        phone: &str,
        label: &str,
        now_ms: u64,
        paused_ytm: bool,
    ) -> ActiveCall {
        let resolved = self
            .resolve_contact(phone)
            .or_else(|| self.resolve_contact(name))
            .cloned();
        let (disp_name, disp_phone, disp_label, initials, hue) = if let Some(c) = resolved {
            (c.name, c.phone_number, c.label, c.initials, c.avatar_hue)
        } else {
            let formatted = format_phone_number(phone);
            let p = if formatted.is_empty() {
                phone.trim().to_string()
            } else {
                formatted
            };
            let n = if name.trim().is_empty() {
                p.clone()
            } else {
                name.trim().to_string()
            };
            let l = if label.trim().is_empty() {
                "Bluetooth HFP".to_string()
            } else {
                label.trim().to_string()
            };
            let initials = initials_for(&n, &p);
            let hue = hue_for_key(&n);
            (n, p, l, initials, hue)
        };
        let call = ActiveCall {
            call_id: self.next_id("call", now_ms),
            contact_name: disp_name,
            phone_number: disp_phone,
            phone_label: disp_label,
            initials,
            avatar_hue: hue,
            phase: CallPhase::Incoming,
            started_at_ms: now_ms,
            connected_at_ms: None,
            duration_secs: 0,
            muted: false,
            audio_route: AudioRoute::CarSpeaker,
            dtmf_digits: String::new(),
            minimized: false,
            paused_ytm,
        };
        self.active_call_outgoing = false;
        self.snapshot.active_call = Some(call.clone());
        call
    }

    pub fn answer_call(&mut self, now_ms: u64) -> bool {
        let Some(ref mut call) = self.snapshot.active_call else {
            return false;
        };
        if !matches!(call.phase, CallPhase::Incoming | CallPhase::Held) {
            return false;
        }
        call.phase = CallPhase::Active;
        if call.connected_at_ms.is_none() {
            call.connected_at_ms = Some(now_ms);
        }
        true
    }

    pub fn connect_dialing_call(&mut self, now_ms: u64) -> bool {
        let Some(ref mut call) = self.snapshot.active_call else {
            return false;
        };
        if call.phase != CallPhase::Dialing {
            return false;
        }
        call.phase = CallPhase::Active;
        call.connected_at_ms = Some(now_ms);
        true
    }

    /// Ends the current call and logs it into `recent_calls`, returning `(record, paused_ytm)`.
    pub fn end_call(&mut self, now_ms: u64) -> Option<(CallRecord, bool)> {
        let call = self.snapshot.active_call.take()?;
        let was_outgoing = self.active_call_outgoing;
        self.active_call_outgoing = false;
        let was_unanswered_incoming =
            call.phase == CallPhase::Incoming && call.connected_at_ms.is_none();
        let direction = if was_unanswered_incoming {
            CallDirection::Missed
        } else if was_outgoing {
            CallDirection::Outgoing
        } else {
            CallDirection::Incoming
        };
        let duration_label = if was_unanswered_incoming {
            "Declined".to_string()
        } else {
            format_record_duration(call.duration_secs)
        };
        let record = CallRecord {
            id: call.call_id,
            contact_name: call.contact_name,
            phone_number: call.phone_number,
            initials: call.initials,
            avatar_hue: call.avatar_hue,
            direction,
            timestamp_ms: now_ms,
            time_label: "Just now".to_string(),
            duration_secs: call.duration_secs,
            duration_label,
        };
        self.snapshot.recent_calls.insert(0, record.clone());
        self.snapshot.recent_calls.truncate(MAX_RECENT_CALLS);
        self.save();
        Some((record, call.paused_ytm))
    }

    pub fn toggle_mute(&mut self) -> bool {
        if let Some(ref mut call) = self.snapshot.active_call {
            call.muted = !call.muted;
            return call.muted;
        }
        false
    }

    pub fn toggle_audio_route(&mut self) -> AudioRoute {
        if let Some(ref mut call) = self.snapshot.active_call {
            call.audio_route = match call.audio_route {
                AudioRoute::CarSpeaker => AudioRoute::PhoneHandset,
                AudioRoute::PhoneHandset => AudioRoute::CarSpeaker,
            };
            return call.audio_route;
        }
        AudioRoute::CarSpeaker
    }

    pub fn append_dtmf(&mut self, digit: &str) {
        if let Some(ref mut call) = self.snapshot.active_call {
            let trimmed = digit.trim();
            if !trimmed.is_empty() && call.dtmf_digits.len() < 24 {
                call.dtmf_digits.push_str(trimmed);
            }
        }
    }

    pub fn set_call_minimized(&mut self, minimized: bool) {
        if let Some(ref mut call) = self.snapshot.active_call {
            call.minimized = minimized;
        }
    }

    /// Updates elapsed seconds on a connected `ActiveCall`. Returns `true` when duration changes.
    pub fn tick_active_call(&mut self, now_ms: u64) -> bool {
        let Some(ref mut call) = self.snapshot.active_call else {
            return false;
        };
        if call.phase != CallPhase::Active {
            return false;
        }
        let Some(connected_at) = call.connected_at_ms else {
            return false;
        };
        let elapsed = (now_ms.saturating_sub(connected_at) / 1000) as u32;
        if elapsed != call.duration_secs {
            call.duration_secs = elapsed;
            true
        } else {
            false
        }
    }

    /// Clears `incoming_toast` if it has exceeded `max_age_ms` and isn't currently speaking aloud.
    pub fn expire_toast_if_stale(&mut self, now_ms: u64, max_age_ms: u64) -> bool {
        let should_clear = self.snapshot.incoming_toast.as_ref().is_some_and(|t| {
            !t.reading_aloud && now_ms.saturating_sub(t.received_at_ms) >= max_age_ms
        });
        if should_clear {
            self.snapshot.incoming_toast = None;
            true
        } else {
            false
        }
    }

    /// Cycles realistic incoming SMS/RCS test messages for local/preview testing.
    pub fn simulate_next_demo_message(&mut self, now_ms: u64) -> (String, IncomingToast) {
        const DEMO_MESSAGES: &[(&str, &str, &str, MessageTransport)] = &[
            (
                "Sarah Chen",
                "(303) 555-0192",
                "Grabbed an extra oat latte — are you close to the exit?",
                MessageTransport::Rcs,
            ),
            (
                "Alex Rivera",
                "(303) 555-0148",
                "Trail gate is open! Channel 16 on GMRS once you turn off.",
                MessageTransport::Rcs,
            ),
            (
                "Mom",
                "(720) 555-0117",
                "Running slow-cooked chili for dinner when you get back.",
                MessageTransport::Sms,
            ),
            (
                "Marcus Vance",
                "(303) 555-0163",
                "Just pushed the updated GX 470 audio calibration profile.",
                MessageTransport::Rcs,
            ),
        ];
        let (name, phone, body, transport) =
            DEMO_MESSAGES[self.demo_msg_cursor % DEMO_MESSAGES.len()];
        self.demo_msg_cursor = self.demo_msg_cursor.wrapping_add(1);
        self.receive_incoming_message(name, phone, body, transport, now_ms)
    }

    /// Cycles realistic incoming HFP calls for local/preview testing.
    pub fn simulate_next_demo_call(&mut self, now_ms: u64, paused_ytm: bool) -> ActiveCall {
        const DEMO_CALLS: &[(&str, &str, &str)] = &[
            ("Sarah Chen", "(303) 555-0192", "Mobile"),
            ("Alex Rivera", "(303) 555-0148", "Mobile"),
            ("Mom", "(720) 555-0117", "Home"),
            ("Front Range Off-Road", "(303) 555-0185", "Work"),
        ];
        let (name, phone, label) = DEMO_CALLS[self.demo_call_cursor % DEMO_CALLS.len()];
        self.demo_call_cursor = self.demo_call_cursor.wrapping_add(1);
        self.receive_incoming_call(name, phone, label, now_ms, paused_ytm)
    }
}
