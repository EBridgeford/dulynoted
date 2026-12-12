/**
 * A small in-memory model of the contract's /api/sync, shared by the property tests, the model test
 * and the fake server. It is not production code: it exists so the page's state machine can be
 * checked against something that numbers changes and pages them.
 */

const ID = /^[A-Za-z0-9._-]{1,128}$/;
const MAX_TEXT = 65536;
const MAX_OPS = 100;
const PAGE = 200;

const utf8Length = (text) => new TextEncoder().encode(text).length;

export function createServer({ store = "store-1", device = "phone" } = {}) {
  let storeId = store;
  let rev = 0;
  let now = 1000;
  let suffix = 1;
  const notes = new Map();

  const tick = () => {
    now += 1;
    return now;
  };

  function stamp(note) {
    rev += 1;
    note.rev = rev;
  }

  function view(note) {
    const out = {
      id: note.id,
      text: note.text,
      createdMs: note.createdMs,
      editedMs: note.editedMs,
      deleted: note.deleted,
      origin: note.origin,
      handled: note.handled,
      rev: note.rev,
    };
    if (note.handled) {
      out.handledMs = note.handledMs;
      if (note.handledOutcome !== undefined) out.handledOutcome = note.handledOutcome;
    }
    return out;
  }

  function applyPut(op) {
    const existing = notes.get(op.id);
    if (!existing) {
      const note = {
        id: op.id,
        text: op.text,
        createdMs: op.createdMs,
        editedMs: tick(),
        deleted: false,
        origin: device,
        handled: false,
        rev: 0,
      };
      stamp(note);
      notes.set(note.id, note);
      return "created";
    }
    if (!existing.deleted && existing.text === op.text) return "unchanged";
    existing.text = op.text;
    existing.deleted = false;
    existing.editedMs = tick();
    existing.origin = device;
    stamp(existing);
    return "edited";
  }

  function applyDelete(op) {
    const existing = notes.get(op.id);
    if (!existing) return "notFound";
    if (existing.deleted) return "unchanged";
    existing.deleted = true;
    existing.text = "";
    existing.editedMs = tick();
    existing.origin = device;
    stamp(existing);
    return "deleted";
  }

  function applyHandle(op) {
    const existing = notes.get(op.id);
    if (!existing || existing.deleted) return "notFound";
    const outcome = typeof op.outcome === "string" && op.outcome !== "" ? op.outcome : undefined;
    if (existing.handled && existing.handledOutcome === outcome) return "unchanged";
    existing.handled = true;
    existing.handledMs = tick();
    if (outcome === undefined) delete existing.handledOutcome;
    else existing.handledOutcome = outcome;
    stamp(existing);
    return "changed";
  }

  function applyUnhandle(op) {
    const existing = notes.get(op.id);
    if (!existing || existing.deleted) return "notFound";
    if (!existing.handled) return "unchanged";
    existing.handled = false;
    delete existing.handledMs;
    delete existing.handledOutcome;
    stamp(existing);
    return "changed";
  }

  function applyOp(op) {
    switch (op.op) {
      case "put":
        return applyPut(op);
      case "delete":
        return applyDelete(op);
      case "handle":
        return applyHandle(op);
      case "unhandle":
        return applyUnhandle(op);
      default:
        return null;
    }
  }

  function valid(op) {
    if (typeof op !== "object" || op === null) return false;
    if (typeof op.id !== "string" || !ID.test(op.id)) return false;
    if (op.op === "put") {
      if (typeof op.text !== "string") return false;
      if (op.text.length === 0 || utf8Length(op.text) > MAX_TEXT) return false;
      if (!Number.isInteger(op.createdMs)) return false;
      return true;
    }
    if (op.op === "handle" && op.outcome !== undefined) {
      return typeof op.outcome === "string" && utf8Length(op.outcome) <= 2000;
    }
    return op.op === "delete" || op.op === "handle" || op.op === "unhandle";
  }

  /** One /api/sync exchange: { status, body } (body only for 200). Applies ops in order. */
  function sync(body) {
    const request = body && typeof body === "object" ? body : {};
    const ops = Array.isArray(request.ops) ? request.ops : [];
    if (ops.length > MAX_OPS) return { status: 400 };
    for (const op of ops) if (!valid(op)) return { status: 400 };
    const reset = typeof request.store === "string" && request.store !== storeId;
    const after = reset || !Number.isInteger(request.after) || request.after < 0 ? 0 : request.after;
    const results = [];
    for (const op of ops) results.push({ id: op.id, result: applyOp(op) });
    const pending = [...notes.values()].filter((note) => note.rev > after).sort((a, b) => a.rev - b.rev);
    const page = pending.slice(0, PAGE);
    return {
      status: 200,
      body: {
        store: storeId,
        device,
        reset,
        results,
        changes: page.map(view),
        cursor: page.length > 0 ? page[page.length - 1].rev : Math.max(after, rev),
        more: pending.length > page.length,
      },
    };
  }

  /** Another device writes, so the page has to take a change it did not make. */
  function externalPut(id, text, who = "laptop") {
    const existing = notes.get(id);
    const when = tick();
    if (!existing) {
      const note = {
        id,
        text,
        createdMs: when,
        editedMs: when,
        deleted: false,
        origin: who,
        handled: false,
        rev: 0,
      };
      stamp(note);
      notes.set(id, note);
      return view(note);
    }
    existing.text = text;
    existing.deleted = false;
    existing.editedMs = when;
    existing.origin = who;
    stamp(existing);
    return view(existing);
  }

  /** The server's data is gone (new database): a new store id makes the page drop its cache. */
  function rebuild() {
    suffix += 1;
    storeId = `store-${suffix}`;
    rev = 0;
    notes.clear();
  }

  return {
    sync,
    externalPut,
    rebuild,
    device: () => device,
    store: () => storeId,
    rev: () => rev,
    /** Live notes as the contract's NoteView, newest first. */
    live: () =>
      [...notes.values()]
        .filter((note) => !note.deleted)
        .sort((a, b) => b.createdMs - a.createdMs || (a.id < b.id ? -1 : a.id > b.id ? 1 : 0))
        .map(view),
    /** Every row, tombstones included (used by the fake server's diagnostics). */
    all: () => [...notes.values()].map(view),
  };
}
