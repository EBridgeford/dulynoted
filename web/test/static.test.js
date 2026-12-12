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
    test(`${name} builds DOM nodes`, () => {
      const source = read(name);
      for (const word of banned) expect(source.includes(word)).toBe(false);
    });
  }
});

describe("app.js clones the page's templates instead of writing markup", () => {
  const source = read("app.js");

  test("never creates an element", () => {
    expect(source.includes("createElement(")).toBe(false);
    expect(source.includes("createElementNS(")).toBe(false);
    expect(source.includes("cloneNode(true)")).toBe(true);
  });

  test("carries no HTML tag literals", () => {
    // Comments are prose; every line of code is what must stay free of markup.
    const code = source.replace(/\/\*[\s\S]*?\*\//g, "").replace(/^\s*\/\/.*$/gm, "");
    expect(/<[a-z]+[ >]/i.test(code)).toBe(false);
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

  test("precaches the shell", () => {
    const list = sw.match(/const SHELL = \[([\s\S]*?)\];/);
    expect(list).not.toBeNull();
    const paths = [...list[1].matchAll(/"([^"]+)"/g)].map((match) => match[1]);
    expect(paths).toContain("/");
    for (const path of paths) {
      // "/" is rendered by the Rust page, not a file in this directory.
      if (path === "/") continue;
      expect(existsSync(join(WEB, path.slice(1)))).toBe(true);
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
