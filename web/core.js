/**
 * The page's state machine: plain JSON in, plain JSON out.
 *
 * No DOM, no fetch, no storage, no clock, no randomness - app.js supplies ids and times, so every
 * function here is pure and testable under bun. The state is exactly what app.js persists:
 * { store, cursor, device, notes: { id: NoteView }, queue: Op[] }.
 */

export const MAX_TEXT = 65536;
export const MAX_OUTCOME = 2000;
export const MAX_OPS = 20;
export const MAX_BATCH_BYTES = 1048576;

const ID = /^[A-Za-z0-9._-]{1,128}$/;
// Shown only until the server sends the real origin (the device name) back in a change.
const LOCAL_ORIGIN = "page";

/** UTF-8 byte length, so the 65536 text and 1 MiB batch limits match the server's. */
export function utf8Length(text) {
  let bytes = 0;
  for (let i = 0; i < text.length; i += 1) {
    const code = text.charCodeAt(i);
    if (code < 0x80) bytes += 1;
    else if (code < 0x800) bytes += 2;
    else if (code >= 0xd800 && code <= 0xdbff && i + 1 < text.length) {
      bytes += 4;
      i += 1;
    } else bytes += 3;
  }
  return bytes;
}

export function emptyState() {
  return { store: null, cursor: 0, device: null, notes: {}, queue: [] };
}

function clone(state) {
  return {
    store: state.store,
    cursor: state.cursor,
    device: state.device,
    notes: { ...state.notes },
    queue: [...state.queue],
  };
}

function unchanged(state, error) {
  return { state, error };
}

/** Trimmed text, or the reason it cannot be sent. */
function checkText(raw) {
  const text = typeof raw === "string" ? raw.trim() : "";
  if (text === "") return { text: "", error: "empty note" };
  if (utf8Length(text) > MAX_TEXT) return { text: "", error: "note too long" };
  return { text, error: null };
}

/** The first queued op for `id`, or -1. */
function firstQueued(queue, id) {
  for (let i = 0; i < queue.length; i += 1) {
    if (queue[i].id === id) return i;
  }
  return -1;
}

/** The last queued op of `op` kind for `id` at or after `inflight`, or -1. */
function queuedKind(queue, id, op, inflight) {
  for (let i = queue.length - 1; i >= Math.max(0, inflight); i -= 1) {
    if (queue[i].id !== id) continue;
    return queue[i].op === op ? i : -1;
  }
  return -1;
}

function liveNote(id, text, nowMs, device) {
  return {
    id,
    text,
    createdMs: nowMs,
    editedMs: nowMs,
    deleted: false,
    origin: device ?? LOCAL_ORIGIN,
    handled: false,
    rev: 0,
  };
}

/**
 * One local action -> a new state with the note changed optimistically and exactly one op queued
 * (fewer when it coalesces into an op that has not been sent).
 *
 * `inflight` is how many leading queue entries are in the request in flight: an op past that point
 * can still be rewritten, because no response is going to acknowledge it yet. Returns
 * `{ state, error }`; on error the state is the one passed in.
 */
export function applyLocal(state, action, ctx) {
  const id = ctx?.id;
  const nowMs = ctx?.nowMs ?? 0;
  const inflight = ctx?.inflight ?? 0;
  switch (action?.type) {
    case "add": {
      const checked = checkText(action.text);
      if (checked.error) return unchanged(state, checked.error);
      if (typeof id !== "string" || !ID.test(id)) return unchanged(state, "bad id");
      if (state.notes[id]) return unchanged(state, "duplicate id");
      const next = clone(state);
      next.notes[id] = liveNote(id, checked.text, nowMs, state.device);
      next.queue.push({ op: "put", id, text: checked.text, createdMs: nowMs });
      return { state: next, error: null };
    }
    case "edit": {
      const note = state.notes[action.id];
      if (!note || note.deleted) return unchanged(state, "no such note");
      const checked = checkText(action.text);
      if (checked.error) return unchanged(state, checked.error);
      if (checked.text === note.text) return { state, error: null };
      const next = clone(state);
      next.notes[action.id] = { ...note, text: checked.text, editedMs: nowMs };
      const at = queuedKind(next.queue, action.id, "put", inflight);
      if (at >= 0) next.queue[at] = { ...next.queue[at], text: checked.text };
      else next.queue.push({ op: "put", id: action.id, text: checked.text, createdMs: note.createdMs });
      return { state: next, error: null };
    }
    case "delete": {
      const note = state.notes[action.id];
      if (!note || note.deleted) return unchanged(state, "no such note");
      const next = clone(state);
      const first = firstQueued(next.queue, action.id);
      // rev 0 means no server change ever described this note, so its creation is still ours to
      // drop. The first op must also be past the request in flight: applyResponse acknowledges the
      // queue by position, so nothing under that point can move.
      if (note.rev === 0 && first >= 0 && first >= inflight && next.queue[first].op === "put") {
        next.queue = next.queue.filter((op) => op.id !== action.id);
        delete next.notes[action.id];
        return { state: next, error: null };
      }
      next.notes[action.id] = { ...note, deleted: true, text: "" };
      if (queuedKind(next.queue, action.id, "delete", inflight) < 0) next.queue.push({ op: "delete", id: action.id });
      return { state: next, error: null };
    }
    case "handle": {
      const note = state.notes[action.id];
      if (!note || note.deleted) return unchanged(state, "no such note");
      const outcome = typeof action.outcome === "string" ? action.outcome.trim() : "";
      if (utf8Length(outcome) > MAX_OUTCOME) return unchanged(state, "outcome too long");
      const next = clone(state);
      next.notes[action.id] = { ...note, handled: true, handledMs: nowMs };
      delete next.notes[action.id].handledOutcome;
      if (outcome !== "") next.notes[action.id].handledOutcome = outcome;
      const op = outcome === "" ? { op: "handle", id: action.id } : { op: "handle", id: action.id, outcome };
      const at = queuedKind(next.queue, action.id, "handle", inflight);
      if (at >= 0) next.queue[at] = op;
      else next.queue.push(op);
      return { state: next, error: null };
    }
    case "unhandle": {
      const note = state.notes[action.id];
      if (!note || note.deleted) return unchanged(state, "no such note");
      if (!note.handled) return { state, error: null };
      const next = clone(state);
      next.notes[action.id] = { ...note, handled: false };
      delete next.notes[action.id].handledMs;
      delete next.notes[action.id].handledOutcome;
      if (queuedKind(next.queue, action.id, "unhandle", inflight) < 0) next.queue.push({ op: "unhandle", id: action.id });
      return { state: next, error: null };
    }
    default:
      return unchanged(state, "unknown action");
  }
}

/**
 * The next /api/sync body: the queue head, at most MAX_OPS ops and about 1 MiB of them.
 * `sent` is how many leading ops go in the request, for applyResponse.
 */
export function nextRequest(state) {
  const ops = [];
  let bytes = 2; // the brackets around the op list
  for (const op of state.queue) {
    if (ops.length >= MAX_OPS) break;
    const size = utf8Length(JSON.stringify(op)) + (ops.length === 0 ? 0 : 1);
    if (ops.length > 0 && bytes + size > MAX_BATCH_BYTES) break;
    ops.push({ ...op });
    bytes += size;
  }
  return { body: { store: state.store, after: state.cursor, ops }, sent: ops.length };
}

function viewOf(change) {
  const view = {
    id: change.id,
    text: change.deleted ? "" : change.text,
    createdMs: change.createdMs,
    editedMs: change.editedMs,
    deleted: change.deleted === true,
    origin: change.origin,
    handled: change.handled === true,
    rev: change.rev,
  };
  if (view.handled) {
    if (change.handledMs !== undefined) view.handledMs = change.handledMs;
    if (change.handledOutcome !== undefined) view.handledOutcome = change.handledOutcome;
  }
  return view;
}

/** Puts one still-queued op back on top of the notes the server just described. */
function reapply(notes, op) {
  const prev = notes[op.id];
  switch (op.op) {
    case "put": {
      if (prev) notes[op.id] = { ...prev, text: op.text, deleted: false };
      else notes[op.id] = liveNote(op.id, op.text, op.createdMs, undefined);
      return;
    }
    case "delete": {
      if (prev) notes[op.id] = { ...prev, deleted: true, text: "" };
      return;
    }
    case "handle": {
      if (!prev) return;
      const next = { ...prev, handled: true, handledMs: prev.handledMs ?? 0 };
      delete next.handledOutcome;
      if (typeof op.outcome === "string" && op.outcome !== "") next.handledOutcome = op.outcome;
      notes[op.id] = next;
      return;
    }
    case "unhandle": {
      if (!prev) return;
      const next = { ...prev, handled: false };
      delete next.handledMs;
      delete next.handledOutcome;
      notes[op.id] = next;
      return;
    }
    default:
  }
}

/**
 * One /api/sync answer: drop the `sent` acknowledged ops, take the server's changes (all of them on
 * reset), then re-apply the ops still queued so unsent local edits stay on screen.
 */
export function applyResponse(state, sent, response) {
  const queue = state.queue.slice(Math.max(0, sent));
  const notes = response.reset === true ? {} : { ...state.notes };
  for (const change of response.changes ?? []) {
    if (change.deleted === true) delete notes[change.id];
    else notes[change.id] = viewOf(change);
  }
  for (const op of queue) reapply(notes, op);
  return {
    store: response.store,
    cursor: response.cursor,
    device: response.device,
    notes,
    queue,
  };
}

/**
 * A failed /api/sync. "offline" (a rejected fetch, 5xx, 429) and "unauthorized" (401) keep the queue
 * for the next attempt; "rejected" (400) can never succeed, so the batch is dropped instead of
 * blocking the queue forever, and the error says so.
 */
export function applyFailure(state, sent, kind) {
  if (kind === "rejected") {
    const next = clone(state);
    next.queue = next.queue.slice(Math.max(0, sent));
    return { state: next, error: "rejected" };
  }
  if (kind === "unauthorized") {
    const next = clone(state);
    next.device = null;
    return { state: next, error: null };
  }
  return { state: { ...state }, error: null };
}

/** What the list shows: live notes newest first, flagged pending while any op for them is queued. */
export function visible(state, filter = "open") {
  const items = [];
  for (const id of Object.keys(state.notes)) {
    const note = state.notes[id];
    if (note.deleted) continue;
    if (filter === "open" && note.handled) continue;
    items.push(note);
  }
  items.sort((a, b) => b.createdMs - a.createdMs || (a.id < b.id ? -1 : a.id > b.id ? 1 : 0));
  return items.map((note) => ({
    ...note,
    pending: state.queue.some((op) => op.id === note.id),
  }));
}
