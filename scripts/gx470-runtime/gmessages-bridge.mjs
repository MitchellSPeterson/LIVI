#!/usr/bin/env node
// Zero-dependency companion HTTP + WebSocket Google Messages / SMS bridge for GX 470 OS.
// Runs on your always-on Home Linux Server over Tailscale (default :18480) and relays
// incoming webhooks (libgm / mautrix-gmessages / Tasker / SMS) to the Pi 5 over /ws/events.

import crypto from "node:crypto";
import fs from "node:fs";
import http from "node:http";
import path from "node:path";

function parseArgs(argv) {
  const out = {};
  for (let i = 2; i < argv.length; i += 1) {
    const k = argv[i];
    if (k === "--port" && argv[i + 1]) {
      out.port = Number(argv[++i]);
    } else if (k === "--host" && argv[i + 1]) {
      out.host = argv[++i];
    } else if (k === "--token" && argv[i + 1]) {
      out.token = argv[++i];
    } else if (k === "--state" && argv[i + 1]) {
      out.statePath = argv[++i];
    } else if (k === "--help" || k === "-h") {
      out.help = true;
    }
  }
  return out;
}

const args = parseArgs(process.argv);
if (args.help) {
  console.log(`Usage: gmessages-bridge.mjs [options]
  --port <port>      Listen port (env: GX470_GMESSAGES_PORT, default: 18480)
  --host <addr>      Bind host (env: GX470_GMESSAGES_HOST, default: 0.0.0.0)
  --token <secret>   Optional bearer token (env: GX470_GMESSAGES_TOKEN)
  --state <file>     JSON state persistence file (default: ./gx470-bridge-state.json)

Env options:
  GX470_MATRIX_URL   Optional Matrix homeserver (e.g. http://127.0.0.1:8008) for mautrix-gmessages
  GX470_MATRIX_TOKEN Optional Matrix access token
`);
  process.exit(0);
}

const PORT = Number(args.port || process.env.GX470_GMESSAGES_PORT || 18480);
const HOST = args.host || process.env.GX470_GMESSAGES_HOST || "0.0.0.0";
const TOKEN = (args.token || process.env.GX470_GMESSAGES_TOKEN || "").trim();
const MATRIX_URL = (process.env.GX470_MATRIX_URL || "").trim().replace(/\/+$/, "");
const MATRIX_TOKEN = (process.env.GX470_MATRIX_TOKEN || "").trim();
const STATE_PATH =
  args.statePath ||
  process.env.GX470_GMESSAGES_STATE ||
  path.join(process.cwd(), "gx470-bridge-state.json");

function loadState() {
  try {
    if (fs.existsSync(STATE_PATH)) {
      const parsed = JSON.parse(fs.readFileSync(STATE_PATH, "utf8"));
      if (Array.isArray(parsed.threads) && Array.isArray(parsed.contacts)) {
        return parsed;
      }
    }
  } catch (err) {
    console.warn("[gmessages-bridge] failed to load state:", err.message);
  }
  const now = Date.now();
  return {
    contacts: [
      { id: "c-alex", name: "Alex Rivera", phoneNumber: "(303) 555-0148", label: "Mobile", favorite: true },
      { id: "c-sarah", name: "Sarah Chen", phoneNumber: "(303) 555-0192", label: "Mobile", favorite: true },
    ],
    threads: [
      {
        id: "t-alex",
        contactName: "Alex Rivera",
        phoneNumber: "(303) 555-0148",
        transport: "rcs",
        unreadCount: 0,
        lastMessageMs: now - 120000,
        lastTimeLabel: "Tailscale",
        messages: [
          {
            id: "m-bridge-1",
            senderName: "Alex Rivera",
            outgoing: false,
            body: "Connected via Home Linux Tailscale bridge.",
            timestampMs: now - 120000,
            timeLabel: "Tailscale",
            transport: "rcs",
            delivery: "delivered",
          },
        ],
      },
    ],
  };
}

let state = loadState();
let seq = 1;
const wsClients = new Set();

function saveState() {
  try {
    const tmp = `${STATE_PATH}.tmp`;
    fs.writeFileSync(tmp, JSON.stringify(state, null, 2));
    fs.renameSync(tmp, STATE_PATH);
  } catch (err) {
    console.warn("[gmessages-bridge] save error:", err.message);
  }
}

function normalizeDigits(raw) {
  return String(raw || "").replace(/\D/g, "");
}

function isAuthorized(req, urlObj) {
  if (!TOKEN) return true;
  const hdr = req.headers.authorization || "";
  if (hdr === `Bearer ${TOKEN}`) return true;
  if (urlObj.searchParams.get("token") === TOKEN) return true;
  return false;
}

function encodeWsFrame(opcode, payloadBuf) {
  const len = payloadBuf.length;
  let header;
  if (len < 126) {
    header = Buffer.alloc(2);
    header[0] = 0x80 | opcode;
    header[1] = len;
  } else if (len < 65536) {
    header = Buffer.alloc(4);
    header[0] = 0x80 | opcode;
    header[1] = 126;
    header.writeUInt16BE(len, 2);
  } else {
    header = Buffer.alloc(10);
    header[0] = 0x80 | opcode;
    header[1] = 127;
    header.writeBigUInt64BE(BigInt(len), 2);
  }
  return Buffer.concat([header, payloadBuf]);
}

function broadcastEvent(eventObj) {
  const payload = Buffer.from(JSON.stringify(eventObj), "utf8");
  const frame = encodeWsFrame(0x1, payload);
  for (const sock of wsClients) {
    if (!sock.destroyed && sock.writable) {
      sock.write(frame);
    } else {
      wsClients.delete(sock);
    }
  }
}

async function readJsonBody(req) {
  const chunks = [];
  for await (const chunk of req) {
    chunks.push(chunk);
  }
  const raw = Buffer.concat(chunks).toString("utf8");
  if (!raw.trim()) return {};
  return JSON.parse(raw);
}

function sendJson(res, status, obj) {
  const body = JSON.stringify(obj);
  res.writeHead(status, {
    "Content-Type": "application/json; charset=utf-8",
    "Content-Length": Buffer.byteLength(body),
  });
  res.end(body);
}

async function proxyMatrixSend(threadId, text) {
  if (!MATRIX_URL || !MATRIX_TOKEN || !threadId) return false;
  const txn = `${Date.now()}-${seq++}`;
  const url = `${MATRIX_URL}/_matrix/client/v3/rooms/${encodeURIComponent(threadId)}/send/m.room.message/${txn}`;
  const resp = await fetch(url, {
    method: "PUT",
    headers: {
      "Content-Type": "application/json",
      Authorization: `Bearer ${MATRIX_TOKEN}`,
    },
    body: JSON.stringify({ msgtype: "m.text", body: text }),
  });
  return resp.ok;
}

function upsertThread({ threadId, sender, phone, transport, body, outgoing }) {
  const now = Date.now();
  const digits = normalizeDigits(phone);
  let thread = state.threads.find(
    (t) =>
      (threadId && t.id === threadId) ||
      (digits.length >= 7 && normalizeDigits(t.phoneNumber) === digits) ||
      (sender && t.contactName.toLowerCase() === sender.toLowerCase())
  );
  if (!thread) {
    const id = threadId || (digits ? `t-${digits}` : `t-${now}-${seq++}`);
    thread = {
      id,
      contactName: sender || phone || "Unknown",
      phoneNumber: phone || "",
      transport: transport || "rcs",
      unreadCount: 0,
      lastMessageMs: now,
      lastTimeLabel: "Just now",
      messages: [],
    };
    state.threads.unshift(thread);
  }
  const msg = {
    id: `m-${now}-${seq++}`,
    senderName: outgoing ? "You" : thread.contactName,
    outgoing: Boolean(outgoing),
    body,
    timestampMs: now,
    timeLabel: "Just now",
    transport: transport || thread.transport || "rcs",
    delivery: "delivered",
  };
  thread.messages.push(msg);
  thread.lastMessageMs = now;
  thread.lastTimeLabel = "Just now";
  if (outgoing) {
    thread.unreadCount = 0;
  } else {
    thread.unreadCount = (thread.unreadCount || 0) + 1;
  }
  state.threads.sort((a, b) => (b.lastMessageMs || 0) - (a.lastMessageMs || 0));
  saveState();
  return { thread, msg };
}

const server = http.createServer(async (req, res) => {
  const urlObj = new URL(req.url || "/", `http://${req.headers.host || "localhost"}`);
  if (!isAuthorized(req, urlObj)) {
    return sendJson(res, 401, { error: "unauthorized" });
  }

  try {
    if (req.method === "GET" && urlObj.pathname === "/api/health") {
      return sendJson(res, 200, {
        ok: true,
        matrixEnabled: Boolean(MATRIX_URL && MATRIX_TOKEN),
        wsClients: wsClients.size,
        threads: state.threads.length,
      });
    }

    if (req.method === "GET" && urlObj.pathname === "/api/threads") {
      return sendJson(res, 200, {
        threads: state.threads,
        contacts: state.contacts,
      });
    }

    if (req.method === "POST" && urlObj.pathname === "/api/messages/send") {
      const payload = await readJsonBody(req);
      const body = String(payload.body || "").trim();
      if (!body) return sendJson(res, 400, { error: "empty body" });

      if (MATRIX_URL && MATRIX_TOKEN && payload.threadId) {
        await proxyMatrixSend(payload.threadId, body).catch(() => false);
      }

      const { thread, msg } = upsertThread({
        threadId: payload.threadId,
        sender: payload.recipient,
        phone: payload.recipient,
        transport: "rcs",
        body,
        outgoing: true,
      });
      broadcastEvent({
        type: "message.status",
        threadId: thread.id,
        messageId: msg.id,
        delivery: "delivered",
      });
      return sendJson(res, 200, { ok: true, threadId: thread.id, message: msg });
    }

    if (req.method === "POST" && urlObj.pathname.startsWith("/api/threads/") && urlObj.pathname.endsWith("/read")) {
      const idPart = decodeURIComponent(urlObj.pathname.slice("/api/threads/".length, -"/read".length));
      const thread = state.threads.find((t) => t.id === idPart);
      if (thread) {
        thread.unreadCount = 0;
        saveState();
      }
      return sendJson(res, 200, { ok: true });
    }

    if (req.method === "POST" && urlObj.pathname === "/webhook/incoming") {
      const payload = await readJsonBody(req);
      const body = String(payload.body || "").trim();
      if (!body) return sendJson(res, 400, { error: "empty body" });
      const { thread } = upsertThread({
        threadId: payload.threadId,
        sender: String(payload.sender || "").trim(),
        phone: String(payload.phone || "").trim(),
        transport: String(payload.transport || "rcs"),
        body,
        outgoing: false,
      });
      broadcastEvent({
        type: "message.received",
        threadId: thread.id,
        sender: thread.contactName,
        phone: thread.phoneNumber,
        body,
        transport: thread.transport,
      });
      return sendJson(res, 200, { ok: true, threadId: thread.id });
    }

    return sendJson(res, 404, { error: "not found" });
  } catch (err) {
    return sendJson(res, 500, { error: err.message });
  }
});

server.on("upgrade", (req, socket) => {
  const urlObj = new URL(req.url || "/", `http://${req.headers.host || "localhost"}`);
  if (urlObj.pathname !== "/ws/events") {
    socket.write("HTTP/1.1 404 Not Found\r\n\r\n");
    socket.destroy();
    return;
  }
  if (!isAuthorized(req, urlObj)) {
    socket.write("HTTP/1.1 401 Unauthorized\r\n\r\n");
    socket.destroy();
    return;
  }
  const key = req.headers["sec-websocket-key"];
  if (!key) {
    socket.destroy();
    return;
  }
  const accept = crypto
    .createHash("sha1")
    .update(`${key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11`)
    .digest("base64");
  socket.write(
    [
      "HTTP/1.1 101 Switching Protocols",
      "Upgrade: websocket",
      "Connection: Upgrade",
      `Sec-WebSocket-Accept: ${accept}`,
      "",
      "",
    ].join("\r\n")
  );
  wsClients.add(socket);

  socket.write(
    encodeWsFrame(
      0x1,
      Buffer.from(
        JSON.stringify({
          type: "bridge.status",
          connected: true,
          phoneName: "Home Linux Server",
          detail: MATRIX_URL ? "Matrix / mautrix-gmessages active" : "Google Messages Tailscale bridge ready",
        }),
        "utf8"
      )
    )
  );

  socket.on("data", (buf) => {
    if (buf.length >= 2) {
      const opcode = buf[0] & 0x0f;
      if (opcode === 0x8) {
        wsClients.delete(socket);
        socket.end();
      } else if (opcode === 0x9) {
        socket.write(encodeWsFrame(0xA, Buffer.alloc(0)));
      }
    }
  });
  socket.on("close", () => wsClients.delete(socket));
  socket.on("error", () => wsClients.delete(socket));
});

server.listen(PORT, HOST, () => {
  console.log(`[gmessages-bridge] listening on http://${HOST}:${PORT} (state: ${STATE_PATH})`);
});
