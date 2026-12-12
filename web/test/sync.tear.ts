/**
 * The page's offline queue as a state machine, driven by tear against the same in-memory server
 * model the property tests use.
 *
 *   bun node_modules/.bin/tear test web/test/sync.tear.ts --runs 50
 *
 * The page is a local host: one app in this process, its state core.js's own. Requests are split
 * into `syncStart` (the ops reach the server, the answer is held) and `syncFinish` (the answer
 * lands), so the steps in between are the real window where the user keeps typing while a request
 * is in flight.
 *
 * Two invariants:
 *   - the text the user last typed for a note is what the list shows, even while it is unsent and
 *     even when a response carrying the server's older text lands on top of it;
 *   - with nothing waiting and no write behind the page's back, the list is exactly the server's
 *     live notes.
 */
import { choice, expect, host, test, type Choice } from "@anomaly/tear/mbt";

import { applyFailure, applyLocal, applyResponse, emptyState, nextRequest, visible } from "../core.js";
import { createServer } from "./server-model.js";

type Act =
  | { op: "add"; id: string; text: string }
  | { op: "edit"; id: string; text: string }
  | { op: "delete"; id: string }
  | { op: "handle"; id: string; outcome: string | null }
  | { op: "unhandle"; id: string }
  | { op: "goOffline" }
  | { op: "goOnline" }
  | { op: "syncStart" }
  | { op: "syncFinish" }
  | { op: "otherClientWrites"; id: string; text: string }
  | { op: "serverReset" };

interface Row {
  id: string;
  text: string;
  createdMs: number;
  handled: boolean;
}

interface Held {
  sent: number;
  body: unknown;
}

interface App {
  state: any;
  server: any;
  offline: boolean;
  /** The answer to the request in flight; null when no request is out. */
  held: Held | null;
  clock: number;
}

interface Snap {
  pending: number;
  inflight: number;
  offline: boolean;
  client: Row[];
  server: Row[];
  known: string[];
  /** Notes the page holds as live (not tombstoned). */
  live: string[];
  /** The text of the last queued put for each note: what the list has to show. */
  typed: { id: string; text: string }[];
}

interface Ref {
  /** A write the page has not pulled yet, so convergence cannot be expected. */
  dirty: boolean;
  /** The queue length and the batch size of the request about to be finished. */
  from: number;
  sent: number;
}

const IDS = ["a", "b", "c"];
const TEXTS = ["one", "two", "three"];
const OUTCOMES = [null, "filed"];

const row = (note: any): Row => ({ id: note.id, text: note.text, createdMs: note.createdMs, handled: note.handled });

const typed = (state: any) => {
  const last = new Map<string, string>();
  for (const op of state.queue) if (op.op === "put") last.set(op.id, op.text);
  return [...last].map(([id, text]) => ({ id, text }));
};

const page = host<App, Act, unknown, Snap>({
  open: () => ({ state: emptyState(), server: createServer(), offline: false, held: null, clock: 1000 }),

  act(app, a) {
    const inflight = app.held ? app.held.sent : 0;
    switch (a.op) {
      case "add": {
        const result = applyLocal(app.state, { type: "add", text: a.text }, { id: a.id, nowMs: (app.clock += 1), inflight });
        app.state = result.state;
        return { error: result.error };
      }
      case "edit": {
        const result = applyLocal(app.state, { type: "edit", id: a.id, text: a.text }, { nowMs: (app.clock += 1), inflight });
        app.state = result.state;
        return { error: result.error };
      }
      case "delete": {
        const result = applyLocal(app.state, { type: "delete", id: a.id }, { nowMs: (app.clock += 1), inflight });
        app.state = result.state;
        return { error: result.error };
      }
      case "handle": {
        const result = applyLocal(
          app.state,
          { type: "handle", id: a.id, outcome: a.outcome ?? undefined },
          { nowMs: (app.clock += 1), inflight },
        );
        app.state = result.state;
        return { error: result.error };
      }
      case "unhandle": {
        const result = applyLocal(app.state, { type: "unhandle", id: a.id }, { nowMs: (app.clock += 1), inflight });
        app.state = result.state;
        return { error: result.error };
      }
      case "goOffline":
        app.offline = true;
        return { offline: true };
      case "goOnline":
        app.offline = false;
        return { offline: false };
      case "syncStart": {
        if (app.held) throw new Error("a request is already in flight");
        if (app.offline) {
          // The request never leaves: the queue is kept for the next attempt.
          app.state = applyFailure(app.state, app.state.queue.length, "offline").state;
          return { sent: null };
        }
        const request = nextRequest(app.state);
        const response = app.server.sync(request.body);
        if (response.status !== 200) throw new Error("the model server refused a batch of valid ops");
        app.held = { sent: request.sent, body: response.body };
        return { sent: request.sent, ops: request.body.ops.length };
      }
      case "syncFinish": {
        if (!app.held) throw new Error("no request is in flight");
        const held = app.held;
        app.held = null;
        app.state = applyResponse(app.state, held.sent, held.body);
        return { pending: app.state.queue.length, more: held.body.more === true };
      }
      case "otherClientWrites":
        app.server.externalPut(a.id, a.text);
        return { written: true };
      case "serverReset":
        app.server.rebuild();
        return { reset: true };
      default:
        throw new Error("unknown action");
    }
  },

  observe: (app) => ({
    pending: app.state.queue.length,
    inflight: app.held ? app.held.sent : 0,
    offline: app.offline,
    client: visible(app.state, "all").map(row),
    server: app.server.live().map(row),
    known: Object.keys(app.state.notes),
    live: Object.keys(app.state.notes).filter((id) => !app.state.notes[id].deleted),
    typed: typed(app.state),
  }),
});

export default test<Act, Ref, { page: typeof page }>({
  id: "page-sync",
  description: "the page's queue converges on the server's notes across offline spells and outside writes",
  maxSteps: 12,
  hosts: { page },

  state: () => ({ dirty: false, from: 0, sent: 0 }),

  choices(w): Choice<Act>[] {
    const snap = w.snapshots.page;
    const app = w.apps.page;
    const list: Choice<Act>[] = [];
    for (const id of IDS) {
      if (snap.known.includes(id)) continue;
      list.push(choice({ op: "add", id, text: TEXTS[w.step % TEXTS.length] }, 3));
    }
    for (const note of snap.client) {
      list.push(choice({ op: "edit", id: note.id, text: TEXTS[(w.step + 1) % TEXTS.length] }, 2));
      list.push(choice({ op: "delete", id: note.id }, 1));
      list.push(choice({ op: "handle", id: note.id, outcome: OUTCOMES[w.step % OUTCOMES.length] }, 1));
      list.push(choice({ op: "unhandle", id: note.id }, 1));
    }
    list.push(choice({ op: "goOffline" }, 1));
    list.push(choice({ op: "goOnline" }, 1));
    if (app.held === null) list.push(choice({ op: "syncStart" }, 4));
    else list.push(choice({ op: "syncFinish" }, 6));
    list.push(choice({ op: "otherClientWrites", id: IDS[w.step % IDS.length], text: "theirs" }, 1));
    list.push(choice({ op: "serverReset" }, 1));
    return list;
  },

  act(w, a) {
    // A request snapshots the server when it goes out, so only a request clears the flag; a write
    // that lands while the answer is in flight is missing from that answer.
    if (a.op === "syncStart" && !w.apps.page.offline) w.state.dirty = false;
    if (a.op === "otherClientWrites" || a.op === "serverReset") w.state.dirty = true;
    if (a.op === "syncFinish") {
      w.state.from = w.apps.page.state.queue.length;
      w.state.sent = w.apps.page.held ? w.apps.page.held.sent : 0;
    }
    w.hosts.page.send(a);
  },

  reply(w, sent, reply) {
    switch (sent.action.op) {
      case "goOffline":
        expect(reply, "goOffline").toEqual({ offline: true });
        break;
      case "goOnline":
        expect(reply, "goOnline").toEqual({ offline: false });
        break;
      case "syncStart":
        expect((reply as { sent: number | null }).sent === null, "syncStart").toEqual(w.apps.page.offline);
        break;
      case "syncFinish":
        // The acknowledged ops are gone; the rest of the queue is still there.
        expect((reply as { pending: number }).pending, "acked").toEqual(w.state.from - w.state.sent);
        break;
      case "otherClientWrites":
        expect(reply, "otherClientWrites").toEqual({ written: true });
        break;
      case "serverReset":
        expect(reply, "serverReset").toEqual({ reset: true });
        break;
      default:
        break;
    }
  },

  check(w) {
    const snap = w.snapshots.page;
    expect(snap.pending >= snap.inflight, "inflight").toEqual(true);
    const shown = new Map(snap.client.map((note) => [note.id, note.text]));
    const live = new Set(snap.live);
    for (const note of snap.typed) {
      if (live.has(note.id)) expect(shown.get(note.id), "typed-text").toEqual(note.text);
      else expect(shown.has(note.id), "typed-hidden").toEqual(false);
    }
    if (snap.pending !== 0 || w.state.dirty || w.apps.page.held !== null) return;
    expect(snap.client, "converged").toEqual(snap.server);
  },
});
