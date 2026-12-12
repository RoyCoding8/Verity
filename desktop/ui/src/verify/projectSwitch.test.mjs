import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { existsSync } from "node:fs";
import { mkdtemp, rm, writeFile } from "node:fs/promises";
import { delimiter, dirname, join, resolve } from "node:path";
import { test } from "node:test";
import { fileURLToPath, pathToFileURL } from "node:url";
import { build } from "vite";

const root = fileURLToPath(new URL("../..", import.meta.url));
const candidates = process.platform === "win32"
  ? [
      "C:/Program Files/Google/Chrome/Application/chrome.exe",
      "C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe",
    ]
  : [
      "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
      ...(process.env.PATH ?? "").split(delimiter).flatMap(dir =>
        ["chromium", "chromium-browser", "google-chrome"].map(name => join(dir, name))),
    ];
const browser = process.env.VERITY_TEST_BROWSER || candidates.find(path => existsSync(path));

test("provider settings and delegation across project switches", {
  skip: browser || process.env.CI ? false : "Install Chrome or set VERITY_TEST_BROWSER to a Chromium executable",
}, async t => {
  assert.ok(browser, "CI requires Chrome or VERITY_TEST_BROWSER pointing to a Chromium executable");
  const bundle = await build({
    root,
    logLevel: "error",
    define: { "process.env.NODE_ENV": JSON.stringify("development") },
    build: {
      write: false,
      minify: false,
      lib: {
        entry: fileURLToPath(new URL("./projectSwitch.browser.mjs", import.meta.url)),
        name: "projectSwitch",
        formats: ["iife"],
      },
    },
  });
  const [script] = [bundle].flat().flatMap(result => result.output).filter(item => item.type === "chunk");
  assert.ok(script, "Vite must emit the browser test bundle");
  const scratchParent = resolve(root, "node_modules");
  const scratch = await mkdtemp(join(scratchParent, ".project-switch-"));
  assert.equal(dirname(scratch), scratchParent);
  let child;
  let socket;
  t.after(async () => {
    if (socket?.readyState === WebSocket.OPEN) {
      socket.send(JSON.stringify({ id: 0, method: "Browser.close" }));
    }
    if (child && child.exitCode === null && child.signalCode === null) {
      const timer = setTimeout(() => child.kill("SIGKILL"), 3000);
      await once(child, "exit");
      clearTimeout(timer);
    }
    socket?.close();
    await rm(scratch, { recursive: true, force: true, maxRetries: 3 });
  });
  const page = join(scratch, "test.html");
  await writeFile(join(scratch, "test.js"), script.code);
  await writeFile(page, '<!doctype html><meta charset="utf-8"><div id="app"></div><script src="test.js"></script>');
  child = spawn(browser, [
    "--headless", "--disable-gpu", "--disable-background-networking", "--no-first-run",
    ...(process.platform === "linux" && process.env.CI ? ["--no-sandbox"] : []),
    "--remote-debugging-port=0", "--user-data-dir=" + join(scratch, "profile"), "about:blank",
  ], { windowsHide: true, stdio: ["ignore", "ignore", "pipe"] });
  let stderr = "";
  let timer;
  const stopped = new Promise((_, reject) => {
    timer = setTimeout(() => reject(new Error("Browser tests did not complete within 60 seconds\n" + stderr)), 60_000);
    child.once("error", reject);
    child.once("exit", code => reject(new Error("Browser exited before completion: " + code + "\n" + stderr)));
  });
  t.after(() => clearTimeout(timer));
  const complete = async () => {
    const endpoint = await new Promise(resolve => {
      child.stderr.on("data", chunk => {
        stderr = (stderr + chunk).slice(-16_384);
        const address = stderr.match(/DevTools listening on (ws:\/\/\S+)/)?.[1];
        if (address) resolve(address);
      });
    });
    socket = new WebSocket(endpoint);
    await once(socket, "open");
    let nextId = 1;
    const pending = new Map();
    socket.addEventListener("message", event => {
      const message = JSON.parse(event.data);
      const request = pending.get(message.id);
      if (!request) return;
      pending.delete(message.id);
      if (message.error) request.reject(new Error(JSON.stringify(message.error)));
      else request.resolve(message.result);
    });
    const send = (method, params = {}, sessionId) => new Promise((resolve, reject) => {
      const id = nextId++;
      pending.set(id, { resolve, reject });
      socket.send(JSON.stringify({ id, method, params, sessionId }));
    });
    const { targetId } = await send("Target.createTarget", { url: "about:blank" });
    const { sessionId } = await send("Target.attachToTarget", { targetId, flatten: true });
    await send("Page.enable", {}, sessionId);
    const loaded = new Promise(resolve => {
      const listener = event => {
        const message = JSON.parse(event.data);
        if (message.method === "Page.loadEventFired" && message.sessionId === sessionId) {
          socket.removeEventListener("message", listener);
          resolve();
        }
      };
      socket.addEventListener("message", listener);
    });
    await send("Page.navigate", { url: pathToFileURL(page).href }, sessionId);
    await loaded;
    const result = await send("Runtime.evaluate", {
      expression: "globalThis.__verityTestResults", awaitPromise: true, returnByValue: true,
    }, sessionId);
    assert.ok(!result.exceptionDetails, JSON.stringify(result.exceptionDetails));
    return result.result.value;
  };
  const cases = await Promise.race([complete(), stopped]);
  assert.ok(Array.isArray(cases) && cases.length > 0, "Browser must report completed test cases");
  for (const { name, error } of cases) {
    await t.test(name, () => assert.equal(error, undefined, error));
  }
});
