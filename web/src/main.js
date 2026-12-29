import { DiscordSDK } from "@discord/embedded-app-sdk";

const els = {
  status: document.getElementById("status-pill"),
  btnTeal: document.getElementById("btn-teal"),
  btnLogout: document.getElementById("btn-logout"),
  tealBar: document.getElementById("teal-bar"),
  tealForm: document.getElementById("teal-form"),
  tealHandle: document.getElementById("teal-handle"),
  tealCancel: document.getElementById("teal-cancel"),
  error: document.getElementById("error-banner"),
  landingCard: document.getElementById("landing-card"),
  btnDiscordLogin: document.getElementById("btn-discord-login"),
  landingNote: document.getElementById("landing-note"),
  mainGrid: document.getElementById("main-grid"),
  nowPlaying: document.getElementById("now-playing-body"),
  pipProgress: document.getElementById("pip-progress-fill"),
  pipNext: document.getElementById("pip-next"),
  btnJoin: document.getElementById("btn-join"),
  btnPause: document.getElementById("btn-pause"),
  btnSkip: document.getElementById("btn-skip"),
  btnShuffle: document.getElementById("btn-shuffle"),
  searchForm: document.getElementById("search-form"),
  searchInput: document.getElementById("search-input"),
  searchFilters: document.getElementById("search-filters"),
  searchResults: document.getElementById("search-results"),
  queueCount: document.getElementById("queue-count"),
  queueList: document.getElementById("queue-list"),
};

let state = {
  guildId: null,
  channelId: null,
  paused: false,
  user: null,
  isDragging: false,
  lastQueue: null,
  lastSearch: null,
  lastQuery: "",
  searchFilter: "all",
  sdk: null,
  sessionToken: null,
  teal: null,
  ws: null,
};

function showError(msg) {
  if (!msg) {
    els.error.classList.add("hidden");
    els.error.textContent = "";
    return;
  }
  els.error.textContent = msg;
  els.error.classList.remove("hidden");
}

function fmtDuration(secs) {
  if (secs == null) return "";
  const m = Math.floor(secs / 60);
  const s = Math.floor(secs % 60);
  return `${m}:${String(s).padStart(2, "0")}`;
}

function coverUrl(coverId) {
  const base = `/api/cover/${encodeURIComponent(coverId)}`;
  return state.sessionToken
    ? `${base}?token=${encodeURIComponent(state.sessionToken)}`
    : base;
}

function makeThumb(coverId, alt) {
  if (coverId) {
    const img = document.createElement("img");
    img.className = "thumb";
    img.src = coverUrl(coverId);
    img.alt = alt || "";
    img.loading = "lazy";
    return img;
  }
  const fallback = document.createElement("div");
  fallback.className = "thumb";
  fallback.textContent = "♪";
  return fallback;
}

function scoreMatch(text, query) {
  const name = (text || "").toLowerCase();
  if (!name || !query) return 0;
  if (name === query) return 100;
  if (name.startsWith(query)) return 75;
  if (name.split(/[\s\-_(/]+/).some((w) => w.startsWith(query))) return 55;
  if (name.includes(query)) return 35;
  return 10;
}

async function api(path, options = {}) {
  const headers = { "Content-Type": "application/json", ...options.headers };
  if (state.sessionToken) {
    headers.Authorization = `Bearer ${state.sessionToken}`;
  }
  const res = await fetch(path, {
    ...options,
    headers,
  });
  const data = await res.json().catch(() => ({}));
  if (!res.ok) {
    throw new Error(data.error || `Request failed (${res.status})`);
  }
  return data;
}

async function syncBrowserVoice(cfg) {
  const me = await api("/api/me");
  state.user = me.user;
  if (me.voice) {
    state.guildId = me.voice.guild_id;
    state.channelId = me.voice.channel_id;
    const vc = me.voice.channel_name ? `#${me.voice.channel_name}` : "VC";
    els.status.textContent = `Discord: ${me.user.username} (${vc})`;
  } else {
    state.guildId = cfg.dev_guild_id || me.guilds[0]?.id || null;
    state.channelId = null;
    els.status.textContent = `Discord: ${me.user.username} (Not in VC)`;
  }
  els.status.classList.add("ok");
  return me;
}

async function initSession() {
  const cfg = await api("/api/config");
  state.cfg = cfg;
  const params = new URLSearchParams(window.location.search);
  const inDiscord = params.has("frame_id");

  if (!inDiscord) {
    try {
      await syncBrowserVoice(cfg);
      els.btnLogout.classList.remove("hidden");
      els.landingCard.classList.add("hidden");
      els.mainGrid.classList.remove("hidden");
      await refreshTealStatus();
      return true;
    } catch {
      els.mainGrid.classList.add("hidden");
      els.landingCard.classList.remove("hidden");
      els.status.textContent = "Sign in required";
      if (!cfg.discord_oauth_enabled) {
        els.btnDiscordLogin.classList.add("hidden");
        els.landingNote.textContent =
          "Browser sign-in is disabled (DISCORD_OAUTH_SECRET is not set). Open navi-rs from a Discord Activity.";
        els.landingNote.classList.remove("hidden");
      }
      return false;
    }
  }

  if (!cfg.client_id) {
    throw new Error("Bot is still connecting to Discord; refresh in a moment.");
  }

  const sdk = new DiscordSDK(cfg.client_id);
  state.sdk = sdk;
  await sdk.ready();
  state.guildId = sdk.guildId || cfg.dev_guild_id;
  state.channelId = sdk.channelId || null;

  const { code } = await sdk.commands.authorize({
    client_id: cfg.client_id,
    response_type: "code",
    state: "",
    prompt: "none",
    scope: ["identify"],
  });

  const { access_token, session_token } = await api("/api/token", {
    method: "POST",
    body: JSON.stringify({ code }),
  });
  state.sessionToken = session_token;

  const auth = await sdk.commands.authenticate({ access_token });
  state.user = auth.user;
  els.status.textContent = `Discord: ${auth.user.username}`;
  els.status.classList.add("ok");
  els.landingCard.classList.add("hidden");
  els.mainGrid.classList.remove("hidden");
  await refreshTealStatus();
  return true;
}

async function refreshTealStatus() {
  if (!state.user) return;
  try {
    const t = await api(`/api/teal/status?user_id=${encodeURIComponent(state.user.id)}`);
    state.teal = t;
    if (!t.configured) {
      els.btnTeal.classList.add("hidden");
      return;
    }
    els.btnTeal.classList.remove("hidden");
    if (t.linked) {
      els.btnTeal.textContent = t.enabled ? "teal.fm: On" : "teal.fm: Paused";
      els.btnTeal.classList.toggle("active", t.enabled);
      els.btnTeal.title = `Linked (${t.did}) — click to ${t.enabled ? "pause" : "resume"} scrobbling`;
    } else {
      els.btnTeal.textContent = "Link teal.fm";
      els.btnTeal.classList.remove("active");
      els.btnTeal.title = "Link your Bluesky / ATProto account";
    }
  } catch {
    // non-fatal
  }
}

function renderQueue(q) {
  state.lastQueue = q;
  state.paused = q.paused;

  const hasCurrent = Boolean(q.current);
  els.btnJoin.classList.toggle("hidden", q.connected || !state.channelId);
  els.btnPause.disabled = !hasCurrent;
  els.btnSkip.disabled = !hasCurrent;
  els.btnShuffle.disabled = q.upcoming.length < 2;
  els.btnPause.textContent = q.paused ? "Resume" : "Pause";

  if (q.current?.song?.duration) {
    const pct = Math.min(100, (q.current.position_secs / q.current.song.duration) * 100);
    els.pipProgress.style.width = `${pct.toFixed(1)}%`;
  } else {
    els.pipProgress.style.width = "0%";
  }
  els.pipNext.textContent =
    q.upcoming.length > 0
      ? `Up next: ${q.upcoming[0].title}${q.upcoming[0].artist ? ` — ${q.upcoming[0].artist}` : ""}`
      : hasCurrent
        ? "End of queue"
        : "";

  if (!q.connected) {
    els.nowPlaying.className = "empty";
    els.nowPlaying.textContent = "Bot is not in a voice channel. Use /join or /play in Discord.";
  } else if (!q.current) {
    els.nowPlaying.className = "empty";
    els.nowPlaying.textContent = "Connected to voice — nothing playing.";
  } else {
    const { song, position_secs } = q.current;
    els.nowPlaying.className = "np-row";
    els.nowPlaying.innerHTML = "";

    if (song.coverArt) {
      const img = document.createElement("img");
      img.className = "cover";
      img.src = coverUrl(song.coverArt);
      img.alt = song.title;
      els.nowPlaying.appendChild(img);
    }

    const info = document.createElement("div");
    info.className = "item-meta";
    const title = document.createElement("div");
    title.className = "np-title";
    title.textContent = song.title;
    const sub = document.createElement("div");
    sub.className = "np-sub";
    const parts = [song.artist, song.album].filter(Boolean).join(" — ");
    const time = song.duration
      ? `${fmtDuration(position_secs)} / ${fmtDuration(song.duration)}`
      : fmtDuration(position_secs);
    sub.textContent = [parts, time].filter(Boolean).join(" • ");
    info.append(title, sub);
    els.nowPlaying.appendChild(info);
  }

  els.queueCount.textContent = `${q.upcoming.length} upcoming`;
  els.queueList.innerHTML = "";
  if (q.upcoming.length === 0) {
    const li = document.createElement("li");
    li.className = "empty";
    li.textContent = "Queue is empty.";
    els.queueList.appendChild(li);
    return;
  }

  q.upcoming.forEach((song, idx) => {
    const pos = idx + 1;
    const li = document.createElement("li");
    li.className = "item-row queue-item";
    li.draggable = true;
    li.dataset.pos = String(pos);

    const left = document.createElement("div");
    left.className = "queue-left";

    const handle = document.createElement("span");
    handle.className = "drag-handle";
    handle.textContent = "⋮⋮";
    handle.title = "Drag to reorder";

    const meta = document.createElement("div");
    meta.className = "item-meta";
    const title = document.createElement("div");
    title.className = "item-title";
    title.textContent = `${pos}. ${song.title}`;
    const sub = document.createElement("div");
    sub.className = "item-sub";
    sub.textContent = [song.artist, fmtDuration(song.duration)].filter(Boolean).join(" • ");
    meta.append(title, sub);
    left.append(handle, makeThumb(song.coverArt, song.title), meta);

    const btn = document.createElement("button");
    btn.className = "danger";
    btn.textContent = "Remove";
    btn.onclick = () => queueAction("/api/queue/remove", { position: pos });

    li.addEventListener("dragstart", (e) => {
      state.isDragging = true;
      li.classList.add("dragging");
      e.dataTransfer.effectAllowed = "move";
      e.dataTransfer.setData("text/plain", String(pos));
    });

    li.addEventListener("dragover", (e) => {
      e.preventDefault();
      e.dataTransfer.dropEffect = "move";
      li.classList.add("drag-over");
    });

    li.addEventListener("dragleave", () => {
      li.classList.remove("drag-over");
    });

    li.addEventListener("drop", (e) => {
      e.preventDefault();
      li.classList.remove("drag-over");
      const from = Number(e.dataTransfer.getData("text/plain"));
      const to = pos;
      state.isDragging = false;
      if (from && to && from !== to) {
        queueAction("/api/queue/move", { from, to });
      }
    });

    li.addEventListener("dragend", () => {
      state.isDragging = false;
      li.classList.remove("dragging");
      document.querySelectorAll(".queue-item.drag-over").forEach((el) => el.classList.remove("drag-over"));
    });

    li.append(left, btn);
    els.queueList.appendChild(li);
  });
}

function connectQueueWs() {
  if (!state.guildId) return;
  if (state.ws && (state.ws.readyState === WebSocket.OPEN || state.ws.readyState === WebSocket.CONNECTING)) {
    return;
  }
  const proto = window.location.protocol === "https:" ? "wss:" : "ws:";
  const tokenParam = state.sessionToken
    ? `&token=${encodeURIComponent(state.sessionToken)}`
    : "";
  const ws = new WebSocket(
    `${proto}//${window.location.host}/api/ws?guild_id=${encodeURIComponent(state.guildId)}${tokenParam}`,
  );
  state.ws = ws;

  ws.onmessage = (event) => {
    if (state.isDragging) return;
    try {
      const q = JSON.parse(event.data);
      renderQueue(q);
    } catch {
      // ignore malformed frames
    }
  };

  ws.onclose = () => {
    if (state.ws === ws) state.ws = null;
    setTimeout(connectQueueWs, 2000);
  };
}

function tickElapsed() {
  const q = state.lastQueue;
  if (!q || !q.current || q.paused || state.isDragging) return;
  const max = q.current.song.duration;
  if (max != null && q.current.position_secs >= max) return;
  q.current.position_secs += 1;
  const { song, position_secs } = q.current;
  if (song.duration) {
    const pct = Math.min(100, (position_secs / song.duration) * 100);
    els.pipProgress.style.width = `${pct.toFixed(1)}%`;
  }
  const sub = els.nowPlaying.querySelector(".np-sub");
  if (sub) {
    const parts = [song.artist, song.album].filter(Boolean).join(" — ");
    const time = song.duration
      ? `${fmtDuration(position_secs)} / ${fmtDuration(song.duration)}`
      : fmtDuration(position_secs);
    sub.textContent = [parts, time].filter(Boolean).join(" • ");
  }
}

async function queueAction(path, extra = {}) {
  if (!state.guildId) return;
  showError(null);
  try {
    const q = await api(path, {
      method: "POST",
      body: JSON.stringify({ guild_id: state.guildId, ...extra }),
    });
    renderQueue(q);
  } catch (err) {
    showError(err.message);
  }
}

function renderSearchResults(res, rawQuery) {
  state.lastSearch = res;
  state.lastQuery = rawQuery;
  els.searchResults.innerHTML = "";
  const q = rawQuery.trim().toLowerCase();

  let entries = [
    ...(res.playlist || []).map((item) => ({
      kind: "playlist",
      label: "Playlist",
      title: item.name,
      sub: [
        item.owner,
        item.songCount != null ? `${item.songCount} songs` : "",
        fmtDuration(item.duration),
      ]
        .filter(Boolean)
        .join(" • "),
      cover: item.coverArt,
      score: scoreMatch(item.name, q) * 10 + 4,
      id: item.id,
    })),
    ...(res.artist || []).map((item) => ({
      kind: "artist",
      label: "Artist",
      title: item.name,
      sub: `${item.albumCount ?? 0} albums`,
      cover: item.coverArt,
      score: scoreMatch(item.name, q) * 10 + 3,
      id: item.id,
    })),
    ...(res.album || []).map((item) => ({
      kind: "album",
      label: "Album",
      title: item.name,
      sub: [item.artist, item.year].filter(Boolean).join(" • "),
      cover: item.coverArt,
      score: scoreMatch(item.name, q) * 10 + 2,
      id: item.id,
    })),
    ...(res.song || []).map((item) => ({
      kind: "song",
      label: "Song",
      title: item.title,
      sub: [item.artist, item.album, fmtDuration(item.duration)].filter(Boolean).join(" • "),
      cover: item.coverArt,
      score: scoreMatch(item.title, q) * 10 + 1,
      id: item.id,
    })),
  ];

  if (state.searchFilter !== "all") {
    entries = entries.filter((e) => e.kind === state.searchFilter);
  }

  entries.sort((a, b) => b.score - a.score);

  if (entries.length === 0) {
    const p = document.createElement("p");
    p.className = "empty";
    p.textContent = "No matches found.";
    els.searchResults.appendChild(p);
    return;
  }

  for (const entry of entries) {
    const row = document.createElement("div");
    row.className = "item-row";

    const left = document.createElement("div");
    left.className = "item-left";

    const meta = document.createElement("div");
    meta.className = "item-meta";

    const title = document.createElement("div");
    title.className = "item-title";
    const badge = document.createElement("span");
    badge.className = "kind-badge";
    badge.textContent = entry.label;
    title.append(badge, document.createTextNode(entry.title));

    const sub = document.createElement("div");
    sub.className = "item-sub";
    sub.textContent = entry.sub;
    meta.append(title, sub);
    left.append(makeThumb(entry.cover, entry.title), meta);

    const actions = document.createElement("div");
    actions.className = "queue-actions";

    const btnNext = document.createElement("button");
    btnNext.className = "secondary";
    btnNext.textContent = "Queue ▲";
    btnNext.title = "Play next";
    btnNext.onclick = () =>
      queueAction("/api/queue/enqueue", { kind: entry.kind, id: entry.id, next: true });

    const btnEnd = document.createElement("button");
    btnEnd.className = "secondary";
    btnEnd.textContent = "Queue ▼";
    btnEnd.title = "Add to end of queue";
    btnEnd.onclick = () =>
      queueAction("/api/queue/enqueue", { kind: entry.kind, id: entry.id, next: false });

    actions.append(btnNext, btnEnd);
    row.append(left, actions);
    els.searchResults.appendChild(row);
  }
}

let searchTimer = null;
let searchAbort = null;

async function runSearch(raw) {
  const q = raw.trim();
  if (searchAbort) searchAbort.abort();
  if (!q) {
    if (state.searchFilter === "playlist") {
      await loadPlaylists();
      return;
    }
    state.lastSearch = null;
    state.lastQuery = "";
    els.searchResults.innerHTML = '<p class="empty">Type to search your Navidrome library.</p>';
    return;
  }
  searchAbort = new AbortController();
  showError(null);
  try {
    const res = await api(`/api/search?q=${encodeURIComponent(q)}`, {
      signal: searchAbort.signal,
    });
    renderSearchResults(res, q);
  } catch (err) {
    if (err.name !== "AbortError") showError(err.message);
  }
}

async function loadPlaylists() {
  if (searchAbort) searchAbort.abort();
  searchAbort = new AbortController();
  showError(null);
  try {
    const playlists = await api("/api/playlists", {
      signal: searchAbort.signal,
    });
    renderSearchResults({ playlist: playlists }, "");
  } catch (err) {
    if (err.name !== "AbortError") showError(err.message);
  }
}

els.searchForm.addEventListener("submit", (e) => {
  e.preventDefault();
  clearTimeout(searchTimer);
  runSearch(els.searchInput.value);
});

els.searchInput.addEventListener("input", () => {
  clearTimeout(searchTimer);
  searchTimer = setTimeout(() => runSearch(els.searchInput.value), 250);
});

els.searchFilters.addEventListener("click", (e) => {
  const pill = e.target.closest(".filter-pill");
  if (!pill) return;
  state.searchFilter = pill.dataset.filter;
  els.searchFilters.querySelectorAll(".filter-pill").forEach((el) => {
    el.classList.toggle("active", el === pill);
  });
  const q = els.searchInput.value.trim();
  if (!q && state.searchFilter === "playlist") {
    loadPlaylists();
  } else if (!q) {
    state.lastSearch = null;
    state.lastQuery = "";
    els.searchResults.innerHTML = '<p class="empty">Type to search your Navidrome library.</p>';
  } else if (state.lastSearch) {
    renderSearchResults(state.lastSearch, state.lastQuery);
  }
});

els.btnJoin.addEventListener("click", () => {
  if (state.channelId) queueAction("/api/queue/join", { channel_id: state.channelId });
});
els.btnTeal.addEventListener("click", async () => {
  if (!state.user || !state.teal) return;
  showError(null);
  if (state.teal.linked) {
    try {
      await api("/api/teal/toggle", {
        method: "POST",
        body: JSON.stringify({ user_id: state.user.id, enabled: !state.teal.enabled }),
      });
      await refreshTealStatus();
    } catch (err) {
      showError(err.message);
    }
    return;
  }
  els.tealBar.classList.toggle("hidden");
  if (!els.tealBar.classList.contains("hidden")) {
    els.tealHandle.focus();
  }
});

els.tealCancel.addEventListener("click", () => {
  els.tealBar.classList.add("hidden");
});

els.tealForm.addEventListener("submit", async (e) => {
  e.preventDefault();
  const handle = els.tealHandle.value.trim();
  if (!handle || !state.user) return;
  showError(null);
  try {
    const { url } = await api("/api/teal/link", {
      method: "POST",
      body: JSON.stringify({ user_id: state.user.id, handle }),
    });
    els.tealBar.classList.add("hidden");
    if (state.sdk) {
      await state.sdk.commands.openExternalLink({ url });
    } else {
      window.open(url, "_blank", "noopener");
    }
  } catch (err) {
    showError(err.message);
  }
});
els.btnPause.addEventListener("click", () =>
  queueAction(state.paused ? "/api/queue/resume" : "/api/queue/pause"),
);
els.btnSkip.addEventListener("click", () => queueAction("/api/queue/skip"));
els.btnShuffle.addEventListener("click", () => queueAction("/api/queue/shuffle"));

els.btnLogout.addEventListener("click", async () => {
  await fetch("/auth/logout", { method: "POST" }).catch(() => {});
  window.location.reload();
});

async function refreshActiveSession() {
  if (!state.sdk && state.user && state.cfg) {
    await syncBrowserVoice(state.cfg).catch(() => {});
  }
  connectQueueWs();
  refreshTealStatus();
}

(async () => {
  try {
    const authenticated = await initSession();
    if (!authenticated) return;
    connectQueueWs();
    setInterval(tickElapsed, 1000);
    document.addEventListener("visibilitychange", () => {
      if (!document.hidden) refreshActiveSession();
    });
    window.addEventListener("focus", refreshActiveSession);
  } catch (err) {
    showError(err.message);
    els.status.textContent = "Error";
  }
})();
