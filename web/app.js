/**
 * The glue: IndexedDB, fetch, DOM and timers around core.js.
 *
 * All markup is in the document the server renders in Rust: this file clones the templates it
 * finds by id, fills them with textContent and toggles properties. It never builds structure,
 * because the strict CSP has no room for it and the page's shape lives in one place only.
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
const rowTemplate = document.getElementById("note");
const editorTemplate = document.getElementById("editor");
const confirmTemplate = document.getElementById("confirm");

// The sentences live in the document, keyed by the state they describe.
const statusTemplates = new Map();
for (const node of document.querySelectorAll("template[data-status]")) {
  statusTemplates.set(node.getAttribute("data-status"), node);
}
const noticeTemplates = new Map();
for (const node of document.querySelectorAll("template[data-notice]")) {
  noticeTemplates.set(node.getAttribute("data-notice"), node);
}

// core.js reports these codes; each one has a sentence in the document.
const NOTICE_FOR_ERROR = {
  "empty note": "empty",
  "note too long": "too-long",
  "no such note": "no-such",
  "duplicate id": "duplicate",
};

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
// A key into the notice templates, or null for no notice.
let notice = null;
let pairedAs = "";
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
          notice = "rejected";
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

function noticeFor(error) {
  return NOTICE_FOR_ERROR[error] ?? "generic";
}

function commit(result) {
  if (result.error) {
    notice = noticeFor(result.error);
    render();
    return false;
  }
  state = result.state;
  notice = null;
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

/** Clone one template into `target`, filling its data- slots with text. */
function paint(target, template, fields) {
  const fragment = template.content.cloneNode(true);
  for (const [name, value] of Object.entries(fields)) {
    const slot = fragment.querySelector(`[data-${name}]`);
    if (slot) slot.textContent = value;
  }
  target.replaceChildren(fragment);
}

function paintStatus(kind, count) {
  const template = statusTemplates.get(kind);
  if (!template) return;
  paint(statusEl, template, count === undefined ? {} : { count: String(count) });
}

function paintNotice(kind) {
  const template = noticeTemplates.get(kind);
  if (!template) return;
  paint(noticeEl, template, kind === "paired" ? { device: pairedAs } : {});
}

function renderStatus() {
  if (!state.device) paintStatus("unpaired");
  else if (offline) paintStatus("offline", state.queue.length);
  else if (state.queue.length > 0) paintStatus("waiting", state.queue.length);
  else paintStatus("synced");
  statusEl.classList.toggle("offline", offline && Boolean(state.device));
}

function buildView(note) {
  const node = rowTemplate.content.firstElementChild.cloneNode(true);
  const text = node.querySelector("[data-text]");
  text.textContent = note.text;
  text.addEventListener("click", () => {
    editingId = note.id;
    confirmingId = null;
    render();
  });
  const meta = node.querySelector("[data-meta]");
  const outcome = node.querySelector("[data-outcome]");
  const done = node.querySelector("[data-done]");
  const pending = node.querySelector("[data-pending]");
  let shown = false;
  if (note.handled && note.handledOutcome) {
    outcome.textContent = note.handledOutcome;
    outcome.hidden = false;
    shown = true;
  } else if (note.handled) {
    done.hidden = false;
    shown = true;
  }
  if (note.pending) {
    pending.hidden = false;
    shown = true;
  }
  meta.hidden = !shown;
  node.querySelector("[data-open]").hidden = Boolean(note.handled);
  node.querySelector("[data-handled]").hidden = !note.handled;
  node.querySelector("[data-toggle]").addEventListener("click", () => toggleHandled(note.id));
  return node;
}

function buildEditor(note) {
  const node = editorTemplate.content.firstElementChild.cloneNode(true);
  const area = node.querySelector("[data-textarea]");
  area.value = note.text;
  node.querySelector("[data-save]").addEventListener("click", () => {
    const result = applyLocal(state, { type: "edit", id: note.id, text: area.value }, { nowMs: Date.now(), inflight });
    if (result.error) {
      notice = noticeFor(result.error);
      render();
      return;
    }
    editingId = null;
    commit(result);
  });
  node.querySelector("[data-cancel]").addEventListener("click", () => {
    editingId = null;
    render();
  });
  node.querySelector("[data-remove]").addEventListener("click", () => {
    editingId = null;
    confirmingId = note.id;
    render();
  });
  return node;
}

function buildConfirm(note) {
  const node = confirmTemplate.content.firstElementChild.cloneNode(true);
  node.querySelector("[data-yes]").addEventListener("click", () => removeNote(note.id));
  node.querySelector("[data-no]").addEventListener("click", () => {
    confirmingId = null;
    render();
  });
  return node;
}

function renderNotes() {
  const order = [];
  const seen = new Set();
  for (const note of visible(state, filter)) {
    seen.add(note.id);
    const mode = editingId === note.id ? "edit" : confirmingId === note.id ? "confirm" : "view";
    const key =
      mode === "view"
        ? `view\u0000${note.text}\u0000${note.handled}\u0000${note.handledOutcome ?? ""}\u0000${note.pending}`
        : mode;
    let entry = rendered.get(note.id);
    if (!entry || entry.key !== key) {
      const node = mode === "edit" ? buildEditor(note) : mode === "confirm" ? buildConfirm(note) : buildView(note);
      node.className = note.handled ? "note handled" : "note";
      if (entry) entry.node.replaceWith(node);
      entry = { node, key };
      rendered.set(note.id, entry);
    }
    order.push(entry.node);
  }
  for (const [id, entry] of rendered) {
    if (seen.has(id)) continue;
    entry.node.remove();
    rendered.delete(id);
  }
  // Put the rows in the list's order without moving the ones already in place, so a focused
  // editor keeps its caret.
  let cursor = listEl.firstElementChild;
  for (const node of order) {
    if (node === cursor) {
      cursor = cursor.nextElementSibling;
      continue;
    }
    listEl.insertBefore(node, cursor ?? null);
  }
}

/** The one line under the list: the pairing answer, or why notes are not being saved. */
function shownNotice() {
  if (notice !== null) return notice;
  if (storageBroken) return "storage";
  return null;
}

function render() {
  renderStatus();
  renderNotes();
  pairEl.hidden = !needsPair;
  const line = shownNotice();
  noticeEl.hidden = line === null;
  if (line !== null) paintNotice(line);
  filterOpenEl.setAttribute("aria-pressed", filter === "open" ? "true" : "false");
  filterAllEl.setAttribute("aria-pressed", filter === "all" ? "true" : "false");
}

/* ---------- events ---------- */

function bindEvents() {
  composerEl.addEventListener("submit", (event) => {
    event.preventDefault();
    const result = applyLocal(state, { type: "add", text: draftEl.value }, { id: newId(), nowMs: Date.now(), inflight });
    if (result.error) {
      notice = noticeFor(result.error);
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
    pairedAs = result.body.device;
    notice = "paired";
    render();
    syncNow();
  } else {
    notice = "pair-failed";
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
  notice = null;
  pairedAs = "";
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
