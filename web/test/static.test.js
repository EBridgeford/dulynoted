import { describe, expect, test } from "bun:test";

import { existsSync, readFileSync, readdirSync } from "node:fs";
import { join } from "node:path";

const WEB = new URL("..", import.meta.url).pathname;
const read = (name) => readFileSync(join(WEB, name), "utf8");

const SCRIPTS = readdirSync(WEB).filter((name) => name.endsWith(".js"));

describe("no markup injection in the page's scripts", () => {
  const banned = ["innerHTML", "outerHTML", "insertAdjacentHTML", "document.write", "eval(", "new Function"];

  test("there is at least one script to check", () => {
    expect(SCRIPTS.sort()).toEqual(["app.js", "core.js", "sw.js"]);
  });

  for (const name of SCRIPTS) {
    test(`${name} builds DOM nodes instead`, () => {
      const source = read(name);
      for (const word of banned) expect(source.includes(word)).toBe(false);
    });
  }
});

describe("index.html", () => {
  const html = read("index.html");

  test("has no inline script body", () => {
    const tags = [...html.matchAll(/<script\b([^>]*)>([\s\S]*?)<\/script>/gi)];
    expect(tags.length).toBe(1);
    for (const [, attrs, body] of tags) {
      expect(/\bsrc\s*=/.test(attrs)).toBe(true);
      expect(body.trim()).toBe("");
    }
    expect(/type\s*=\s*"module"/.test(html)).toBe(true);
    expect(/src\s*=\s*"\/app\.js"/.test(html)).toBe(true);
  });

  test("has no style attribute or style element", () => {
    expect(/\sstyle\s*=/i.test(html)).toBe(false);
    expect(/<style\b/i.test(html)).toBe(false);
  });

  test("has no on* handler attribute", () => {
    expect(/\son[a-z]+\s*=/i.test(html)).toBe(false);
  });

  test("carries the head the contract asks for", () => {
    expect(html).toContain('charset="utf-8"');
    expect(html).toContain("viewport-fit=cover");
    expect(html).not.toContain("user-scalable=no");
    expect(html).not.toContain("maximum-scale");
    expect(html).toContain("<title>dulynoted</title>");
    expect(html).toContain('name="theme-color"');
    expect(html).toContain('name="apple-mobile-web-app-capable" content="yes"');
    expect(html).toContain('name="apple-mobile-web-app-title"');
    expect(html).toContain('name="apple-mobile-web-app-status-bar-style" content="default"');
    expect(html).toContain('rel="manifest"');
    expect(html).toContain('rel="apple-touch-icon" href="/icon-180.png"');
    expect(html).toContain('rel="icon" href="/icon.svg"');
    expect(html).toContain('name="robots" content="noindex"');
    expect(html).toContain('href="/style.css"');
    expect(html).toContain('placeholder="New note - type or dictate"');
  });

  test("has the pair panel's sentence", () => {
    expect(html).toContain("On the computer run:");
    expect(html).toContain("dulynoted pair &lt;name&gt;");
    expect(html).toContain('autocapitalize="characters"');
    expect(html).toContain('autocomplete="off"');
  });
});

describe("style.css", () => {
  const css = read("style.css");

  test("is readable on a phone, light and dark, with safe areas", () => {
    expect(css).toContain("prefers-color-scheme: dark");
    expect(css).toContain("env(safe-area-inset-bottom)");
    expect(css).toContain("font-size: 17px");
    expect(css).toContain("--tap: 44px");
    expect(css).toContain("min-height: var(--tap)");
  });
});

describe("sw.js", () => {
  const sw = read("sw.js");

  test("reads the build token the server replaces", () => {
    expect(sw).toContain("__BUILD__");
    expect(sw).toContain('"dulynoted-__BUILD__"');
  });

  test("leaves the API alone", () => {
    expect(sw).toContain('url.pathname.startsWith("/api/")');
    expect(sw).toContain('url.pathname === "/healthz"');
    expect(sw).toContain('request.method !== "GET"');
  });

  test("precaches files that exist", () => {
    const list = sw.match(/const SHELL = \[([\s\S]*?)\];/);
    expect(list).not.toBeNull();
    const paths = [...list[1].matchAll(/"([^"]+)"/g)].map((match) => match[1]);
    expect(paths).toContain("/");
    for (const path of paths) {
      const file = path === "/" ? "index.html" : path.slice(1);
      expect(existsSync(join(WEB, file))).toBe(true);
    }
  });
});

describe("manifest.webmanifest", () => {
  const manifest = JSON.parse(read("manifest.webmanifest"));

  test("names the app and opens at the root", () => {
    expect(manifest.name).toBe("dulynoted");
    expect(manifest.short_name).toBe("dulynoted");
    expect(manifest.start_url).toBe("/");
    expect(manifest.scope).toBe("/");
    expect(manifest.id).toBe("/");
    expect(manifest.display).toBe("standalone");
  });

  test("lists the two icons", () => {
    const sources = manifest.icons.map((icon) => icon.src).sort();
    expect(sources).toEqual(["/icon-180.png", "/icon.svg"]);
    expect(manifest.icons.find((icon) => icon.src === "/icon-180.png").sizes).toBe("180x180");
  });
});

describe("icons", () => {
  test("the PNG is an opaque 180x180", () => {
    const bytes = readFileSync(join(WEB, "icon-180.png"));
    expect(bytes.subarray(1, 4).toString("ascii")).toBe("PNG");
    // Width and height live in the IHDR chunk, big-endian at offsets 16 and 20.
    expect(bytes.readUInt32BE(16)).toBe(180);
    expect(bytes.readUInt32BE(20)).toBe(180);
    // 8-bit truecolour: no alpha channel, so the icon is opaque.
    expect(bytes[25]).toBe(2);
    expect(read("icon.svg")).toContain("<svg");
  });
});
