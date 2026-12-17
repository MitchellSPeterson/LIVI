(function () {
  const WS_URL = "ws://127.0.0.1:18471/ws/ytm";
  const PENDING_KEY = "gx470_ytm_pending_play";
  let ws = null;
  let backoffMs = 1000;
  let lastSearchQuery = "";
  let playerBarObserved = false;

  function cleanText(el) {
    return el && el.textContent ? el.textContent.trim() : "";
  }

  function upgradeArtworkUrl(raw, size) {
    const trimmed = String(raw || "").trim();
    if (!trimmed) return "";
    const sz = Math.max(64, Math.min(1080, Number(size) || 544));
    if (trimmed.includes("googleusercontent.com")) {
      const wIdx = trimmed.indexOf("=w");
      if (wIdx !== -1) return `${trimmed.slice(0, wIdx)}=w${sz}-h${sz}-l90-rj`;
      const sIdx = trimmed.indexOf("=s");
      if (sIdx !== -1) return `${trimmed.slice(0, sIdx)}=s${sz}-c-l90-rj`;
      return `${trimmed}=w${sz}-h${sz}-l90-rj`;
    }
    if (trimmed.includes("i.ytimg.com/vi/")) {
      const qIdx = trimmed.indexOf("?");
      return qIdx !== -1 ? trimmed.slice(0, qIdx) : trimmed;
    }
    return trimmed;
  }

  function parseVideoIdFromHref(href) {
    if (!href) return "";
    try {
      const u = new URL(href, "https://music.youtube.com");
      return u.searchParams.get("v") || "";
    } catch (_err) {
      const m = String(href).match(/[?&]v=([^&]+)/);
      return m ? m[1] : "";
    }
  }

  function parseClockSeconds(str) {
    const parts = String(str || "").trim().split(":").map(Number);
    if (parts.some(Number.isNaN)) return 0;
    if (parts.length === 2) return parts[0] * 60 + parts[1];
    if (parts.length === 3) return parts[0] * 3600 + parts[1] * 60 + parts[2];
    return 0;
  }

  function formatSeconds(sec) {
    const s = Math.max(0, Math.floor(sec));
    const m = Math.floor(s / 60);
    const r = s % 60;
    return `${m}:${r < 10 ? "0" : ""}${r}`;
  }

  function queryLikeButton(scope) {
    if (!scope) return null;
    return (
      scope.querySelector("ytmusic-like-button-renderer #button-shape-like button") ||
      scope.querySelector("#like-button-renderer #button-shape-like button") ||
      scope.querySelector("ytmusic-like-button-renderer tp-yt-paper-icon-button.like") ||
      scope.querySelector("ytmusic-like-button-renderer button")
    );
  }

  function readLikedState(bar) {
    if (!bar) return false;
    const renderer = bar.querySelector("ytmusic-like-button-renderer, #like-button-renderer");
    const likeStatus = (renderer?.getAttribute("like-status") || "").toUpperCase();
    if (likeStatus === "LIKE") return true;
    const btn = queryLikeButton(bar);
    return btn?.getAttribute("aria-pressed") === "true";
  }

  function readShuffleState(bar) {
    if (!bar) return false;
    const btn =
      bar.querySelector("tp-yt-paper-icon-button.shuffle") ||
      bar.querySelector(".shuffle");
    return btn?.getAttribute("aria-pressed") === "true";
  }

  function readRepeatMode(bar) {
    if (!bar) return "off";
    const attr = (bar.getAttribute("repeat-mode") || bar.getAttribute("repeat-mode_") || "").toUpperCase();
    if (attr === "ONE") return "one";
    if (attr === "ALL") return "all";
    const btn =
      bar.querySelector("tp-yt-paper-icon-button.repeat") ||
      bar.querySelector(".repeat");
    const label = (btn?.getAttribute("aria-label") || btn?.getAttribute("title") || "").toLowerCase();
    if (label.includes("one")) return "one";
    if (label.includes("all") || label.includes("turn off repeat")) return "all";
    return "off";
  }

  function readCurrentVideoId(bar) {
    const locVid = new URLSearchParams(window.location.search).get("v");
    if (locVid) return locVid;
    const titleHref =
      bar?.querySelector("a.ytp-title-link[href*='v='], a[href*='watch?v=']")?.getAttribute("href") ||
      document.querySelector("a.ytp-title-link[href*='v=']")?.getAttribute("href") ||
      "";
    return parseVideoIdFromHref(titleHref);
  }

  function readNowPlaying() {
    const bar = document.querySelector("ytmusic-player-bar");
    const video = document.querySelector("video");
    const videoId = readCurrentVideoId(bar);
    const title = cleanText(bar?.querySelector(".title.style-scope.ytmusic-player-bar"));
    const byline = cleanText(bar?.querySelector(".byline.style-scope.ytmusic-player-bar"));
    const parts = byline.split("•").map((s) => s.trim()).filter(Boolean);
    const artist = parts[0] || "";
    const album = parts[1] && !/^\d{4}$/.test(parts[1]) ? parts[1] : "";
    const rawImg =
      bar?.querySelector("img.image")?.getAttribute("src") ||
      bar?.querySelector("ytmusic-thumbnail-renderer img")?.getAttribute("src") ||
      "";
    const artworkUrl = upgradeArtworkUrl(rawImg, 544);
    const ppBtn = bar?.querySelector("#play-pause-button");
    const aria = (ppBtn?.getAttribute("aria-label") || ppBtn?.getAttribute("title") || "").toLowerCase();
    const playing = video ? !video.paused : aria.includes("pause");

    let elapsedSec = video && Number.isFinite(video.currentTime) ? Math.floor(video.currentTime) : 0;
    let durationSec = video && Number.isFinite(video.duration) && video.duration > 0 ? Math.floor(video.duration) : 0;
    if (durationSec === 0) {
      const timeInfo = cleanText(bar?.querySelector(".time-info"));
      const [eStr, dStr] = timeInfo.split("/").map((s) => s.trim());
      if (eStr) elapsedSec = parseClockSeconds(eStr);
      if (dStr) durationSec = parseClockSeconds(dStr);
    }

    const playlist = cleanText(document.querySelector("ytmusic-player-page .queue-title, ytmusic-player-queue #queue-header-title"));

    return {
      videoId,
      title: title || "YouTube Music",
      artist: artist || "Connected",
      album,
      playlist,
      artworkUrl,
      playing,
      elapsedSec,
      durationSec,
      liked: readLikedState(bar),
      shuffle: readShuffleState(bar),
      repeatMode: readRepeatMode(bar),
    };
  }

  function readQueue() {
    const items = [];
    let activeQueueIndex = 0;
    document.querySelectorAll("ytmusic-player-queue-item").forEach((row, idx) => {
      const title = cleanText(row.querySelector(".song-title"));
      const bylineRaw = cleanText(row.querySelector(".byline"));
      const byParts = bylineRaw.split("•").map((s) => s.trim()).filter(Boolean);
      const artist = byParts[0] || bylineRaw || "YouTube Music";
      const album = byParts[1] && !/^\d{4}$/.test(byParts[1]) ? byParts[1] : "";
      const duration = cleanText(row.querySelector(".duration"));
      const href = row.querySelector("a[href*='watch?v=']")?.getAttribute("href") || "";
      const vid = parseVideoIdFromHref(href) || `q-${idx}`;
      const rawThumb = row.querySelector("img")?.getAttribute("src") || "";
      const artworkUrl = upgradeArtworkUrl(rawThumb, 256);
      const liked = Boolean(queryLikeButton(row)?.getAttribute("aria-pressed") === "true");
      const selected = row.hasAttribute("selected") || row.getAttribute("play-button-state") === "playing";
      if (selected) activeQueueIndex = idx;
      if (title) {
        items.push({
          id: vid,
          title,
          artist,
          album,
          duration: duration || "0:00",
          durationSec: parseClockSeconds(duration),
          artworkUrl,
          liked,
        });
      }
    });
    return { items, activeQueueIndex };
  }

  function readPlaylists() {
    const out = [];
    const seen = new Set();
    document.querySelectorAll("ytmusic-two-row-item-renderer, ytmusic-responsive-list-item-renderer").forEach((card) => {
      if (out.length >= 12) return;
      const link = card.querySelector("a[href*='list=']");
      const href = link?.getAttribute("href") || "";
      const m = href.match(/list=([^&]+)/);
      if (!m || seen.has(m[1])) return;
      seen.add(m[1]);
      const rawId = m[1];
      const browseId = rawId.startsWith("VL") ? rawId : `VL${rawId}`;
      const title = cleanText(card.querySelector(".title"));
      const subtitle = cleanText(card.querySelector(".subtitle")) || "YouTube Music";
      const rawThumb = card.querySelector("img")?.getAttribute("src") || "";
      const artworkUrl = upgradeArtworkUrl(rawThumb, 256);
      if (title) {
        out.push({ id: rawId, browseId, title, subtitle, trackCount: 0, artworkUrl });
      }
    });
    return out;
  }

  function readSearchResults() {
    const results = [];
    document.querySelectorAll("ytmusic-shelf-renderer ytmusic-responsive-list-item-renderer").forEach((row, idx) => {
      if (results.length >= 16) return;
      const title = cleanText(row.querySelector(".title"));
      const bylineRaw = cleanText(row.querySelector(".secondary-flex-columns"));
      const byParts = bylineRaw.split("•").map((s) => s.trim()).filter(Boolean);
      const filtered = byParts.filter((p, i) => !(i === 0 && /^(song|video|episode)$/i.test(p)) && !/\b(plays|views)\b/i.test(p));
      let duration = "0:00";
      let durationSec = 0;
      const textParts = [];
      for (const tok of filtered) {
        const sec = parseClockSeconds(tok);
        if (sec > 0 && durationSec === 0) {
          duration = tok;
          durationSec = sec;
        } else {
          textParts.push(tok);
        }
      }
      const artist = textParts[0] || "YouTube Music";
      const album = textParts[1] || "";
      const href = row.querySelector("a[href*='watch?v=']")?.getAttribute("href") || "";
      const vid = parseVideoIdFromHref(href) || `sr-${idx}`;
      const rawThumb = row.querySelector("img")?.getAttribute("src") || "";
      const artworkUrl = upgradeArtworkUrl(rawThumb, 256);
      if (title) {
        results.push({
          id: vid,
          title,
          artist,
          album,
          duration,
          durationSec,
          artworkUrl,
          liked: false,
        });
      }
    });
    return results;
  }

  function readAuthState() {
    const signInEl =
      document.querySelector("ytmusic-nav-bar a.sign-in-link") ||
      document.querySelector("a.sign-in-link") ||
      document.querySelector("ytmusic-nav-bar a[href*='ServiceLogin']") ||
      document.querySelector("ytmusic-nav-bar tp-yt-paper-button[aria-label*='Sign in']");
    const avatarBtn =
      document.querySelector("ytmusic-settings-button button") ||
      document.querySelector("button#avatar-btn") ||
      document.querySelector("ytmusic-nav-bar ytmusic-settings-button");
    const avatarImg =
      document.querySelector("ytmusic-settings-button img#img[src]") ||
      document.querySelector("button#avatar-btn img[src]") ||
      document.querySelector("ytmusic-nav-bar yt-img-shadow.ytmusic-settings-button img[src]");

    const signedIn = Boolean(avatarImg) && !Boolean(signInEl);
    let accountName = "";
    if (signedIn) {
      const candidates = [
        avatarImg?.getAttribute("alt"),
        avatarBtn?.getAttribute("aria-label"),
        avatarBtn?.getAttribute("title"),
      ];
      for (const raw of candidates) {
        const txt = String(raw || "").trim();
        if (
          txt &&
          !/^(avatar image|profile image|account|settings|menu)$/i.test(txt)
        ) {
          accountName = txt;
          break;
        }
      }
    }
    return { signedIn, accountName };
  }

  function emitState(kind) {
    if (!ws || ws.readyState !== WebSocket.OPEN) return;
    const nowPlaying = readNowPlaying();
    const { items, activeQueueIndex } = readQueue();
    const { signedIn, accountName } = readAuthState();
    const payload = {
      type: kind,
      nowPlaying,
      playlists: readPlaylists(),
      queue: items,
      activeQueueIndex,
      signedIn,
      accountName,
    };
    if (lastSearchQuery) {
      payload.searchResults = readSearchResults();
    }
    ws.send(JSON.stringify(payload));
  }

  function storePendingPlay(kind, id) {
    try {
      sessionStorage.setItem(PENDING_KEY, JSON.stringify({ kind, id, ts: Date.now() }));
    } catch (_err) {}
  }

  function consumePendingAutoplay() {
    let pending = null;
    try {
      const raw = sessionStorage.getItem(PENDING_KEY);
      if (!raw) return;
      pending = JSON.parse(raw);
    } catch (_err) {
      return;
    }
    if (!pending || Date.now() - Number(pending.ts || 0) > 15000) {
      try {
        sessionStorage.removeItem(PENDING_KEY);
      } catch (_err) {}
      return;
    }

    let attempts = 0;
    const timer = setInterval(() => {
      attempts += 1;
      if (pending.kind === "playlist") {
        const playBtn =
          document.querySelector("ytmusic-responsive-header-renderer ytmusic-play-button-renderer button") ||
          document.querySelector("ytmusic-detail-header-renderer ytmusic-play-button-renderer button") ||
          document.querySelector("ytmusic-shelf-renderer ytmusic-play-button-renderer");
        if (playBtn) {
          playBtn.click();
          try {
            sessionStorage.removeItem(PENDING_KEY);
          } catch (_err) {}
          clearInterval(timer);
          setTimeout(() => emitState("stateSync"), 450);
          return;
        }
      } else if (pending.kind === "watch") {
        const video = document.querySelector("video");
        if (video) {
          if (video.paused) {
            video.play().catch(() => {});
          }
          try {
            sessionStorage.removeItem(PENDING_KEY);
          } catch (_err) {}
          clearInterval(timer);
          setTimeout(() => emitState("stateSync"), 450);
          return;
        }
      }
      if (attempts >= 10) {
        try {
          sessionStorage.removeItem(PENDING_KEY);
        } catch (_err) {}
        clearInterval(timer);
      }
    }, 500);
  }

  function handleCommand(cmd) {
    if (!cmd || !cmd.type) return;
    const bar = document.querySelector("ytmusic-player-bar");
    const video = document.querySelector("video");
    switch (cmd.type) {
      case "playPause":
        bar?.querySelector("#play-pause-button")?.click();
        setTimeout(() => emitState("playbackTick"), 150);
        break;
      case "setPlaying": {
        const cur = readNowPlaying().playing;
        if (Boolean(cmd.playing) !== cur) {
          bar?.querySelector("#play-pause-button")?.click();
          setTimeout(() => emitState("playbackTick"), 150);
        }
        break;
      }
      case "next":
        bar?.querySelector(".next-button")?.click();
        setTimeout(() => emitState("stateSync"), 300);
        break;
      case "prev":
        bar?.querySelector(".previous-button")?.click();
        setTimeout(() => emitState("stateSync"), 300);
        break;
      case "seek":
        if (video && Number.isFinite(video.duration) && video.duration > 0) {
          video.currentTime = Math.max(0, Math.min(1, Number(cmd.fraction || 0))) * video.duration;
          emitState("playbackTick");
        }
        break;
      case "toggleShuffle":
        (bar?.querySelector("tp-yt-paper-icon-button.shuffle") || bar?.querySelector(".shuffle"))?.click();
        setTimeout(() => emitState("stateSync"), 200);
        break;
      case "setShuffle": {
        const cur = readShuffleState(bar);
        if (Boolean(cmd.enabled) !== cur) {
          (bar?.querySelector("tp-yt-paper-icon-button.shuffle") || bar?.querySelector(".shuffle"))?.click();
          setTimeout(() => emitState("stateSync"), 200);
        }
        break;
      }
      case "cycleRepeat":
        (bar?.querySelector("tp-yt-paper-icon-button.repeat") || bar?.querySelector(".repeat"))?.click();
        setTimeout(() => emitState("stateSync"), 200);
        break;
      case "toggleLike":
        queryLikeButton(bar)?.click();
        setTimeout(() => emitState("stateSync"), 250);
        break;
      case "playQueueIndex": {
        const rows = document.querySelectorAll("ytmusic-player-queue-item");
        const row = rows[Number(cmd.index || 0)];
        row?.querySelector("ytmusic-play-button-renderer")?.click();
        setTimeout(() => emitState("stateSync"), 300);
        break;
      }
      case "playPlaylist":
        if (cmd.id) {
          const listId = cmd.id === "liked-songs" ? "LM" : String(cmd.id).replace(/^VL/, "");
          if (/^(LM|PL|RD|OLAK|UU)/.test(listId)) {
            storePendingPlay("playlist", listId);
            window.location.href = `https://music.youtube.com/playlist?list=${encodeURIComponent(listId)}`;
          }
        }
        break;
      case "playVideo": {
        const vid = String(cmd.videoId || "").trim();
        if (vid && !vid.startsWith("search-")) {
          storePendingPlay("watch", vid);
          window.location.href = `https://music.youtube.com/watch?v=${encodeURIComponent(vid)}&list=RDAMVM${encodeURIComponent(vid)}`;
        }
        break;
      }
      case "startRadio": {
        const vid = String(cmd.videoId || readCurrentVideoId(bar) || "").trim();
        if (vid && !vid.startsWith("search-")) {
          storePendingPlay("watch", vid);
          window.location.href = `https://music.youtube.com/watch?v=${encodeURIComponent(vid)}&list=RDAMVM${encodeURIComponent(vid)}`;
        }
        break;
      }
      case "search":
        if (cmd.query) {
          lastSearchQuery = cmd.query;
          const input = document.querySelector("ytmusic-search-box input");
          if (input) {
            input.value = cmd.query;
            input.dispatchEvent(new Event("input", { bubbles: true }));
            input.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", keyCode: 13, bubbles: true }));
            setTimeout(() => emitState("stateSync"), 900);
          } else {
            window.location.href = `https://music.youtube.com/search?q=${encodeURIComponent(cmd.query)}`;
          }
        }
        break;
      case "playTrack": {
        const rows = document.querySelectorAll("ytmusic-shelf-renderer ytmusic-responsive-list-item-renderer");
        for (const row of rows) {
          const href = row.querySelector("a[href*='watch?v=']")?.getAttribute("href") || "";
          const vid = parseVideoIdFromHref(href);
          if (href === cmd.id || vid === cmd.id) {
            row.querySelector("ytmusic-play-button-renderer")?.click();
            setTimeout(() => emitState("stateSync"), 400);
            break;
          }
        }
        break;
      }
      case "openSignIn": {
        const signInBtn =
          document.querySelector("ytmusic-nav-bar a.sign-in-link") ||
          document.querySelector("a.sign-in-link") ||
          document.querySelector("ytmusic-nav-bar a[href*='ServiceLogin']");
        if (signInBtn) {
          signInBtn.click();
        } else {
          window.location.href =
            "https://accounts.google.com/ServiceLogin?service=youtube&continue=https%3A%2F%2Fmusic.youtube.com%2F";
        }
        break;
      }
      case "signOut":
        window.location.href = "https://music.youtube.com/logout";
        break;
      case "requestSync":
        emitState("stateSync");
        break;
    }
  }

  function attachPlayerBarObserver() {
    if (playerBarObserved) return;
    const bar = document.querySelector("ytmusic-player-bar");
    if (!bar) return;
    playerBarObserved = true;
    const observer = new MutationObserver(() => emitState("playbackTick"));
    observer.observe(bar, {
      subtree: true,
      childList: true,
      characterData: true,
      attributes: true,
      attributeFilter: ["aria-pressed", "aria-label", "repeat-mode", "like-status"],
    });
  }

  function connect() {
    ws = new WebSocket(WS_URL);
    ws.onopen = function () {
      backoffMs = 1000;
      attachPlayerBarObserver();
      emitState("stateSync");
    };
    ws.onmessage = function (ev) {
      try {
        handleCommand(JSON.parse(ev.data));
      } catch (_err) {}
    };
    ws.onclose = function () {
      setTimeout(connect, backoffMs);
      backoffMs = Math.min(backoffMs * 2, 10000);
    };
    ws.onerror = function () {
      try {
        ws.close();
      } catch (_err) {}
    };
  }

  setInterval(() => {
    attachPlayerBarObserver();
    emitState("playbackTick");
  }, 1000);
  consumePendingAutoplay();
  connect();
})();
