/**
 * The glue: IndexedDB, fetch, DOM and timers around core.js.
 *
 * Everything the page shows comes from the state core.js returns, and every element is built with
 * createElement/textContent: the server sends a strict CSP (no inline script or style) and markup
 * parsing is never needed.
 */
import { applyFailure, applyLocal, applyResponse, emptyState, nextRequest, visible } from "./core.js";

const DB_NAME = "dulynoted";
const DB_STORE = "page";
const RECORD = "state";
const SYNC_EVERY_MS = 60000;
const CHANGE_DELAY_MS = 1500;
const DRAFT_SAVE_MS = 250;
const MAX_ROUNDS = 200;

const statusEl = document.getElementById("status");
const noticeEl = document.getElementById("notice");
const composerEl = document.getElementById("composer");
const draftEl = document.getElementById("new-note");
const filterOpenEl = document.getElementById("filter-open");
const filterAllEl = document.getElementById("filter-all");
const listEl = document.getElementById("notes");
const pairEl = document.getElementById("pair");
const pairCodeEl = document.getElementById("pair-code");
const unpairEl = document.getElementById("unpair");

let state = emptyState();
let draft = "";
let filter = "open";
let editingId = null;
let confirmingId = null;
let inflight = 0;
let busy = false;
let again = false;
let offline = false;
let needsPair = false;
let notice = "";
let db = null;
let storageBroken = false;
let saveTimer = null;
let syncTimer = null;
let intervalId = null;
// Unpairing bumps this so a sync already in flight cannot put notes back on screen.
let generation = 0;
const rendered = new Map();

/* ---------- ids, storage ---------- */

function newId() {
  if (globalThis.crypto?.randomUUID) return globalThis.crypto.randomUUID();
  const bytes = globalThis.crypto.getRandomValues(new Uint8Array(16));
  let out = "";
  for (const byte of bytes) out += byte.toString(16).padStart(2, "0");
  return out;
}

function markStorageBroken() {
  if (storageBroken) return;
  storageBroken = true;
  db = null;
  render();
}

function openDb() {
  if (!globalThis.indexedDB) return Promise.resolve(null);
  return new Promise((resolve) => {
    let request;
    try {
      request = globalThis.indexedDB.open(DB_NAME, 1);
    } catch {
      resolve(null);
      return;
    }
    request.onupgradeneeded = () => {
      const opened = request.result;
      if (!opened.objectStoreNames.contains(DB_STORE)) opened.createObjectStore(DB_STORE);
    };
    request.onsuccess = () => resolve(request.result);
    request.onerror = () => resolve(null);
    request.onblocked = () => resolve(null);
  });
}

function readRecord() {
  return new Promise((resolve, reject) => {
    let tx;
    try {
      tx = db.transaction(DB_STORE, "readonly");
    } catch (error) {
      reject(error);
      return;
    }
    const request = tx.objectStore(DB_STORE).get(RECORD);
    request.onsuccess = () => resolve(request.result ?? null);
    request.onerror = () => reject(request.error);
  });
}

function writeRecord(value) {
  return new Promise((resolve, reject) => {
    let tx;
    try {
      tx = db.transaction(DB_STORE, "readwrite");
    } catch (error) {
      reject(error);
      return;
    }
    tx.objectStore(DB_STORE).put(value, RECORD);
    tx.oncomplete = () => resolve();
    tx.onerror = () => reject(tx.error);
    tx.onabort = () => reject(tx.error);
  });
}

function clearRecord() {
  if (!db) return;
  try {
    const tx = db.transaction(DB_STORE, "readwrite");
    tx.objectStore(DB_STORE).delete(RECORD);
  } catch {
    // Nothing stored: nothing to clear.
  }
}

async function loadStored() {
  db = await openDb();
  if (!db) {
    markStorageBroken();
    return;
  }
  let record = null;
  try {
    record = await readRecord();
  } catch {
    markStorageBroken();
    return;
  }
  if (!record || typeof record !== "object") return;
  const core = record.core;
  if (core && typeof core === "object" && core.notes && typeof core.notes === "object" && Array.isArray(core.queue)) {
    state = {
      store: core.store ?? null,
      cursor: Number.isInteger(core.cursor) ? core.cursor : 0,
      device: core.device ?? null,
      notes: core.notes,
      queue: core.queue,
    };
  }
  if (typeof record.draft === "string") draft = record.draft;
  draftEl.value = draft;
}

function save() {
  if (saveTimer !== null) {
    clearTimeout(saveTimer);
    saveTimer = null;
  }
  if (!db) return;
  writeRecord({ core: state, draft }).catch(markStorageBroken);
}

/** Typing keeps the draft; this coalesces the notebook writes so dictation does not stutter. */
function saveDraftSoon() {
  if (saveTimer !== null || !db) return;
  saveTimer = setTimeout(() => {
    saveTimer = null;
    save();
  }, DRAFT_SAVE_MS);
}

/* ---------- network ---------- */

async function postJson(path, body) {
  let response;
  try {
    response = await fetch(path, {
      method: "POST",
      credentials: "same-origin",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(body),
    });
  } catch {
    return { kind: "offline" };
  }
  if (!response.ok) return { kind: "status", status: response.status };
  try {
    return { kind: "ok", body: await response.json() };
  } catch {
    return { kind: "offline" };
  }
}

function scheduleSync() {
  if (syncTimer !== null) clearTimeout(syncTimer);
  syncTimer = setTimeout(() => {
    syncTimer = null;
    syncNow();
  }, CHANGE_DELAY_MS);
}

async function syncNow() {
  if (busy) {
    again = true;
    return;
  }
  busy = true;
  const started = generation;
  try {
    for (let round = 0; round < MAX_ROUNDS; round += 1) {
      const request = nextRequest(state);
      inflight = request.sent;
      const result = await postJson("/api/sync", request.body);
      inflight = 0;
      if (started !== generation) break;
      if (result.kind === "offline") {
        offline = true;
        break;
      }
      if (result.kind === "status") {
        if (result.status === 401) {
          state = applyFailure(state, request.sent, "unauthorized").state;
          needsPair = true;
          save();
        } else if (result.status === 400 || result.status === 413) {
          state = applyFailure(state, request.sent, "rejected").state;
          notice = "The server refused a note, so it was dropped.";
          save();
        } else {
          offline = true;
        }
        break;
      }
      offline = false;
      state = applyResponse(state, request.sent, result.body);
      needsPair = false;
      save();
      if (result.body.more !== true) break;
    }
  } finally {
    busy = false;
    render();
    if (again) {
      again = false;
      scheduleSync();
    }
  }
}

/* ---------- actions ---------- */

function describe(error) {
  switch (error) {
    case "empty note":
      return "A note needs some text.";
    case "note too long":
      return "That note is too long (65536 bytes at most).";
    case "no such note":
      return "That note is gone.";
    case "duplicate id":
      return "That note already exists.";
    default:
      return "That did not work.";
  }
}

function commit(result) {
  if (result.error) {
    notice = describe(result.error);
    render();
    return false;
  }
  state = result.state;
  notice = "";
  save();
  scheduleSync();
  render();
  return true;
}

function toggleHandled(id) {
  const note = state.notes[id];
  if (!note) return;
  commit(applyLocal(state, { type: note.handled ? "unhandle" : "handle", id }, { nowMs: Date.now(), inflight }));
}

function removeNote(id) {
  commit(applyLocal(state, { type: "delete", id }, { nowMs: Date.now(), inflight }));
  confirmingId = null;
  render();
}

/* ---------- rendering ---------- */

function statusText() {
  if (!state.device) return "Not paired";
  if (offline) return `Offline - ${state.queue.length} waiting`;
  if (state.queue.length > 0) return `${state.queue.length} waiting to send`;
  return "Synced";
}

function metaLine(note) {
  const meta = document.createElement("p");
  meta.className = "note-meta";
  if (note.handled && note.handledOutcome) {
    const outcome = document.createElement("span");
    outcome.className = "handled-outcome";
    outcome.textContent = note.handledOutcome;
    meta.append(outcome);
  } else if (note.handled) {
    const done = document.createElement("span");
    done.textContent = "Done";
    meta.append(done);
  }
  if (note.pending) {
    const pending = document.createElement("span");
    pending.textContent = "not sent yet";
    meta.append(pending);
  }
  return meta;
}

function buildView(entry, note) {
  const li = entry.li;
  li.replaceChildren();
  const text = document.createElement("button");
  text.type = "button";
  text.className = "note-text";
  text.textContent = note.text;
  text.addEventListener("click", () => {
    editingId = note.id;
    confirmingId = null;
    render();
  });
  const actions = document.createElement("div");
  actions.className = "note-actions";
  const toggle = document.createElement("button");
  toggle.type = "button";
  toggle.textContent = note.handled ? "Reopen" : "Done";
  toggle.addEventListener("click", () => toggleHandled(note.id));
  actions.append(toggle);
  const meta = metaLine(note);
  li.append(text);
  if (meta.childElementCount > 0) li.append(meta);
  li.append(actions);
}

function buildEditor(entry, note) {
  const li = entry.li;
  li.replaceChildren();
  const box = document.createElement("div");
  box.className = "editor";
  const area = document.createElement("textarea");
  area.rows = 4;
  area.value = note.text;
  area.autocomplete = "off";
  area.spellcheck = true;
  const actions = document.createElement("div");
  actions.className = "note-actions";
  const save = document.createElement("button");
  save.type = "button";
  save.className = "primary";
  save.textContent = "Save";
  save.addEventListener("click", () => {
    const result = applyLocal(state, { type: "edit", id: note.id, text: area.value }, { nowMs: Date.now(), inflight });
    if (result.error) {
      notice = describe(result.error);
      render();
      return;
    }
    editingId = null;
    commit(result);
  });
  const cancel = document.createElement("button");
  cancel.type = "button";
  cancel.textContent = "Cancel";
  cancel.addEventListener("click", () => {
    editingId = null;
    render();
  });
  const remove = document.createElement("button");
  remove.type = "button";
  remove.textContent = "Delete";
  remove.addEventListener("click", () => {
    editingId = null;
    confirmingId = note.id;
    render();
  });
  actions.append(save, cancel, remove);
  box.append(area, actions);
  li.append(box);
}

function buildConfirm(entry, note) {
  const li = entry.li;
  li.replaceChildren();
  const text = document.createElement("p");
  text.className = "note-text";
  text.textContent = `Really delete?`;
  const actions = document.createElement("div");
  actions.className = "note-actions";
  const yes = document.createElement("button");
  yes.type = "button";
  yes.className = "danger";
  yes.textContent = "Delete";
  yes.addEventListener("click", () => removeNote(note.id));
  const no = document.createElement("button");
  no.type = "button";
  no.textContent = "Keep";
  no.addEventListener("click", () => {
    confirmingId = null;
    render();
  });
  actions.append(yes, no);
  li.append(text, actions);
}

function renderNotes() {
  const shown = visible(state, filter);
  const seen = new Set();
  let at = listEl.firstChild;
  for (const note of shown) {
    seen.add(note.id);
    let entry = rendered.get(note.id);
    if (!entry) {
      const li = document.createElement("li");
      entry = { li, key: null };
      rendered.set(note.id, entry);
    }
    const mode = editingId === note.id ? "edit" : confirmingId === note.id ? "confirm" : "view";
    const key =
      mode === "view"
        ? `view\u0000${note.text}\u0000${note.handled}\u0000${note.handledOutcome ?? ""}\u0000${note.pending}`
        : mode;
    if (entry.key !== key) {
      entry.li.className = note.handled ? "note handled" : "note";
      if (mode === "edit") buildEditor(entry, note);
      else if (mode === "confirm") buildConfirm(entry, note);
      else buildView(entry, note);
      entry.key = key;
    }
    if (at === entry.li) at = at.nextSibling;
    else listEl.insertBefore(entry.li, at ?? null);
  }
  for (const [id, entry] of rendered) {
    if (seen.has(id)) continue;
    entry.li.remove();
    rendered.delete(id);
  }
}

/** The one line under the list: the pairing answer, or why notes are not being saved. */
function shownNotice() {
  if (notice !== "") return notice;
  if (storageBroken) return "Storage is unavailable - notes stay in this tab only.";
  return "";
}

function render() {
  statusEl.textContent = statusText();
  statusEl.classList.toggle("offline", offline && Boolean(state.device));
  renderNotes();
  pairEl.hidden = !needsPair;
  const line = shownNotice();
  noticeEl.hidden = line === "";
  noticeEl.textContent = line;
  filterOpenEl.setAttribute("aria-pressed", filter === "open" ? "true" : "false");
  filterAllEl.setAttribute("aria-pressed", filter === "all" ? "true" : "false");
}

/* ---------- events ---------- */

function bindEvents() {
  composerEl.addEventListener("submit", (event) => {
    event.preventDefault();
    const result = applyLocal(state, { type: "add", text: draftEl.value }, { id: newId(), nowMs: Date.now(), inflight });
    if (result.error) {
      notice = describe(result.error);
      render();
      return;
    }
    draft = "";
    draftEl.value = "";
    commit(result);
  });

  // iOS dictation fires no composition events: "input" is the only reliable signal.
  draftEl.addEventListener("input", () => {
    draft = draftEl.value;
    saveDraftSoon();
  });

  filterOpenEl.addEventListener("click", () => {
    filter = "open";
    render();
  });
  filterAllEl.addEventListener("click", () => {
    filter = "all";
    render();
  });

  pairEl.addEventListener("submit", (event) => {
    event.preventDefault();
    void pairWithCode(pairCodeEl.value);
  });

  unpairEl.addEventListener("click", () => {
    void unpair();
  });

  globalThis.addEventListener("online", () => {
    syncNow();
  });

  document.addEventListener("visibilitychange", () => {
    if (document.visibilityState === "visible") {
      startTimer();
      syncNow();
    } else {
      stopTimer();
      save();
    }
  });

  globalThis.addEventListener("pagehide", () => {
    save();
  });
}

async function pairWithCode(raw) {
  const code = raw.trim();
  if (code === "") return;
  const result = await postJson("/api/pair", { code });
  if (result.kind === "ok") {
    needsPair = false;
    pairCodeEl.value = "";
    notice = `Paired as ${result.body.device}. On iPhone: Share, then Add to Home Screen. The app opens already paired.`;
    render();
    syncNow();
  } else {
    notice = "That code did not work. Run dulynoted pair <name> on the computer and type the new code.";
    render();
  }
}

async function pairFromHash() {
  if (!location.hash.startsWith("#pair=")) return;
  let code = "";
  try {
    code = decodeURIComponent(location.hash.slice("#pair=".length));
  } catch {
    code = location.hash.slice("#pair=".length);
  }
  // The code is stripped whatever happens next, so a relaunch does not retry a spent code.
  history.replaceState(null, "", location.pathname + location.search);
  if (code.trim() !== "") await pairWithCode(code);
}

async function unpair() {
  await postJson("/api/logout", {});
  generation += 1;
  state = emptyState();
  draft = "";
  inflight = 0;
  offline = false;
  // Signed out is a code field, not a dead end.
  needsPair = true;
  editingId = null;
  confirmingId = null;
  notice = "";
  draftEl.value = "";
  clearRecord();
  rendered.clear();
  listEl.replaceChildren();
  render();
}

/* ---------- timers ---------- */

function startTimer() {
  if (intervalId === null) intervalId = setInterval(syncNow, SYNC_EVERY_MS);
}

function stopTimer() {
  if (intervalId !== null) {
    clearInterval(intervalId);
    intervalId = null;
  }
}

/* ---------- boot ---------- */

async function boot() {
  bindEvents();
  await loadStored();
  render();
  await pairFromHash();
  syncNow();
  if (document.visibilityState === "visible") startTimer();
  if ("serviceWorker" in navigator) {
    navigator.serviceWorker.register("/sw.js").catch(() => {
      // Without the worker the page still works online.
    });
  }
}

void boot();
