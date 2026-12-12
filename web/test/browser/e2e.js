/**
 * The page in the system chromium, driven over the DevTools protocol.
 *
 * scripts/browser-e2e.sh builds the real binary, serves a throwaway database and runs this file.
 * Every step is asserted against the page and against the CLI reading the same database, and any
 * console error, uncaught exception or CSP report fails the run. Loopback only.
 *
 * argv: BASE_URL DB_PATH BINARY FIRST_CODE WORK_DIR
 */

const [base, db, bin, firstCode, work] = process.argv.slice(2);
if (!base || !db || !bin || !firstCode || !work) {
  console.error("usage: e2e.js BASE_URL DB BIN CODE WORKDIR");
  process.exit(2);
}

const problems = [];
let offline = false;

/* ---------- assertions ---------- */

function check(label, ok, detail) {
  if (ok !== true) {
    throw new Error(label + " failed" + (detail ? ": " + detail : ""));
  }
  console.log("ok " + label);
}

function guard(label) {
  if (problems.length > 0) {
    throw new Error(label + ": the page reported " + problems.join(" | "));
  }
}

async function until(predicate, timeoutMs, label) {
  const started = Date.now();
  for (;;) {
    let value = false;
    try {
      value = await predicate();
    } catch {
      value = false;
    }
    if (value) return value;
    if (Date.now() - started > timeoutMs) throw new Error("timed out waiting for " + label);
    await Bun.sleep(100);
  }
}

/* ---------- the command line, reading the same database ---------- */

function cli(...args) {
  const result = Bun.spawnSync({ cmd: [bin, "--db", db, ...args], stdout: "pipe", stderr: "pipe" });
  if (result.exitCode !== 0) {
    throw new Error("dulynoted " + args.join(" ") + ": " + result.stderr.toString().trim());
  }
  return result.stdout.toString();
}

function noteList(status = "all") {
  return JSON.parse(cli("list", "--status", status, "--json"));
}

function deviceList() {
  return JSON.parse(cli("device", "list", "--json"));
}

function pairingCode(name) {
  const output = cli("pair", name);
  const match = output.match(/^code (\S+)$/m);
  if (!match) throw new Error("no pairing code in: " + output);
  return match[1];
}

/* ---------- chromium and the DevTools protocol ---------- */

const profile = work + "/chromium";
const chromium = Bun.spawn(
  [
    "chromium",
    "--headless=new",
    "--no-sandbox",
    "--disable-gpu",
    "--user-data-dir=" + profile,
    "--remote-debugging-port=0",
    "--no-first-run",
    "--no-default-browser-check",
    "--disable-extensions",
    "--disable-background-networking",
    "--disable-component-update",
    "--disable-sync",
    "--disable-features=Translate",
    "about:blank",
  ],
  { stdout: "ignore", stderr: "ignore" },
);

const portFile = profile + "/DevToolsActivePort";
await until(() => Bun.file(portFile).size > 0, 30000, "chromium's DevToolsActivePort");
const lines = (await Bun.file(portFile).text()).split("\n");
const socket = new WebSocket("ws://127.0.0.1:" + lines[0] + lines[1]);
await new Promise((resolve, reject) => {
  socket.onopen = resolve;
  socket.onerror = () => reject(new Error("cannot speak to chromium's DevTools socket"));
});

let nextId = 1;
const pending = new Map();
const handlers = [];

function send(method, params = {}, sessionId) {
  const id = nextId++;
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => {
      pending.delete(id);
      reject(new Error("chromium never answered " + method));
    }, 30000);
    pending.set(id, (message) => {
      clearTimeout(timer);
      if (message.error) reject(new Error(method + ": " + message.error.message));
      else resolve(message.result);
    });
    socket.send(JSON.stringify({ id, method, params, ...(sessionId ? { sessionId } : {}) }));
  });
}

socket.onmessage = (event) => {
  const message = JSON.parse(event.data);
  if (message.id !== undefined) {
    const resolve = pending.get(message.id);
    if (resolve) {
      pending.delete(message.id);
      resolve(message);
    }
    return;
  }
  for (const handler of handlers) handler(message);
};

const { targetId } = await send("Target.createTarget", { url: "about:blank" });
const { sessionId: session } = await send("Target.attachToTarget", { targetId, flatten: true });
const workers = new Set();

handlers.push((message) => {
  if (message.method === "Runtime.exceptionThrown") {
    const details = message.params.exceptionDetails;
    problems.push("exception: " + (details.exception?.description ?? details.text));
  }
  if (message.method === "Runtime.consoleAPICalled" && message.params.type === "error") {
    problems.push("console.error: " + message.params.args.map((arg) => arg.value ?? arg.description ?? "").join(" "));
  }
  if (message.method === "Log.entryAdded") {
    const entry = message.params.entry;
    if (entry.source === "security") problems.push("csp: " + entry.text);
    // A resource that fails because this test took the page offline is the scenario, not a bug.
    else if (entry.level === "error" && entry.source !== "network") problems.push(entry.source + ": " + entry.text);
  }
  if (message.method === "Page.javascriptDialogOpening") {
    problems.push("dialog: " + message.params.message);
  }
  if (message.method === "Target.attachedToTarget") {
    const child = message.params.sessionId;
    workers.add(child);
    void (async () => {
      try {
        await send("Network.enable", {}, child);
        if (offline) await send("Network.emulateNetworkConditions", offlineConditions(true), child);
      } catch {
        // A target without the network domain still runs; the page's own requests are what matter.
      }
    })();
  }
});

await send("Page.enable", {}, session);
await send("Runtime.enable", {}, session);
await send("Log.enable", {}, session);
await send("Network.enable", {}, session);
// The service worker is its own target: follow it so going offline covers its fetches too.
await send("Target.setAutoAttach", { autoAttach: true, waitForDebuggerOnStart: false, flatten: true }, session);

function offlineConditions(value) {
  return {
    offline: value,
    latency: 0,
    downloadThroughput: value ? 0 : -1,
    uploadThroughput: value ? 0 : -1,
  };
}

async function setOffline(value) {
  offline = value;
  await send("Network.emulateNetworkConditions", offlineConditions(value), session);
  for (const child of workers) {
    try {
      await send("Network.emulateNetworkConditions", offlineConditions(value), child);
    } catch {
      // Ignored: the worker's own fetches are covered when it accepts the domain.
    }
  }
}

/* ---------- page helpers ---------- */

async function evaluate(expression) {
  const result = await send("Runtime.evaluate", { expression, returnByValue: true, awaitPromise: true }, session);
  if (result.exceptionDetails) throw new Error("evaluate " + expression + ": " + result.exceptionDetails.text);
  return result.result.value;
}

async function waitFor(expression, label, timeoutMs = 30000) {
  return until(() => evaluate(expression), timeoutMs, label);
}

async function open(path) {
  await send("Page.navigate", { url: "about:blank" }, session);
  await Bun.sleep(100);
  await send("Page.navigate", { url: base + path }, session);
  await waitFor(
    'location.pathname !== "blank" && document.readyState === "complete" && document.getElementById("status") !== null',
    "the page at " + path,
  );
}

async function reload() {
  await evaluate("window.__e2eMark = 1");
  await send("Page.reload", {}, session);
  await waitFor(
    'window.__e2eMark !== 1 && document.readyState === "complete" && document.getElementById("status") !== null',
    "a reloaded page",
  );
}

async function text(selector) {
  return (await evaluate("document.querySelector(" + JSON.stringify(selector) + ").textContent")).trim();
}

async function rows() {
  return evaluate('[...document.querySelectorAll("#notes [data-text]")].map((node) => node.textContent)');
}

async function addNote(note) {
  const value = JSON.stringify(note);
  return evaluate(
    "(() => { const field = document.getElementById(\"new-note\"); field.value = " +
      value +
      "; field.dispatchEvent(new Event(\"input\")); document.getElementById(\"add\").click(); return true; })()",
  );
}

async function clickRow(note) {
  const value = JSON.stringify(note);
  const clicked = await evaluate(
    "(() => { for (const node of document.querySelectorAll(\"#notes [data-text]\")) { if (node.textContent === " +
      value +
      ") { node.click(); return true; } } return false; })()",
  );
  check("the row for " + value + " is on screen", clicked === true);
}

async function clickToggle(note) {
  const value = JSON.stringify(note);
  const clicked = await evaluate(
    "(() => { for (const li of document.querySelectorAll(\"#notes > li\")) { const text = li.querySelector(\"[data-text]\"); if (text && text.textContent === " +
      value +
      ") { li.querySelector(\"[data-toggle]\").click(); return true; } } return false; })()",
  );
  check("the Done button of " + value + " is on screen", clicked === true);
}

async function isPending(note) {
  const value = JSON.stringify(note);
  return evaluate(
    "(() => { for (const li of document.querySelectorAll(\"#notes > li\")) { const text = li.querySelector(\"[data-text]\"); const pending = li.querySelector(\"[data-pending]\"); if (text && text.textContent === " +
      value +
      ") return pending !== null && !pending.hidden; } return false; })()",
  );
}

/** How many page loads reached the server: one line each in its request log. */
async function pageLoads() {
  const log = Bun.file(work + "/serve.log");
  if (!(await log.exists())) return 0;
  return ((await log.text()).match(/^GET \/ /gm) ?? []).length;
}

/* ---------- the scenario ---------- */

try {
  // 1. An unpaired page.
  await open("/");
  await waitFor('document.getElementById("status").textContent.trim() === "Not paired"', "the unpaired status");
  check("1. status says not paired", (await text("#status")) === "Not paired", await text("#status"));
  check("1. the pair panel is visible", await evaluate('!document.getElementById("pair").hidden'));
  check("1. the list is empty", (await rows()).length === 0);
  guard("1");
  console.log("step 1: unpaired page OK");

  // 2. Pairing by the link the QR code carries.
  await open("/#pair=" + firstCode);
  await waitFor('document.getElementById("status").textContent.trim() === "Synced"', "the paired status");
  check("2. the notice names the device", (await text("#notice")).includes("Paired as e2e"), await text("#notice"));
  check("2. the fragment is gone", (await evaluate('location.hash === "" && location.href === ' + JSON.stringify(base + "/"))));
  await until(() => deviceList().some((device) => device.name === "e2e" && device.lastSeenMs !== null), 15000, "e2e in device list");
  guard("2");
  console.log("step 2: paired by link OK");

  // 3. A note typed on the page.
  const typed = "typed on the page";
  await addNote(typed);
  await waitFor('[...document.querySelectorAll("#notes [data-text]")].some((node) => node.textContent === ' + JSON.stringify(typed) + ")", "the typed note");
  await until(() => noteList().some((note) => note.text === typed && note.origin === "e2e"), 20000, "the typed note on the server");
  guard("3");
  console.log("step 3: note from the page OK");

  // 4. A note from the command line reaches the page.
  cli("add", "from the cli");
  await reload();
  await waitFor('[...document.querySelectorAll("#notes [data-text]")].some((node) => node.textContent === "from the cli")', "the cli note on the page");
  guard("4");
  console.log("step 4: note from the cli OK");

  // 5. Edit, mark done, delete with the confirmation step.
  const edited = "typed and edited";
  await clickRow(typed);
  await waitFor('document.querySelector("[data-textarea]") !== null', "the editor");
  await evaluate('(() => { document.querySelector("[data-textarea]").value = ' + JSON.stringify(edited) + '; document.querySelector("[data-save]").click(); return true; })()');
  await until(() => noteList().some((note) => note.text === edited), 20000, "the edit on the server");

  await clickToggle(edited);
  await until(() => {
    const note = noteList().find((entry) => entry.text === edited);
    return note !== undefined && note.handledMs !== null;
  }, 20000, "the handled mark on the server");

  await evaluate('document.getElementById("filter-all").click()');
  await waitFor('[...document.querySelectorAll("#notes [data-text]")].some((node) => node.textContent === ' + JSON.stringify(edited) + ")", "the handled note under All");
  await clickRow(edited);
  await waitFor('document.querySelector("[data-textarea]") !== null', "the editor again");
  await evaluate('document.querySelector("[data-remove]").click()');
  await waitFor('document.querySelector("[data-yes]") !== null', "the confirmation step");
  await evaluate('document.querySelector("[data-yes]").click()');
  await until(() => !noteList().some((note) => note.text === edited), 20000, "the deletion on the server");
  guard("5");
  console.log("step 5: edit, done and delete OK");

  // 6. Offline: the queue waits, the shell still opens, and nothing is lost.
  const waiting = "typed while offline";
  await setOffline(true);
  await addNote(waiting);
  await waitFor('document.getElementById("status").textContent.trim() === "Offline - 1 waiting"', "the offline status", 20000);
  check("6. the row says it is not sent yet", (await isPending(waiting)) === true);
  const shellRequests = await pageLoads();
  await reload();
  check("6. the offline reload added no page request", (await pageLoads()) === shellRequests, String(shellRequests));
  await waitFor('[...document.querySelectorAll("#notes [data-text]")].some((node) => node.textContent === ' + JSON.stringify(waiting) + ")", "the queued note after an offline reload");
  check("6. still waiting after the reload", (await text("#status")) === "Offline - 1 waiting", await text("#status"));

  await setOffline(false);
  let reached = "the page's own online trigger";
  try {
    await until(() => noteList().some((note) => note.text === waiting), 8000, "the queued note on the server");
  } catch {
    reached = "a reload";
    await reload();
    await until(() => noteList().some((note) => note.text === waiting), 20000, "the queued note on the server");
  }
  console.log("6. the queued note reached the server through " + reached);
  guard("6");
  console.log("step 6: offline queue OK");

  // 7. A revoked device is signed out but keeps what it has not sent.
  cli("device", "revoke", "e2e");
  const unsent = "queued before the revoke";
  await addNote(unsent);
  await waitFor('!document.getElementById("pair").hidden', "the pair panel after the revoke", 20000);
  check("7. status says not paired", (await text("#status")) === "Not paired", await text("#status"));
  check("7. the unsent note is still on screen", (await rows()).includes(unsent));
  check("7. and still marked not sent", (await isPending(unsent)) === true);
  guard("7");
  console.log("step 7: revoke keeps the queue OK");

  // 8. Pairing by typing the code, lowercase and without the dash.
  const second = pairingCode("e2e2");
  const typedCode = JSON.stringify(second.toLowerCase().replace("-", ""));
  await evaluate('(() => { const field = document.getElementById("pair-code"); field.value = ' + typedCode + '; field.dispatchEvent(new Event("input")); document.getElementById("pair-submit").click(); return true; })()');
  await waitFor('document.getElementById("pair").hidden && document.getElementById("status").textContent.trim() === "Synced"', "the typed pairing", 20000);
  check("8. device list has e2e2", deviceList().some((device) => device.name === "e2e2"));
  await until(() => noteList().some((note) => note.text === unsent), 20000, "the kept note after re-pairing");
  guard("8");
  console.log("step 8: typed pairing OK");

  // 9. Unpair.
  await evaluate('document.getElementById("unpair").click()');
  await waitFor('!document.getElementById("pair").hidden', "the pair panel after unpair");
  await until(() => !deviceList().some((device) => device.name === "e2e2"), 15000, "e2e2 gone from device list");
  guard("9");
  console.log("step 9: unpair OK");

  // 10. A note full of markup is text, never nodes. An unpaired page cannot sync, so this
  //     section pairs a third device first.
  const third = pairingCode("e2e3");
  await open("/#pair=" + third);
  await waitFor('document.getElementById("status").textContent.trim() === "Synced"', "the third pairing");
  const markup = '<img src=x onerror=alert(1)><script>alert(2)</script>';
  cli("add", markup);
  await reload();
  await waitFor('[...document.querySelectorAll("#notes [data-text]")].some((node) => node.textContent === ' + JSON.stringify(markup) + ")", "the markup note as text");
  check("10. no image element was made", (await evaluate('document.querySelector("img[src=x]") === null')) === true);
  check("10. still exactly one script element", (await evaluate('document.querySelectorAll("script").length === 1')) === true);
  check("10. the text is the literal string", (await rows()).includes(markup));
  guard("10");
  console.log("step 10: markup stays text OK");
} catch (error) {
  console.error(String(error.message ?? error));
  console.error("problems: " + JSON.stringify(problems));
  socket.close();
  chromium.kill("SIGKILL");
  process.exit(1);
}

guard("the whole run");
socket.close();
chromium.kill("SIGKILL");
await Bun.sleep(200);
console.log("every step held, no console error, exception or CSP report");
process.exit(0);
