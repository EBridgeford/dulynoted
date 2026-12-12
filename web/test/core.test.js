import { describe, expect, test } from "bun:test";

import {
  MAX_TEXT,
  applyFailure,
  applyLocal,
  applyResponse,
  emptyState,
  nextRequest,
  utf8Length,
  visible,
} from "../core.js";

const at = (id, nowMs = 1000, inflight = 0) => ({ id, nowMs, inflight });

function withNote(text, nowMs = 1000) {
  const { state, error } = applyLocal(emptyState(), { type: "add", text }, at("n1", nowMs));
  expect(error).toBeNull();
  return state;
}

function change(id, text, rev, extra = {}) {
  return {
    id,
    text,
    createdMs: 10,
    editedMs: 20,
    deleted: false,
    origin: "phone",
    handled: false,
    rev,
    ...extra,
  };
}

describe("emptyState", () => {
  test("is the documented shape and survives JSON", () => {
    const state = emptyState();
    expect(state).toEqual({ store: null, cursor: 0, device: null, notes: {}, queue: [] });
    expect(JSON.parse(JSON.stringify(state))).toEqual(state);
  });
});

describe("utf8Length", () => {
  test("counts bytes, not code units", () => {
    expect(utf8Length("")).toBe(0);
    expect(utf8Length("abc")).toBe(3);
    expect(utf8Length("é")).toBe(2);
    expect(utf8Length("→")).toBe(3);
    expect(utf8Length("😀")).toBe(4);
    expect(utf8Length("a😀b")).toBe(6);
  });
});

describe("applyLocal add", () => {
  test("optimistically adds the note and queues one put", () => {
    const { state, error } = applyLocal(emptyState(), { type: "add", text: "  hello  " }, at("n1", 42));
    expect(error).toBeNull();
    expect(state.notes.n1).toEqual({
      id: "n1",
      text: "hello",
      createdMs: 42,
      editedMs: 42,
      deleted: false,
      origin: "page",
      handled: false,
      rev: 0,
    });
    expect(state.queue).toEqual([{ op: "put", id: "n1", text: "hello", createdMs: 42 }]);
  });

  test("uses the paired device as the origin", () => {
    const state = { ...emptyState(), device: "phone" };
    const { state: next } = applyLocal(state, { type: "add", text: "x" }, at("n1"));
    expect(next.notes.n1.origin).toBe("phone");
  });

  test("refuses empty and whitespace-only text", () => {
    for (const text of ["", "   ", "\n\t "]) {
      const { state, error } = applyLocal(emptyState(), { type: "add", text }, at("n1"));
      expect(error).toBe("empty note");
      expect(state).toEqual(emptyState());
    }
  });

  test("refuses text over 65536 bytes", () => {
    const ok = "a".repeat(MAX_TEXT);
    expect(applyLocal(emptyState(), { type: "add", text: ok }, at("n1")).error).toBeNull();
    const { error } = applyLocal(emptyState(), { type: "add", text: `${ok}a` }, at("n1"));
    expect(error).toBe("note too long");
    // bytes, not characters: 30000 three-byte characters is over the limit
    expect(applyLocal(emptyState(), { type: "add", text: "→".repeat(30000) }, at("n1")).error).toBe("note too long");
    // 65536 bytes of three-byte characters is exactly 21845 characters
    expect(applyLocal(emptyState(), { type: "add", text: "→".repeat(21845) }, at("n1")).error).toBeNull();
  });

  test("refuses bad and duplicate ids", () => {
    expect(applyLocal(emptyState(), { type: "add", text: "x" }, at("has space")).error).toBe("bad id");
    expect(applyLocal(emptyState(), { type: "add", text: "x" }, at("")).error).toBe("bad id");
    expect(applyLocal(emptyState(), { type: "add", text: "x" }, at("a".repeat(129))).error).toBe("bad id");
    const state = withNote("one");
    expect(applyLocal(state, { type: "add", text: "two" }, at("n1")).error).toBe("duplicate id");
  });

  test("refuses an unknown action", () => {
    expect(applyLocal(emptyState(), { type: "nope" }, at("n1")).error).toBe("unknown action");
  });
});

describe("applyLocal edit", () => {
  test("coalesces into a put that is still queued", () => {
    const state = withNote("one");
    const { state: next, error } = applyLocal(state, { type: "edit", id: "n1", text: "two" }, { nowMs: 2000 });
    expect(error).toBeNull();
    expect(next.notes.n1.text).toBe("two");
    expect(next.notes.n1.editedMs).toBe(2000);
    expect(next.queue).toEqual([{ op: "put", id: "n1", text: "two", createdMs: 1000 }]);
  });

  test("appends a put when the first one is in flight", () => {
    const state = withNote("one");
    const { state: next } = applyLocal(state, { type: "edit", id: "n1", text: "two" }, { nowMs: 2000, inflight: 1 });
    expect(next.queue).toEqual([
      { op: "put", id: "n1", text: "one", createdMs: 1000 },
      { op: "put", id: "n1", text: "two", createdMs: 1000 },
    ]);
  });

  test("appends a put for a note the server already knows", () => {
    const response = { store: "s", device: "phone", reset: false, changes: [change("n1", "synced", 1)], cursor: 1 };
    const synced = applyResponse(emptyState(), 0, response);
    const { state: next } = applyLocal(synced, { type: "edit", id: "n1", text: "mine" }, { nowMs: 3000 });
    expect(next.queue).toEqual([{ op: "put", id: "n1", text: "mine", createdMs: 10 }]);
    expect(next.notes.n1.text).toBe("mine");
  });

  test("is a no-op for the text already shown", () => {
    const state = withNote("one");
    const { state: next, error } = applyLocal(state, { type: "edit", id: "n1", text: " one " }, { nowMs: 2000 });
    expect(error).toBeNull();
    expect(next).toBe(state);
  });

  test("refuses empty text and unknown ids", () => {
    const state = withNote("one");
    expect(applyLocal(state, { type: "edit", id: "n1", text: "  " }, { nowMs: 2 }).error).toBe("empty note");
    expect(applyLocal(state, { type: "edit", id: "missing", text: "x" }, { nowMs: 2 }).error).toBe("no such note");
  });
});

describe("applyLocal delete", () => {
  test("removes an unsent creation and its queued put", () => {
    const state = withNote("one");
    const { state: next, error } = applyLocal(state, { type: "delete", id: "n1" }, { nowMs: 2000 });
    expect(error).toBeNull();
    expect(next.notes.n1).toBeUndefined();
    expect(next.queue).toEqual([]);
  });

  test("keeps the put and queues the delete when the creation is in flight", () => {
    const state = withNote("one");
    const { state: next } = applyLocal(state, { type: "delete", id: "n1" }, { nowMs: 2000, inflight: 1 });
    expect(next.notes.n1.deleted).toBe(true);
    expect(next.queue.map((op) => op.op)).toEqual(["put", "delete"]);
  });

  test("tombstones a synced note and queues one delete", () => {
    const synced = applyResponse(emptyState(), 0, {
      store: "s",
      device: "phone",
      reset: false,
      changes: [change("n1", "synced", 1)],
      cursor: 1,
    });
    const { state: next } = applyLocal(synced, { type: "delete", id: "n1" }, { nowMs: 2000 });
    expect(next.notes.n1).toEqual({ ...synced.notes.n1, text: "", deleted: true });
    expect(next.queue).toEqual([{ op: "delete", id: "n1" }]);
    expect(visible(next, "all")).toEqual([]);
  });

  test("keeps an op that is already in the request when the note is deleted", () => {
    let state = applyLocal(emptyState(), { type: "add", text: "a" }, at("a", 1000)).state;
    state = applyLocal(state, { type: "add", text: "b" }, at("b", 1001)).state;
    state = applyLocal(state, { type: "handle", id: "b" }, { nowMs: 1002 }).state;
    // A request carrying those three ops is out; the user edits b, then deletes it.
    state = applyLocal(state, { type: "edit", id: "b", text: "two" }, { nowMs: 1003, inflight: 3 }).state;
    const { state: next } = applyLocal(state, { type: "delete", id: "b" }, { nowMs: 1004, inflight: 3 });
    expect(next.queue.map((op) => op.op)).toEqual(["put", "put", "handle", "put", "delete"]);
    expect(next.queue.length).toBe(5);
    expect(next.notes.b.deleted).toBe(true);
    // The acknowledgement still lines up: the first three are the ones the server saw.
    const acked = applyResponse(next, 3, { store: "s", device: "d", reset: false, changes: [], cursor: 1 });
    expect(acked.queue.map((op) => op.op)).toEqual(["put", "delete"]);
  });

  test("keeps a note the server confirmed, even with only an edited put queued", () => {
    const synced = applyResponse(emptyState(), 0, {
      store: "s",
      device: "phone",
      reset: false,
      changes: [change("n1", "one", 1)],
      cursor: 1,
    });
    const edited = applyLocal(synced, { type: "edit", id: "n1", text: "two" }, { nowMs: 2 }).state;
    const { state: next } = applyLocal(edited, { type: "delete", id: "n1" }, { nowMs: 3 });
    expect(next.notes.n1.deleted).toBe(true);
    expect(next.queue.map((op) => op.op)).toEqual(["put", "delete"]);
    expect(visible(next, "all")).toEqual([]);
  });

  test("refuses an unknown note", () => {
    expect(applyLocal(emptyState(), { type: "delete", id: "n1" }, { nowMs: 1 }).error).toBe("no such note");
  });
});

describe("applyLocal handle and unhandle", () => {
  test("marks handled with an outcome and queues one handle", () => {
    const state = withNote("one");
    const { state: next, error } = applyLocal(state, { type: "handle", id: "n1", outcome: "  filed  " }, { nowMs: 5000 });
    expect(error).toBeNull();
    expect(next.notes.n1.handled).toBe(true);
    expect(next.notes.n1.handledMs).toBe(5000);
    expect(next.notes.n1.handledOutcome).toBe("filed");
    expect(next.queue).toEqual([
      { op: "put", id: "n1", text: "one", createdMs: 1000 },
      { op: "handle", id: "n1", outcome: "filed" },
    ]);
  });

  test("omits the outcome key when there is none", () => {
    const { state: next } = applyLocal(withNote("one"), { type: "handle", id: "n1" }, { nowMs: 5000 });
    expect(next.queue.at(-1)).toEqual({ op: "handle", id: "n1" });
    expect(next.queue.length).toBe(2);
    expect("handledOutcome" in next.notes.n1).toBe(false);
  });

  test("replaces a handle that is still queued", () => {
    const first = applyLocal(withNote("one"), { type: "handle", id: "n1", outcome: "a" }, { nowMs: 2 }).state;
    const next = applyLocal(first, { type: "handle", id: "n1", outcome: "b" }, { nowMs: 3 }).state;
    expect(next.queue.filter((op) => op.op === "handle")).toEqual([{ op: "handle", id: "n1", outcome: "b" }]);
  });

  test("refuses an outcome over 2000 bytes", () => {
    const { error } = applyLocal(withNote("one"), { type: "handle", id: "n1", outcome: "x".repeat(2001) }, { nowMs: 2 });
    expect(error).toBe("outcome too long");
  });

  test("unhandle clears the flags and queues one unhandle", () => {
    const handled = applyLocal(withNote("one"), { type: "handle", id: "n1", outcome: "filed" }, { nowMs: 2 }).state;
    const { state: next } = applyLocal(handled, { type: "unhandle", id: "n1" }, { nowMs: 3 });
    expect(next.notes.n1.handled).toBe(false);
    expect("handledMs" in next.notes.n1).toBe(false);
    expect("handledOutcome" in next.notes.n1).toBe(false);
    expect(next.queue.map((op) => op.op)).toEqual(["put", "handle", "unhandle"]);
  });

  test("unhandle of an unhandled note does nothing", () => {
    const state = withNote("one");
    const { state: next, error } = applyLocal(state, { type: "unhandle", id: "n1" }, { nowMs: 3 });
    expect(error).toBeNull();
    expect(next).toBe(state);
  });
});

describe("nextRequest", () => {
  test("carries the store, the cursor and the queue head", () => {
    const state = { ...withNote("one"), store: "s1", cursor: 7 };
    const request = nextRequest(state);
    expect(request.sent).toBe(1);
    expect(request.body).toEqual({
      store: "s1",
      after: 7,
      ops: [{ op: "put", id: "n1", text: "one", createdMs: 1000 }],
    });
  });

  test("is an empty pull when nothing is queued", () => {
    expect(nextRequest(emptyState())).toEqual({ body: { store: null, after: 0, ops: [] }, sent: 0 });
  });

  test("takes at most 20 ops", () => {
    let state = emptyState();
    for (let i = 0; i < 25; i += 1) {
      state = applyLocal(state, { type: "add", text: `note ${i}` }, at(`n${i}`, i)).state;
    }
    const request = nextRequest(state);
    expect(state.queue.length).toBe(25);
    expect(request.sent).toBe(20);
    expect(request.body.ops.length).toBe(20);
    expect(request.body.ops[19].id).toBe("n19");
  });

  test("stops before a batch goes over about 1 MiB", () => {
    let state = emptyState();
    for (let i = 0; i < 20; i += 1) {
      state = applyLocal(state, { type: "add", text: "a".repeat(60000) }, at(`n${i}`, i)).state;
    }
    const request = nextRequest(state);
    expect(request.sent).toBeGreaterThan(10);
    expect(request.sent).toBeLessThan(20);
    expect(utf8Length(JSON.stringify(request.body.ops))).toBeLessThanOrEqual(1024 * 1024 + 2);
    // and it always takes at least one
    const huge = applyLocal(emptyState(), { type: "add", text: "a".repeat(MAX_TEXT) }, at("big", 1)).state;
    expect(nextRequest(huge).sent).toBe(1);
  });

  test("returns copies that do not alias the queue", () => {
    const state = withNote("one");
    const request = nextRequest(state);
    request.body.ops[0].text = "mutated";
    expect(state.queue[0].text).toBe("one");
  });
});

describe("applyResponse", () => {
  test("drops the acknowledged ops and takes the server's view", () => {
    const state = withNote("one");
    const next = applyResponse(state, 1, {
      store: "s1",
      device: "phone",
      reset: false,
      changes: [change("n1", "one", 4)],
      cursor: 4,
    });
    expect(next.queue).toEqual([]);
    expect(next.store).toBe("s1");
    expect(next.cursor).toBe(4);
    expect(next.device).toBe("phone");
    expect(next.notes.n1.origin).toBe("phone");
    expect(next.notes.n1.rev).toBe(4);
  });

  test("only drops the ops the request actually carried", () => {
    const state = { ...withNote("one"), queue: [{ op: "delete", id: "n1" }] };
    const next = applyResponse(state, 0, { store: "s", device: "d", reset: false, changes: [], cursor: 3 });
    expect(next.queue).toEqual([{ op: "delete", id: "n1" }]);
    expect(next.notes.n1.deleted).toBe(true);
  });

  test("removes notes whose change is a tombstone", () => {
    const synced = applyResponse(emptyState(), 0, {
      store: "s",
      device: "d",
      reset: false,
      changes: [change("n1", "one", 1)],
      cursor: 1,
    });
    const next = applyResponse(synced, 0, {
      store: "s",
      device: "d",
      reset: false,
      changes: [change("n1", "", 2, { deleted: true })],
      cursor: 2,
    });
    expect(next.notes.n1).toBeUndefined();
  });

  test("reset drops the cache before the changes land", () => {
    const synced = applyResponse(emptyState(), 0, {
      store: "old",
      device: "d",
      reset: false,
      changes: [change("gone", "old", 1), change("n2", "two", 2)],
      cursor: 2,
    });
    const next = applyResponse(synced, 0, {
      store: "new",
      device: "d",
      reset: true,
      changes: [change("n9", "fresh", 1)],
      cursor: 1,
    });
    expect(Object.keys(next.notes)).toEqual(["n9"]);
    expect(next.store).toBe("new");
  });

  test("re-applies queued ops on top of the server's changes", () => {
    const state = applyLocal(withNote("one"), { type: "edit", id: "n1", text: "mine" }, { nowMs: 2 }).state;
    const next = applyResponse(state, 0, {
      store: "s",
      device: "phone",
      reset: false,
      changes: [change("n1", "theirs", 3)],
      cursor: 3,
    });
    expect(next.notes.n1.text).toBe("mine");
  });

  test("re-applies queued deletes, handles and unhandles", () => {
    const base = {
      store: "s",
      device: "phone",
      reset: false,
      changes: [change("a", "one", 1), change("b", "two", 2), change("c", "three", 3)],
      cursor: 3,
    };
    const synced = applyResponse(emptyState(), 0, base);
    const deleted = applyLocal(synced, { type: "delete", id: "a" }, { nowMs: 5 }).state;
    const handled = applyLocal(deleted, { type: "handle", id: "b", outcome: "filed" }, { nowMs: 6 }).state;
    const unhandled = applyLocal(handled, { type: "unhandle", id: "c" }, { nowMs: 7 }).state;
    const pendingHandle = applyLocal(unhandled, { type: "handle", id: "c" }, { nowMs: 8 }).state;
    const next = applyResponse(pendingHandle, 0, { ...base, cursor: 3 });
    expect(next.notes.a.deleted).toBe(true);
    expect(next.notes.b.handled).toBe(true);
    expect(next.notes.b.handledOutcome).toBe("filed");
    expect(next.notes.c.handled).toBe(true);
    expect(next.notes.c.handledMs).toBe(0);
  });

  test("keeps a queued creation that the server has not seen", () => {
    const state = withNote("one");
    const next = applyResponse(state, 0, { store: "s", device: "phone", reset: false, changes: [], cursor: 0 });
    expect(next.notes.n1.text).toBe("one");
    expect(next.queue.length).toBe(1);
  });
});

describe("applyFailure", () => {
  test("offline keeps the queue", () => {
    const state = withNote("one");
    const { state: next, error } = applyFailure(state, 1, "offline");
    expect(error).toBeNull();
    expect(next.queue).toEqual(state.queue);
    expect(next.notes).toEqual(state.notes);
  });

  test("unauthorized keeps the queue and forgets the device", () => {
    const state = { ...withNote("one"), device: "phone" };
    const { state: next } = applyFailure(state, 1, "unauthorized");
    expect(next.device).toBeNull();
    expect(next.queue.length).toBe(1);
  });

  test("rejected drops the batch and says so", () => {
    let state = withNote("one");
    state = applyLocal(state, { type: "add", text: "two" }, at("n2", 2)).state;
    const { state: next, error } = applyFailure(state, 1, "rejected");
    expect(error).toBe("rejected");
    expect(next.queue.map((op) => op.id)).toEqual(["n2"]);
    expect(next.notes.n1).toBeDefined();
  });

  test("an unknown kind is treated as offline", () => {
    const state = withNote("one");
    expect(applyFailure(state, 1, "weird").state.queue.length).toBe(1);
  });
});

describe("visible", () => {
  const synced = applyResponse(emptyState(), 0, {
    store: "s",
    device: "phone",
    reset: false,
    changes: [
      change("a", "old", 1, { createdMs: 10 }),
      change("b", "new", 2, { createdMs: 30 }),
      change("c", "same", 3, { createdMs: 30, handled: true, handledMs: 40, handledOutcome: "filed" }),
      change("d", "", 4, { createdMs: 20, deleted: true }),
    ],
    cursor: 4,
  });

  test("shows live notes newest first, with the id breaking ties", () => {
    expect(visible(synced, "all").map((note) => note.id)).toEqual(["b", "c", "a"]);
  });

  test("filters open notes", () => {
    expect(visible(synced, "open").map((note) => note.id)).toEqual(["b", "a"]);
  });

  test("defaults to open", () => {
    expect(visible(synced).map((note) => note.id)).toEqual(["b", "a"]);
  });

  test("flags notes with a queued op", () => {
    const state = applyLocal(synced, { type: "edit", id: "b", text: "mine" }, { nowMs: 50 }).state;
    const shown = visible(state, "all");
    expect(shown.find((note) => note.id === "b").pending).toBe(true);
    expect(shown.find((note) => note.id === "a").pending).toBe(false);
  });

  test("carries the handled outcome", () => {
    const handled = visible(synced, "all").find((note) => note.id === "c");
    expect(handled.handled).toBe(true);
    expect(handled.handledOutcome).toBe("filed");
  });
});

describe("the whole loop", () => {
  test("local actions, a sync and a change from another client stay JSON-clean", () => {
    let state = emptyState();
    const steps = [
      () => applyLocal(state, { type: "add", text: "first" }, at("n1", 1000)).state,
      () => applyLocal(state, { type: "edit", id: "n1", text: "first edited" }, { nowMs: 1001 }).state,
      () => applyLocal(state, { type: "handle", id: "n1", outcome: "filed" }, { nowMs: 1002 }).state,
    ];
    for (const step of steps) state = step();
    const request = nextRequest(state);
    const next = applyResponse(state, request.sent, {
      store: "s1",
      device: "phone",
      reset: false,
      changes: [change("n1", "first edited", 1, { createdMs: 1001, handled: true, handledMs: 5, handledOutcome: "filed" })],
      cursor: 1,
    });
    expect(next.queue).toEqual([]);
    expect(visible(next, "all")).toEqual([
      {
        id: "n1",
        text: "first edited",
        createdMs: 1001,
        editedMs: 20,
        deleted: false,
        origin: "phone",
        handled: true,
        rev: 1,
        handledMs: 5,
        handledOutcome: "filed",
        pending: false,
      },
    ]);
    expect(JSON.parse(JSON.stringify(next))).toEqual(next);
  });
});
