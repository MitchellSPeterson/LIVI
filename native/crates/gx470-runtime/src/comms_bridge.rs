// SPDX-FileCopyrightText: 2025-2026 Lasse Heitgres & Contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Live Tailscale Google Messages bridge client (HTTP/WebSocket + Matrix/`mautrix-gmessages`),
//! Bluetooth MAP offline fallback, BlueZ/oFono/LIVI HFP call adapters, and non-blocking retry loop.

use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::{SinkExt, StreamExt};
use reqwest::header::AUTHORIZATION;
use serde_json::Value;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tracing::{debug, info, warn};

use crate::bridge::{BridgeAppState, RuntimeUiEvent};
use crate::comms::{
    BridgeMode, CallPhase, ChatMessage, Contact, MessageDelivery, MessageThread, MessageTransport,
    format_phone_number, initials_for, normalize_digits,
};
use crate::voice::VoiceMode;

const BRIDGE_HTTP_TIMEOUT: Duration = Duration::from_millis(3500);
const READ_HTTP_TIMEOUT: Duration = Duration::from_millis(2500);

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Supported remote messaging bridge protocols over Tailscale.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BridgeProtocol {
    GxGmessages,
    Matrix,
}

/// High-level actions forwarded from the floating call card to LIVI core / BlueZ / oFono.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallControlAction {
    Answer,
    Hangup,
    Dial(String),
    Dtmf(String),
    SetMuted(bool),
}

/// Decoded live event pushed from the home server over `/ws/events`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BridgeWsEvent {
    MessageReceived {
        thread_id: String,
        sender: String,
        phone: String,
        body: String,
        transport: MessageTransport,
    },
    MessageStatus {
        thread_id: String,
        message_id: String,
        delivery: MessageDelivery,
    },
    BridgeStatus {
        connected: bool,
        phone_name: String,
        detail: String,
    },
    CallEvent {
        phase: CallPhase,
        name: String,
        phone: String,
        label: String,
    },
}

/// Parsed oFono / HFP call descriptor from D-Bus telemetry output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalCallInfo {
    pub object_path: String,
    pub state: String,
    pub number: String,
    pub name: String,
}

pub fn detect_bridge_protocol(url: &str) -> BridgeProtocol {
    if std::env::var("GX470_GMESSAGES_MODE")
        .is_ok_and(|v| v.trim().eq_ignore_ascii_case("matrix"))
    {
        return BridgeProtocol::Matrix;
    }
    let lower = url.trim().to_ascii_lowercase();
    if lower.starts_with("matrix:") || lower.contains("/_matrix") {
        BridgeProtocol::Matrix
    } else {
        BridgeProtocol::GxGmessages
    }
}

pub fn normalize_bridge_url(raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return String::new();
    }
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        trimmed.to_string()
    } else if let Some(rest) = trimmed.strip_prefix("matrix://") {
        format!("https://{}", rest.trim_end_matches('/'))
    } else if let Some(rest) = trimmed.strip_prefix("matrix:") {
        format!("https://{}", rest.trim_start_matches('/').trim_end_matches('/'))
    } else {
        format!("http://{trimmed}")
    }
}

fn percent_encode_query(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            use std::fmt::Write;
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

pub fn ws_events_url(base_url: &str, token: &str) -> Option<String> {
    let norm = normalize_bridge_url(base_url);
    if norm.is_empty() {
        return None;
    }
    let ws_base = if let Some(rest) = norm.strip_prefix("https://") {
        format!("wss://{rest}")
    } else if let Some(rest) = norm.strip_prefix("http://") {
        format!("ws://{rest}")
    } else {
        return None;
    };
    let trimmed_tok = token.trim();
    if trimmed_tok.is_empty() {
        Some(format!("{ws_base}/ws/events"))
    } else {
        Some(format!(
            "{ws_base}/ws/events?token={}",
            percent_encode_query(trimmed_tok)
        ))
    }
}

fn str_field(v: &Value, keys: &[&str]) -> String {
    for k in keys {
        if let Some(s) = v.get(*k).and_then(Value::as_str) {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
    }
    String::new()
}

fn u64_field(v: &Value, keys: &[&str]) -> Option<u64> {
    for k in keys {
        if let Some(n) = v.get(*k).and_then(Value::as_u64) {
            return Some(n);
        }
    }
    None
}

fn parse_delivery_str(raw: &str) -> MessageDelivery {
    match raw.trim().to_ascii_lowercase().as_str() {
        "sending" | "pending" | "queued" => MessageDelivery::Sending,
        "delivered" => MessageDelivery::Delivered,
        "read" | "seen" => MessageDelivery::Read,
        "failed" | "error" => MessageDelivery::Failed,
        _ => MessageDelivery::Sent,
    }
}

fn hue_for_name(name: &str) -> u8 {
    let sum: usize = name.bytes().map(usize::from).sum();
    (sum % 6) as u8
}

fn parse_message_value(v: &Value, default_sender: &str, default_transport: MessageTransport) -> Option<ChatMessage> {
    let body = str_field(v, &["body", "text", "message"]);
    if body.is_empty() {
        return None;
    }
    let id = str_field(v, &["id", "messageId", "eventId"]);
    let outgoing = v
        .get("outgoing")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let sender_name = {
        let s = str_field(v, &["senderName", "sender"]);
        if !s.is_empty() {
            s
        } else if outgoing {
            "You".to_string()
        } else {
            default_sender.to_string()
        }
    };
    let ts = u64_field(v, &["timestampMs", "timestamp", "ts"]).unwrap_or_else(now_ms);
    let time_label = {
        let lbl = str_field(v, &["timeLabel"]);
        if lbl.is_empty() {
            "Synced".to_string()
        } else {
            lbl
        }
    };
    let transport = match str_field(v, &["transport"]).as_str() {
        "" => default_transport,
        other => MessageTransport::from_str_lossy(other),
    };
    let delivery = parse_delivery_str(&str_field(v, &["delivery", "status"]));
    Some(ChatMessage {
        id: if id.is_empty() {
            format!("sync-{ts}")
        } else {
            id
        },
        sender_name,
        outgoing,
        body,
        timestamp_ms: ts,
        time_label,
        transport,
        delivery,
    })
}

fn parse_thread_value(v: &Value) -> Option<MessageThread> {
    let id = str_field(v, &["id", "threadId", "roomId"]);
    let phone_raw = str_field(v, &["phoneNumber", "phone", "address"]);
    let phone_number = if phone_raw.is_empty() {
        String::new()
    } else {
        format_phone_number(&phone_raw)
    };
    let contact_name = {
        let n = str_field(v, &["contactName", "name", "sender", "title"]);
        if !n.is_empty() {
            n
        } else if !phone_number.is_empty() {
            phone_number.clone()
        } else {
            return None;
        }
    };
    let resolved_id = if !id.is_empty() {
        id
    } else {
        let d = normalize_digits(&phone_number);
        if !d.is_empty() {
            format!("t-{d}")
        } else {
            format!("t-{}", contact_name.to_ascii_lowercase().replace(' ', "-"))
        }
    };
    let transport = match str_field(v, &["transport"]).as_str() {
        "" => MessageTransport::Rcs,
        other => MessageTransport::from_str_lossy(other),
    };
    let mut messages: Vec<ChatMessage> = v
        .get("messages")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|m| parse_message_value(m, &contact_name, transport))
                .collect()
        })
        .unwrap_or_default();
    if messages.is_empty() {
        let preview = str_field(v, &["preview", "lastMessage", "snippet"]);
        if !preview.is_empty() {
            let ts = u64_field(v, &["lastMessageMs", "timestampMs"]).unwrap_or_else(now_ms);
            messages.push(ChatMessage {
                id: format!("sync-prev-{resolved_id}-{ts}"),
                sender_name: contact_name.clone(),
                outgoing: false,
                body: preview,
                timestamp_ms: ts,
                time_label: "Synced".to_string(),
                transport,
                delivery: MessageDelivery::Delivered,
            });
        }
    }
    let last_message_ms = u64_field(v, &["lastMessageMs", "timestampMs"])
        .or_else(|| messages.last().map(|m| m.timestamp_ms))
        .unwrap_or_else(now_ms);
    let last_time_label = {
        let lbl = str_field(v, &["lastTimeLabel", "timeLabel"]);
        if !lbl.is_empty() {
            lbl
        } else {
            messages
                .last()
                .map(|m| m.time_label.clone())
                .unwrap_or_else(|| "Synced".to_string())
        }
    };
    let unread_count = u64_field(v, &["unreadCount", "unread"])
        .and_then(|u| u32::try_from(u).ok())
        .unwrap_or(0);
    let initials = {
        let ini = str_field(v, &["initials"]);
        if ini.is_empty() {
            initials_for(&contact_name, &phone_number)
        } else {
            ini
        }
    };
    let avatar_hue = u64_field(v, &["avatarHue"])
        .and_then(|h| u8::try_from(h).ok())
        .filter(|&h| h <= 5)
        .unwrap_or_else(|| hue_for_name(&contact_name));

    Some(MessageThread {
        id: resolved_id,
        contact_name,
        phone_number,
        initials,
        avatar_hue,
        transport,
        unread_count,
        muted: v.get("muted").and_then(Value::as_bool).unwrap_or(false),
        pinned: v.get("pinned").and_then(Value::as_bool).unwrap_or(false),
        last_message_ms,
        last_time_label,
        messages,
    })
}

fn parse_contact_value(v: &Value) -> Option<Contact> {
    let name = str_field(v, &["name", "contactName"]);
    let phone_raw = str_field(v, &["phoneNumber", "phone"]);
    if name.is_empty() && phone_raw.is_empty() {
        return None;
    }
    let phone_number = format_phone_number(&phone_raw);
    let disp_name = if name.is_empty() {
        phone_number.clone()
    } else {
        name
    };
    let id = str_field(v, &["id"]);
    let label = {
        let l = str_field(v, &["label"]);
        if l.is_empty() { "Mobile".to_string() } else { l }
    };
    let initials = {
        let ini = str_field(v, &["initials"]);
        if ini.is_empty() {
            initials_for(&disp_name, &phone_number)
        } else {
            ini
        }
    };
    let avatar_hue = u64_field(v, &["avatarHue"])
        .and_then(|h| u8::try_from(h).ok())
        .filter(|&h| h <= 5)
        .unwrap_or_else(|| hue_for_name(&disp_name));
    Some(Contact {
        id: if id.is_empty() {
            format!("c-{}", disp_name.to_ascii_lowercase().replace(' ', "-"))
        } else {
            id
        },
        name: disp_name,
        phone_number,
        label,
        initials,
        avatar_hue,
        favorite: v.get("favorite").and_then(Value::as_bool).unwrap_or(false),
    })
}

/// Parses GX470 `gmessages-bridge` `/api/threads` JSON into threads and contacts.
pub fn parse_gmessages_threads_json(
    bytes: &[u8],
) -> Result<(Vec<MessageThread>, Vec<Contact>), String> {
    let root: Value = serde_json::from_slice(bytes).map_err(|e| format!("invalid JSON: {e}"))?;
    let threads_arr = if let Some(arr) = root.get("threads").and_then(Value::as_array) {
        arr
    } else if let Some(arr) = root.as_array() {
        arr
    } else {
        return Err("missing 'threads' array in bridge response".to_string());
    };
    let threads: Vec<MessageThread> = threads_arr.iter().filter_map(parse_thread_value).collect();
    let contacts: Vec<Contact> = root
        .get("contacts")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(parse_contact_value).collect())
        .unwrap_or_default();
    Ok((threads, contacts))
}

/// Parses a single `/ws/events` JSON frame pushed by the companion Google Messages bridge.
pub fn parse_gmessages_ws_event(text: &str) -> Option<BridgeWsEvent> {
    let v: Value = serde_json::from_str(text).ok()?;
    let ev_type = str_field(&v, &["type", "event"]).to_ascii_lowercase();
    match ev_type.as_str() {
        "message.received" | "message" => {
            let body = str_field(&v, &["body", "text", "message"]);
            if body.is_empty() {
                return None;
            }
            let thread_id = str_field(&v, &["threadId", "id"]);
            let sender = str_field(&v, &["sender", "senderName", "contactName"]);
            let phone = str_field(&v, &["phone", "phoneNumber"]);
            let transport = MessageTransport::from_str_lossy(&str_field(&v, &["transport"]));
            Some(BridgeWsEvent::MessageReceived {
                thread_id,
                sender,
                phone,
                body,
                transport,
            })
        }
        "message.status" | "status.update" => {
            let thread_id = str_field(&v, &["threadId"]);
            let message_id = str_field(&v, &["messageId", "id"]);
            let delivery = parse_delivery_str(&str_field(&v, &["delivery", "status"]));
            if thread_id.is_empty() || message_id.is_empty() {
                None
            } else {
                Some(BridgeWsEvent::MessageStatus {
                    thread_id,
                    message_id,
                    delivery,
                })
            }
        }
        "bridge.status" | "status" => {
            let connected = v.get("connected").and_then(Value::as_bool).unwrap_or(true);
            let phone_name = str_field(&v, &["phoneName", "deviceName"]);
            let detail = str_field(&v, &["detail", "statusText"]);
            Some(BridgeWsEvent::BridgeStatus {
                connected,
                phone_name,
                detail,
            })
        }
        "call.event" | "call" => {
            let phase_raw = str_field(&v, &["phase", "state"]).to_ascii_lowercase();
            let phase = match phase_raw.as_str() {
                "incoming" | "ringing" => CallPhase::Incoming,
                "dialing" | "alerting" => CallPhase::Dialing,
                "active" | "connected" => CallPhase::Active,
                "held" | "hold" => CallPhase::Held,
                _ => CallPhase::Idle,
            };
            Some(BridgeWsEvent::CallEvent {
                phase,
                name: str_field(&v, &["name", "contactName"]),
                phone: str_field(&v, &["phone", "phoneNumber"]),
                label: str_field(&v, &["label"]),
            })
        }
        _ => None,
    }
}

/// Parses a Matrix `/_matrix/client/v3/sync` response (e.g. from `mautrix-gmessages`).
pub fn parse_matrix_sync_json(bytes: &[u8]) -> Result<Vec<MessageThread>, String> {
    let root: Value = serde_json::from_slice(bytes).map_err(|e| format!("invalid Matrix JSON: {e}"))?;
    let Some(joined) = root
        .get("rooms")
        .and_then(|r| r.get("join"))
        .and_then(Value::as_object)
    else {
        return Ok(Vec::new());
    };

    let mut out = Vec::new();
    for (room_id, room_val) in joined {
        let mut room_name = room_val
            .get("state")
            .and_then(|s| s.get("events"))
            .and_then(Value::as_array)
            .and_then(|events| {
                events.iter().find_map(|ev| {
                    (ev.get("type").and_then(Value::as_str) == Some("m.room.name"))
                        .then(|| {
                            ev.get("content")
                                .and_then(|c| c.get("name"))
                                .and_then(Value::as_str)
                                .map(|s| s.trim().to_string())
                        })
                        .flatten()
                })
            })
            .unwrap_or_default();

        let timeline_events = room_val
            .get("timeline")
            .and_then(|t| t.get("events"))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();

        let mut msgs = Vec::new();
        for ev in &timeline_events {
            if ev.get("type").and_then(Value::as_str) != Some("m.room.message") {
                continue;
            }
            let Some(content) = ev.get("content") else {
                continue;
            };
            if content.get("msgtype").and_then(Value::as_str) != Some("m.text") {
                continue;
            }
            let body = content
                .get("body")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            if body.is_empty() {
                continue;
            }
            let sender = ev
                .get("sender")
                .and_then(Value::as_str)
                .unwrap_or("Contact")
                .trim()
                .to_string();
            if room_name.is_empty() {
                room_name = sender.clone();
            }
            let ts = ev
                .get("origin_server_ts")
                .and_then(Value::as_u64)
                .unwrap_or_else(now_ms);
            let event_id = ev
                .get("event_id")
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| format!("mx-{ts}"));
            msgs.push(ChatMessage {
                id: event_id,
                sender_name: sender,
                outgoing: false,
                body,
                timestamp_ms: ts,
                time_label: "RCS".to_string(),
                transport: MessageTransport::Rcs,
                delivery: MessageDelivery::Delivered,
            });
        }

        if msgs.is_empty() {
            continue;
        }
        msgs.sort_by_key(|m| m.timestamp_ms);
        let last_ms = msgs.last().map(|m| m.timestamp_ms).unwrap_or_else(now_ms);
        let unread_count = room_val
            .get("unread_notifications")
            .and_then(|u| u.get("notification_count"))
            .and_then(Value::as_u64)
            .and_then(|n| u32::try_from(n).ok())
            .unwrap_or(0);
        let display = if room_name.is_empty() {
            room_id.clone()
        } else {
            room_name
        };
        out.push(MessageThread {
            id: room_id.clone(),
            contact_name: display.clone(),
            phone_number: String::new(),
            initials: initials_for(&display, ""),
            avatar_hue: hue_for_name(&display),
            transport: MessageTransport::Rcs,
            unread_count,
            muted: false,
            pinned: false,
            last_message_ms: last_ms,
            last_time_label: "Synced".to_string(),
            messages: msgs,
        });
    }
    out.sort_by(|a, b| b.last_message_ms.cmp(&a.last_message_ms));
    Ok(out)
}

/// Parses `bluetoothctl devices Connected` lines (`Device MAC Name`).
pub fn parse_bluetoothctl_devices(output: &str) -> Vec<(String, String)> {
    output
        .lines()
        .filter_map(|line| {
            let trimmed = line.trim();
            let rest = trimmed.strip_prefix("Device ")?;
            let (mac, name) = rest.split_once(char::is_whitespace)?;
            let mac = mac.trim();
            let name = name.trim();
            if mac.len() >= 11 && !name.is_empty() {
                Some((mac.to_string(), name.to_string()))
            } else {
                None
            }
        })
        .collect()
}

/// Reads `phone.active` from LIVI core's `state/status.json`.
pub fn parse_livi_status_phone_active(bytes: &[u8]) -> Option<bool> {
    let v: Value = serde_json::from_slice(bytes).ok()?;
    v.get("phone")?.get("active")?.as_bool()
}

fn extract_quoted_field(line: &str, key: &str) -> Option<String> {
    let needle = format!("{key}=\"");
    let start = line.find(&needle)? + needle.len();
    let rest = &line[start..];
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

/// Parses structured oFono voicecall telemetry lines (`/modem/voicecall01 State="incoming" LineIdentification="..." Name="..."`).
pub fn parse_ofono_calls_output(output: &str) -> Vec<ExternalCallInfo> {
    output
        .lines()
        .filter_map(|line| {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                return None;
            }
            let object_path = trimmed.split_whitespace().next()?.to_string();
            if !object_path.starts_with('/') {
                return None;
            }
            let state = extract_quoted_field(trimmed, "State")?;
            let number = extract_quoted_field(trimmed, "LineIdentification").unwrap_or_default();
            let name = extract_quoted_field(trimmed, "Name").unwrap_or_default();
            Some(ExternalCallInfo {
                object_path,
                state,
                number,
                name,
            })
        })
        .collect()
}

fn add_bearer(
    builder: reqwest::RequestBuilder,
    token: &str,
) -> reqwest::RequestBuilder {
    let t = token.trim();
    if t.is_empty() {
        builder
    } else {
        builder.header(AUTHORIZATION, format!("Bearer {t}"))
    }
}

/// Syncs remote threads & contacts over Tailscale (`GX470 gmessages-bridge` or `Matrix`).
pub async fn sync_remote_bridge(
    client: &reqwest::Client,
    base_url: &str,
    token: &str,
) -> Result<(Vec<MessageThread>, Vec<Contact>, String), String> {
    let norm = normalize_bridge_url(base_url);
    if norm.is_empty() {
        return Err("bridge URL is empty".to_string());
    }
    match detect_bridge_protocol(&norm) {
        BridgeProtocol::GxGmessages => {
            let url = format!("{norm}/api/threads");
            let resp = add_bearer(client.get(&url).timeout(BRIDGE_HTTP_TIMEOUT), token)
                .send()
                .await
                .map_err(|e| format!("bridge unreachable: {e}"))?;
            if !resp.status().is_success() {
                return Err(format!("bridge HTTP {}", resp.status()));
            }
            let bytes = resp
                .bytes()
                .await
                .map_err(|e| format!("read error: {e}"))?;
            let (threads, contacts) = parse_gmessages_threads_json(&bytes)?;
            let detail = format!("Connected to {norm} ({} threads)", threads.len());
            Ok((threads, contacts, detail))
        }
        BridgeProtocol::Matrix => {
            let url = format!("{norm}/_matrix/client/v3/sync?timeout=0");
            let resp = add_bearer(client.get(&url).timeout(BRIDGE_HTTP_TIMEOUT), token)
                .send()
                .await
                .map_err(|e| format!("Matrix unreachable: {e}"))?;
            if !resp.status().is_success() {
                return Err(format!("Matrix HTTP {}", resp.status()));
            }
            let bytes = resp
                .bytes()
                .await
                .map_err(|e| format!("Matrix read error: {e}"))?;
            let threads = parse_matrix_sync_json(&bytes)?;
            let detail = format!("Matrix sync ({} rooms)", threads.len());
            Ok((threads, Vec::new(), detail))
        }
    }
}

fn try_bt_map_send_blocking(recipient: &str, body: &str) -> Result<MessageDelivery, String> {
    if let Ok(cmd) = std::env::var("GX470_BT_MAP_SEND_CMD")
        && !cmd.trim().is_empty()
    {
        let status = Command::new(cmd.trim())
            .args([recipient, body])
            .status()
            .map_err(|e| format!("BT MAP helper failed: {e}"))?;
        return if status.success() {
            Ok(MessageDelivery::Sent)
        } else {
            Err(format!("BT MAP helper exited {status}"))
        };
    }

    #[cfg(target_os = "linux")]
    {
        if Command::new("obexctl")
            .args(["send", recipient, body])
            .status()
            .is_ok_and(|s| s.success())
        {
            return Ok(MessageDelivery::Sent);
        }
    }

    Err("Bluetooth MAP transport unavailable".to_string())
}

/// Dispatches an outgoing message to Tailscale Google Messages, Matrix, or Bluetooth MAP fallback.
pub async fn dispatch_outgoing_message(
    client: &reqwest::Client,
    base_url: &str,
    token: &str,
    bt_map_enabled: bool,
    thread_id: &str,
    recipient_phone: &str,
    body: &str,
) -> Result<MessageDelivery, String> {
    let norm = normalize_bridge_url(base_url);
    let mut last_err = String::new();

    if !norm.is_empty() {
        match detect_bridge_protocol(&norm) {
            BridgeProtocol::GxGmessages => {
                let url = format!("{norm}/api/messages/send");
                let payload = serde_json::json!({
                    "threadId": thread_id,
                    "recipient": recipient_phone,
                    "body": body,
                });
                match add_bearer(
                    client
                        .post(&url)
                        .timeout(BRIDGE_HTTP_TIMEOUT)
                        .header("Content-Type", "application/json")
                        .body(payload.to_string()),
                    token,
                )
                .send()
                .await
                {
                    Ok(resp) if resp.status().is_success() => {
                        return Ok(MessageDelivery::Delivered);
                    }
                    Ok(resp) => {
                        last_err = format!("bridge send HTTP {}", resp.status());
                    }
                    Err(e) => {
                        last_err = format!("bridge send error: {e}");
                    }
                }
            }
            BridgeProtocol::Matrix => {
                let txn = now_ms();
                let url = format!(
                    "{norm}/_matrix/client/v3/rooms/{}/send/m.room.message/{txn}",
                    percent_encode_query(thread_id)
                );
                let payload = serde_json::json!({
                    "msgtype": "m.text",
                    "body": body,
                });
                match add_bearer(
                    client
                        .put(&url)
                        .timeout(BRIDGE_HTTP_TIMEOUT)
                        .header("Content-Type", "application/json")
                        .body(payload.to_string()),
                    token,
                )
                .send()
                .await
                {
                    Ok(resp) if resp.status().is_success() => {
                        return Ok(MessageDelivery::Delivered);
                    }
                    Ok(resp) => {
                        last_err = format!("Matrix send HTTP {}", resp.status());
                    }
                    Err(e) => {
                        last_err = format!("Matrix send error: {e}");
                    }
                }
            }
        }
    }

    if bt_map_enabled {
        let recip = recipient_phone.to_string();
        let txt = body.to_string();
        if let Ok(Ok(delivery)) =
            tokio::task::spawn_blocking(move || try_bt_map_send_blocking(&recip, &txt)).await
        {
            return Ok(delivery);
        }
    }

    if last_err.is_empty() {
        Err("No active messaging transport".to_string())
    } else {
        Err(last_err)
    }
}

/// Best-effort read-receipt mark on the Tailscale bridge.
pub async fn dispatch_mark_read(
    client: &reqwest::Client,
    base_url: &str,
    token: &str,
    thread_id: &str,
) {
    let norm = normalize_bridge_url(base_url);
    if norm.is_empty() || thread_id.is_empty() {
        return;
    }
    if detect_bridge_protocol(&norm) != BridgeProtocol::GxGmessages {
        return;
    }
    let url = format!("{norm}/api/threads/{}/read", percent_encode_query(thread_id));
    let _ = add_bearer(client.post(&url).timeout(READ_HTTP_TIMEOUT), token)
        .send()
        .await;
}

/// Forwards HFP call controls to LIVI core (`/telemetry` steering key) and Linux oFono if present.
pub async fn dispatch_call_control(livi_telemetry_addr: Option<&str>, action: CallControlAction) {
    if let Some(addr) = livi_telemetry_addr {
        let key = match action {
            CallControlAction::Answer => Some(gx470_canbox::state::SteeringKey::PhoneAccept),
            CallControlAction::Hangup => Some(gx470_canbox::state::SteeringKey::PhoneReject),
            _ => None,
        };
        if let Some(key) = key {
            let _ = tokio::time::timeout(
                Duration::from_millis(400),
                gx470_canbox::livi_bridge::push_livi_key(addr, key),
            )
            .await;
        }
    }

    #[cfg(target_os = "linux")]
    {
        let _ = tokio::task::spawn_blocking(move || dispatch_ofono_blocking(action)).await;
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = action;
    }
}

#[cfg(target_os = "linux")]
fn dispatch_ofono_blocking(action: CallControlAction) {
    let modems_out = Command::new("busctl")
        .args(["call", "org.ofono", "/", "org.ofono.Manager", "GetModems"])
        .output();
    let Ok(out) = modems_out else {
        return;
    };
    if !out.status.success() {
        return;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let Some(modem_path) = text
        .split('"')
        .find(|s| s.starts_with('/') && !s.starts_with("/org/"))
        .map(str::to_string)
    else {
        return;
    };

    match action {
        CallControlAction::Hangup => {
            let _ = Command::new("busctl")
                .args([
                    "call",
                    "org.ofono",
                    &modem_path,
                    "org.ofono.VoiceCallManager",
                    "HangupAll",
                ])
                .status();
        }
        CallControlAction::Dial(num) => {
            let _ = Command::new("busctl")
                .args([
                    "call",
                    "org.ofono",
                    &modem_path,
                    "org.ofono.VoiceCallManager",
                    "Dial",
                    "ss",
                    &num,
                    "default",
                ])
                .status();
        }
        CallControlAction::Dtmf(tones) => {
            let _ = Command::new("busctl")
                .args([
                    "call",
                    "org.ofono",
                    &modem_path,
                    "org.ofono.VoiceCallManager",
                    "SendTones",
                    "s",
                    &tones,
                ])
                .status();
        }
        CallControlAction::SetMuted(muted) => {
            let val = if muted { "true" } else { "false" };
            let _ = Command::new("busctl")
                .args([
                    "call",
                    "org.ofono",
                    &modem_path,
                    "org.ofono.CallVolume",
                    "SetProperty",
                    "sv",
                    "Muted",
                    "b",
                    val,
                ])
                .status();
        }
        CallControlAction::Answer => {
            if let Ok(calls) = Command::new("busctl")
                .args([
                    "call",
                    "org.ofono",
                    &modem_path,
                    "org.ofono.VoiceCallManager",
                    "GetCalls",
                ])
                .output()
            {
                let stdout = String::from_utf8_lossy(&calls.stdout);
                if let Some(call_path) = stdout
                    .split('"')
                    .find(|s| s.contains("/voicecall"))
                    .map(str::to_string)
                {
                    let _ = Command::new("busctl")
                        .args(["call", "org.ofono", &call_path, "org.ofono.VoiceCall", "Answer"])
                        .status();
                }
            }
        }
    }
}

fn probe_linux_bt_map_device() -> Option<(String, String)> {
    #[cfg(target_os = "linux")]
    {
        if let Ok(out) = Command::new("bluetoothctl")
            .args(["devices", "Connected"])
            .output()
            && out.status.success()
        {
            let text = String::from_utf8_lossy(&out.stdout);
            return parse_bluetoothctl_devices(&text).into_iter().next();
        }
    }
    None
}

fn apply_ws_event(app: &BridgeAppState, ev: BridgeWsEvent) {
    let mut spoken: Option<String> = None;
    let snap = {
        let mut st = app.state.lock().expect("bridge state lock");
        match ev {
            BridgeWsEvent::MessageReceived {
                thread_id: _,
                sender,
                phone,
                body,
                transport,
            } => {
                let (_, toast) = st.comms.receive_incoming_message(
                    &sender,
                    &phone,
                    &body,
                    transport,
                    now_ms(),
                );
                if st.comms.snapshot().settings.auto_read_incoming
                    && st.voice_mode != VoiceMode::Muted
                {
                    spoken = Some(format!("New message from {}: {}", toast.sender_name, toast.body));
                }
            }
            BridgeWsEvent::MessageStatus {
                thread_id,
                message_id,
                delivery,
            } => {
                if !st.comms.update_message_delivery(&thread_id, &message_id, delivery) {
                    return;
                }
            }
            BridgeWsEvent::BridgeStatus {
                connected,
                phone_name,
                detail,
            } => {
                let (mode, status_text) = if connected {
                    (
                        BridgeMode::GoogleMessagesTailscale,
                        BridgeMode::GoogleMessagesTailscale.label().to_string(),
                    )
                } else {
                    (BridgeMode::Offline, BridgeMode::Offline.label().to_string())
                };
                let full_detail = if !phone_name.is_empty() && !detail.is_empty() {
                    format!("{phone_name} · {detail}")
                } else if !detail.is_empty() {
                    detail
                } else if !phone_name.is_empty() {
                    phone_name
                } else {
                    "Connected via Tailscale".to_string()
                };
                st.comms
                    .set_bridge_state(mode, status_text, full_detail, false);
            }
            BridgeWsEvent::CallEvent {
                phase,
                name,
                phone,
                label,
            } => match phase {
                CallPhase::Incoming => {
                    let was_playing = st.ytm_snapshot.now_playing.playing;
                    let call = st
                        .comms
                        .receive_incoming_call(&name, &phone, &label, now_ms(), was_playing);
                    if st.voice_mode != VoiceMode::Muted {
                        spoken = Some(format!("Incoming call from {}", call.contact_name));
                    }
                }
                CallPhase::Active => {
                    let answered = st.comms.answer_call(now_ms())
                        || st.comms.connect_dialing_call(now_ms());
                    if !answered && !name.is_empty() {
                        let _ = st.comms.receive_incoming_call(&name, &phone, &label, now_ms(), false);
                        let _ = st.comms.answer_call(now_ms());
                    }
                }
                CallPhase::Idle => {
                    let _ = st.comms.end_call(now_ms());
                }
                CallPhase::Dialing | CallPhase::Held => {}
            },
        }
        st.comms.snapshot().clone()
    };
    let _ = app.ui_events_tx.send(RuntimeUiEvent::CommsUpdated(snap));
    if let Some(prompt) = spoken {
        app.tts.speak(&prompt);
    }
}

fn resolve_livi_status_path() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("GX470_LIVI_STATUS_PATH") {
        let trimmed = p.trim();
        if !trimmed.is_empty() {
            return Some(PathBuf::from(trimmed));
        }
    }
    if let Ok(dir) = std::env::var("XDG_RUNTIME_DIR") {
        let cand = PathBuf::from(dir).join("livi/state/status.json");
        if cand.exists() {
            return Some(cand);
        }
    }
    None
}

async fn watch_livi_call_status(app: BridgeAppState) {
    let mut last_active = false;
    let mut interval = tokio::time::interval(Duration::from_millis(1500));
    interval.tick().await;
    loop {
        interval.tick().await;
        let Some(path) = resolve_livi_status_path() else {
            continue;
        };
        let Ok(bytes) = tokio::fs::read(&path).await else {
            continue;
        };
        let Some(active) = parse_livi_status_phone_active(&bytes) else {
            continue;
        };
        if active == last_active {
            continue;
        }
        last_active = active;
        let snap = {
            let mut st = app.state.lock().expect("bridge state lock");
            let currently_live = st
                .comms
                .snapshot()
                .active_call
                .as_ref()
                .is_some_and(|c| c.phase.is_live());
            if active && !currently_live {
                let dev_name = st.comms.snapshot().settings.hfp_device_name.clone();
                let _ = st.comms.receive_incoming_call(
                    &dev_name,
                    "",
                    "Bluetooth HFP",
                    now_ms(),
                    false,
                );
                let _ = st.comms.answer_call(now_ms());
                Some(st.comms.snapshot().clone())
            } else if !active && currently_live {
                let _ = st.comms.end_call(now_ms());
                Some(st.comms.snapshot().clone())
            } else {
                None
            }
        };
        if let Some(snap) = snap {
            let _ = app.ui_events_tx.send(RuntimeUiEvent::CommsUpdated(snap));
        }
    }
}

/// Runs the non-blocking Communications bridge supervision loop (Tailscale WS/HTTP, Matrix, BT MAP, HFP).
pub async fn run_comms_bridge_loop(app: BridgeAppState) {
    if !app.cfg.mock_gps && !cfg!(test) {
        let watcher_app = app.clone();
        app.rt.spawn(async move {
            watch_livi_call_status(watcher_app).await;
        });
    }

    let mut backoff_idx = 0usize;
    const BACKOFFS_SECS: &[u64] = &[3, 6, 15, 30];

    loop {
        let (url, token, bt_map_enabled, current_mode) = {
            let st = app.state.lock().expect("bridge state lock");
            let s = &st.comms.snapshot().settings;
            (
                s.gmessages_url.clone(),
                s.gmessages_token.clone(),
                s.bt_map_enabled,
                st.comms.snapshot().bridge_mode,
            )
        };

        if url.trim().is_empty() {
            backoff_idx = 0;
            if !app.cfg.mock_gps
                && bt_map_enabled
                && let Ok(Some((_mac, dev_name))) =
                    tokio::task::spawn_blocking(probe_linux_bt_map_device).await
            {
                let snap = {
                    let mut st = app.state.lock().expect("bridge state lock");
                    st.comms.set_hfp_status(true, dev_name.clone(), None);
                    st.comms.set_bridge_state(
                        BridgeMode::BluetoothMap,
                        BridgeMode::BluetoothMap.label().to_string(),
                        format!("Bluetooth MAP linked to {dev_name}"),
                        false,
                    );
                    st.comms.snapshot().clone()
                };
                let _ = app.ui_events_tx.send(RuntimeUiEvent::CommsUpdated(snap));
            } else if current_mode != BridgeMode::Demo {
                let snap = {
                    let mut st = app.state.lock().expect("bridge state lock");
                    st.comms.set_bridge_state(
                        BridgeMode::Demo,
                        BridgeMode::Demo.label().to_string(),
                        "Demo mode · configure home server URL in Settings".to_string(),
                        false,
                    );
                    st.comms.snapshot().clone()
                };
                let _ = app.ui_events_tx.send(RuntimeUiEvent::CommsUpdated(snap));
            }

            app.comms_notify.notified().await;
            continue;
        }

        // Attempt initial sync against Tailscale / Matrix endpoint
        {
            let mut st = app.state.lock().expect("bridge state lock");
            st.comms.snapshot_mut().bridge_connecting = true;
            let snap = st.comms.snapshot().clone();
            let _ = app.ui_events_tx.send(RuntimeUiEvent::CommsUpdated(snap));
        }

        match sync_remote_bridge(&app.http_client, &url, &token).await {
            Ok((threads, contacts, detail)) => {
                backoff_idx = 0;
                info!(%detail, "Communications bridge synced");
                let snap = {
                    let mut st = app.state.lock().expect("bridge state lock");
                    st.comms.merge_synced_threads(threads, contacts);
                    st.comms.set_bridge_state(
                        BridgeMode::GoogleMessagesTailscale,
                        BridgeMode::GoogleMessagesTailscale.label().to_string(),
                        detail,
                        false,
                    );
                    st.comms.snapshot().clone()
                };
                let _ = app.ui_events_tx.send(RuntimeUiEvent::CommsUpdated(snap));

                match detect_bridge_protocol(&url) {
                    BridgeProtocol::GxGmessages => {
                        if let Some(ws_url) = ws_events_url(&url, &token)
                            && let Ok(mut req) = ws_url.into_client_request()
                        {
                            if !token.trim().is_empty()
                                && let Ok(val) = format!("Bearer {}", token.trim()).parse()
                            {
                                req.headers_mut().insert(AUTHORIZATION, val);
                            }
                            if let Ok((ws_stream, _)) =
                                tokio::time::timeout(BRIDGE_HTTP_TIMEOUT, connect_async(req))
                                    .await
                                    .unwrap_or_else(|_| {
                                        Err(tokio_tungstenite::tungstenite::Error::ConnectionClosed)
                                    })
                            {
                                let (mut sink, mut stream) = ws_stream.split();
                                loop {
                                    tokio::select! {
                                        _ = app.comms_notify.notified() => {
                                            let _ = sink.send(Message::Close(None)).await;
                                            break;
                                        }
                                        frame = stream.next() => {
                                            match frame {
                                                Some(Ok(Message::Text(txt))) => {
                                                    if let Some(ev) = parse_gmessages_ws_event(txt.as_str()) {
                                                        apply_ws_event(&app, ev);
                                                    }
                                                }
                                                Some(Ok(Message::Ping(p))) => {
                                                    if sink.send(Message::Pong(p)).await.is_err() {
                                                        break;
                                                    }
                                                }
                                                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                                                _ => {}
                                            }
                                        }
                                    }
                                }
                                continue;
                            }
                        }
                    }
                    BridgeProtocol::Matrix => {
                        tokio::select! {
                            _ = app.comms_notify.notified() => { continue; }
                            _ = tokio::time::sleep(Duration::from_secs(5)) => { continue; }
                        }
                    }
                }
            }
            Err(err) => {
                warn!(%err, "Communications bridge sync failed");
                let bt_device = if !app.cfg.mock_gps && bt_map_enabled {
                    tokio::task::spawn_blocking(probe_linux_bt_map_device)
                        .await
                        .ok()
                        .flatten()
                } else {
                    None
                };
                let snap = {
                    let mut st = app.state.lock().expect("bridge state lock");
                    if let Some((_mac, dev_name)) = bt_device {
                        st.comms.set_hfp_status(true, dev_name.clone(), None);
                        st.comms.set_bridge_state(
                            BridgeMode::BluetoothMap,
                            BridgeMode::BluetoothMap.label().to_string(),
                            format!("Tailscale offline ({err}) · BT MAP ({dev_name})"),
                            false,
                        );
                    } else {
                        st.comms.set_bridge_state(
                            BridgeMode::Offline,
                            BridgeMode::Offline.label().to_string(),
                            err,
                            false,
                        );
                    }
                    st.comms.snapshot().clone()
                };
                let _ = app.ui_events_tx.send(RuntimeUiEvent::CommsUpdated(snap));
            }
        }

        let wait_s = BACKOFFS_SECS[backoff_idx.min(BACKOFFS_SECS.len() - 1)];
        backoff_idx = (backoff_idx + 1).min(BACKOFFS_SECS.len() - 1);
        debug!(wait_s, "Communications bridge sleeping before retry");
        tokio::select! {
            _ = app.comms_notify.notified() => { backoff_idx = 0; }
            _ = tokio::time::sleep(Duration::from_secs(wait_s)) => {}
        }
    }
}
