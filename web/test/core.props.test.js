import { expect } from "bun:test";

import { gen, property } from "@anomaly/tear/pbt";
import { propTest } from "@anomaly/tear/pbt/bun";

import { applyFailure, applyLocal, applyResponse, emptyState, nextRequest, visible } from "../core.js";
import { createServer } from "./server-model.js";

const OPTIONS = { failureDir: "none", maxRuns: 100, timeout: 60000 };

const ids = gen.constantFrom("a", "b", "c");
const text = gen.oneOf([
  gen.string({ maxLength: 8 }).map((s) => s.replace(/\s/g, "")),
  gen.constantFrom(" padded ", "two\nlines", "t"),
]);
const stepGen = gen.record({
  kind: gen.constantFrom("add", "edit", "delete", "handle", "unhandle", "fail", "sync", "write", "reset"),
  id: ids,
  text,
  outcome: gen.option(text),
  fail: gen.constantFrom("offline", "unauthorized"),
});
const stepsGen = gen.array(stepGen, { minLength: 1, maxLength: 12 });

/** The page plus the server model, driven one step at a time. */
function harness() {
  const server = createServer();
  let clock = 1000;
  const note = () => {
    clock += 1;
    return clock;
  };
  const self = {
    server,
    state: emptyState(),
    /** id -> the last text the user typed for a note they created (property 2's oracle). */
    added: new Map(),
    /** ids another client wrote: the user's text is no longer the expected last one. */
    touched: new Set(),
    syncOnce() {
      const request = nextRequest(self.state);
      const response = server.sync(request.body);
      if (response.status !== 200) throw new Error(`the model server refused a valid batch (${response.status})`);
      self.state = applyResponse(self.state, request.sent, response.body);
      return response.body;
    },
    syncAll() {
      for (let round = 0; round < 100; round += 1) if (!self.syncOnce().more) break;
    },
    run(step) {
      switch (step.kind) {
        case "add": {
          const result = applyLocal(self.state, { type: "add", text: step.text }, { id: step.id, nowMs: note() });
          if (!result.error) {
            self.state = result.state;
            self.added.set(step.id, step.text.trim());
          }
          return;
        }
        case "edit": {
          const result = applyLocal(self.state, { type: "edit", id: step.id, text: step.text }, { nowMs: note() });
          if (!result.error) {
            self.state = result.state;
            if (self.added.has(step.id)) self.added.set(step.id, step.text.trim());
          }
          return;
        }
        case "delete": {
          const result = applyLocal(self.state, { type: "delete", id: step.id }, { nowMs: note() });
          if (!result.error) {
            self.state = result.state;
            self.added.delete(step.id);
          }
          return;
        }
        case "handle": {
          const result = applyLocal(
            self.state,
            { type: "handle", id: step.id, outcome: step.outcome ?? undefined },
            { nowMs: note() },
          );
          if (!result.error) self.state = result.state;
          return;
        }
        case "unhandle": {
          const result = applyLocal(self.state, { type: "unhandle", id: step.id }, { nowMs: note() });
          if (!result.error) self.state = result.state;
          return;
        }
        case "fail":
          self.state = applyFailure(self.state, self.state.queue.length, step.fail).state;
          return;
        case "sync":
          self.syncAll();
          return;
        case "write":
          server.externalPut(step.id, step.text.trim() === "" ? "theirs" : step.text.trim());
          self.touched.add(step.id);
          return;
        case "reset":
          server.rebuild();
          // A rebuilt server has lost everything: the user's earlier notes are gone with it.
          self.added.clear();
          self.touched.clear();
          return;
        default:
          throw new Error(`unknown step ${step.kind}`);
      }
    },
  };
  return self;
}

const fields = (note) => ({ id: note.id, text: note.text, createdMs: note.createdMs, handled: note.handled });
const byId = (a, b) => (a.id < b.id ? -1 : a.id > b.id ? 1 : 0);

/** Every local op the user can take, without counting the sync. */
const localStepGen = gen.record({
  kind: gen.constantFrom("add", "edit", "delete", "handle", "unhandle"),
  id: ids,
  text,
  outcome: gen.option(text),
});

propTest(
  "1: after a full sync the page shows exactly the server's live notes",
  OPTIONS,
  property(stepsGen, (steps) => {
    const world = harness();
    for (const step of steps) world.run(step);
    for (let round = 0; round < 100 && world.state.queue.length > 0; round += 1) world.syncOnce();
    world.syncOnce();
    expect(world.state.queue).toEqual([]);
    expect(visible(world.state, "all").map(fields).sort(byId)).toEqual(world.server.live().map(fields).sort(byId));
  }),
);

propTest(
  "2: no note the user added and did not delete is lost",
  OPTIONS,
  property(stepsGen, (steps) => {
    const world = harness();
    for (const step of steps) world.run(step);
    world.syncAll();
    const live = new Map(world.server.live().map((note) => [note.id, note.text]));
    for (const [id, text] of world.added) {
      if (world.touched.has(id)) continue;
      expect(live.get(id)).toBe(text);
    }
  }),
);

propTest(
  "3: a repeated response or a retried batch never duplicates a note",
  OPTIONS,
  property(stepsGen, (steps) => {
    const world = harness();
    for (const step of steps) world.run(step);
    const request = nextRequest(world.state);
    const response = world.server.sync(request.body);
    const once = applyResponse(world.state, request.sent, response.body);
    const twice = applyResponse(once, 0, response.body);
    const retried = applyResponse(once, request.sent, response.body);
    for (const state of [once, twice, retried]) {
      const shown = visible(state, "all");
      expect(new Set(shown.map((note) => note.id)).size).toBe(shown.length);
      expect(new Set(Object.keys(state.notes)).size).toBe(Object.keys(state.notes).length);
    }
    expect(visible(twice, "all").map(fields).sort(byId)).toEqual(visible(once, "all").map(fields).sort(byId));
    expect(visible(retried, "all").map(fields).sort(byId)).toEqual(visible(once, "all").map(fields).sort(byId));
  }),
);

propTest(
  "4: the state always survives JSON.stringify/parse unchanged",
  OPTIONS,
  property(stepsGen, (steps) => {
    const world = harness();
    const check = () => {
      expect(JSON.parse(JSON.stringify(world.state))).toEqual(world.state);
    };
    check();
    for (const step of steps) {
      world.run(step);
      check();
    }
  }),
);

propTest(
  "5: a request never carries more than 20 ops",
  OPTIONS,
  property(stepsGen, (steps) => {
    const world = harness();
    const check = () => {
      const request = nextRequest(world.state);
      expect(request.body.ops.length).toBeLessThanOrEqual(20);
      expect(request.sent).toBe(request.body.ops.length);
      expect(request.sent).toBeLessThanOrEqual(world.state.queue.length);
    };
    check();
    for (const step of steps) {
      world.run(step);
      check();
    }
  }),
);

propTest(
  "6: a queued edit stays visible when a response lands",
  OPTIONS,
  property(
    gen.array(localStepGen, { minLength: 1, maxLength: 6 }),
    gen.array(gen.record({ id: ids, text, deleted: gen.bool() }), { maxLength: 3 }),
    (steps, changes) => {
      const world = harness();
      world.syncOnce();
      for (const step of steps) world.run(step);
      // A response that still carries the server's older view of these notes.
      const response = {
        store: world.server.store(),
        device: world.server.device(),
        reset: false,
        changes: changes.map((change, index) => ({
          id: change.id,
          text: change.deleted ? "" : change.text,
          createdMs: index + 1,
          editedMs: index + 1,
          deleted: change.deleted,
          origin: "laptop",
          handled: false,
          rev: 1000 + index,
        })),
        cursor: 1000 + changes.length,
      };
      const next = applyResponse(world.state, 0, response);
      const shown = new Map(visible(next, "all").map((note) => [note.id, note.text]));
      // The last queued put for a note is the text the user last typed for it.
      const typed = new Map();
      for (const op of next.queue) if (op.op === "put") typed.set(op.id, op.text);
      for (const [id, text] of typed) expect(shown.get(id)).toBe(text);
      expect(JSON.parse(JSON.stringify(next))).toEqual(next);
    },
  ),
);
