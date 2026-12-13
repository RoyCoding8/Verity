import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import * as fs from "node:fs";
import { tmpdir } from "node:os";
import * as path from "node:path";
import { createInterface } from "node:readline";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { createWorkerPolicy, guardTool, selectedProvider } from "../resources/worker-policy.mjs";

const writableModes = ["tested", "formal", "unchecked"];
const bootstrap = fileURLToPath(new URL("../resources/verity-worker.ts", import.meta.url));
const policyModule = fileURLToPath(new URL("../resources/worker-policy.mjs", import.meta.url));

function fixture(t) {
  const base = fs.realpathSync.native(fs.mkdtempSync(path.join(tmpdir(), "verity-worker-")));
  t.after(() => fs.rmSync(base, { recursive: true, force: true }));
  const root = path.join(base, "tree");
  const outside = path.join(base, "tree-other");
  fs.mkdirSync(root);
  fs.mkdirSync(outside);
  const sentinel = path.join(outside, "sentinel.txt");
  fs.writeFileSync(sentinel, "outside unchanged");
  fs.writeFileSync(path.join(root, ".git"), "gitdir: outside metadata");
  return { base, root, outside, sentinel };
}

for (const mode of writableModes) {
  test(`${mode} writes nested files and reads/overwrites them through guarded operations`, async (t) => {
    const { root } = fixture(t);
    const policy = createWorkerPolicy({ mode, worktree: root });
    assert.ok(policy.allowedTools.includes("write") && policy.allowedTools.includes("edit"));
    assert.ok(policy.allowedTools.includes("bash"));
    assert.equal(policy.allowedTools.includes("powershell"), process.platform === "win32");
    const target = policy.resolve("nested/deeper/file.txt");
    await policy.operations.mkdir(path.dirname(target));
    await policy.operations.writeFile(target, "first long value");
    await policy.operations.access(target);
    assert.equal((await policy.operations.readFile(target)).toString(), "first long value");
    await policy.operations.writeFile(target, "short");
    assert.equal(fs.readFileSync(target, "utf8"), "short");
  });

  test(`${mode} rejects escapes at execution and operation boundaries without changing outside files`, async (t) => {
    const { root, outside, sentinel } = fixture(t);
    const policy = createWorkerPolicy({ mode, worktree: root });
    const write = guardTool({ execute: (_id, input) => policy.operations.writeFile(input.path, input.content) }, policy);
    const badPaths = [sentinel, path.join(outside, "new.txt"), "../tree-other/sentinel.txt",
      ".git", ".git/config", ".verity/handoffs/fake.json", "nested/.GIT/config",
      "file:stream", "NUL", "aux.txt", "COM1.log", "file.", "file ", ".git.",
      ...(process.platform === "win32" ? ["SHORT~1/file.txt"] : []),
      "C:sentinel.txt", "C:\\outside\\sentinel.txt", "\\\\host\\share\\sentinel.txt",
      "\\\\?\\C:\\sentinel.txt", "\\??\\C:\\sentinel.txt", "\\sentinel.txt", "bad\0name"];
    for (const target of badPaths) {
      await assert.rejects(async () => write.execute("test", { path: target, content: "corrupted" }), /Verity worker policy/);
      await assert.rejects(async () => policy.operations.writeFile(target, "corrupted"), /Verity worker policy/);
      await assert.rejects(async () => policy.operations.mkdir(target), /Verity worker policy/);
      await assert.rejects(async () => policy.operations.readFile(target), /Verity worker policy/);
      await assert.rejects(async () => policy.operations.access(target), /Verity worker policy/);
    }
    assert.equal(fs.readFileSync(sentinel, "utf8"), "outside unchanged");
    assert.deepEqual(fs.readdirSync(outside), ["sentinel.txt"]);
    assert.equal(fs.readFileSync(path.join(root, ".git"), "utf8"), "gitdir: outside metadata");
  });
}

test("audit has only read tools and denies every dedicated mutation, even if re-enabled", async (t) => {
  const { root, sentinel } = fixture(t);
  const policy = createWorkerPolicy({ mode: "audit" });
  assert.equal(policy.root, undefined);
  assert.deepEqual(policy.allowedTools, ["read", "grep", "find", "ls"]);
  for (const operation of Object.values(policy.operations)) {
    await assert.rejects(async () => operation(sentinel, "corrupted"), /audit/);
  }
  const tool = guardTool({ execute() { assert.fail("audit reached the stock tool"); } }, policy);
  assert.throws(() => tool.execute("test", { path: path.join(root, "new.txt") }), /audit/);
  assert.equal(fs.readFileSync(sentinel, "utf8"), "outside unchanged");
  assert.deepEqual(fs.readdirSync(root), [".git"]);
});

test("invalid roots and modes fail closed", (t) => {
  const { root, base, sentinel } = fixture(t);
  for (const mode of ["", undefined, "write", "constructor", "__proto__"]) {
    assert.throws(() => createWorkerPolicy({ mode, worktree: root }), /unknown worker mode/);
  }
  for (const worktree of [undefined, "relative", sentinel, path.join(base, "missing")]) {
    assert.throws(() => createWorkerPolicy({ mode: "tested", worktree }));
  }
});

test("controller worktree storage may be under .verity while its metadata remains protected", async (t) => {
  const { base } = fixture(t);
  const root = path.join(base, ".verity", "worktrees", "task");
  fs.mkdirSync(root, { recursive: true });
  const policy = createWorkerPolicy({ mode: "formal", worktree: root });
  await policy.operations.writeFile("code.txt", "allowed");
  assert.equal(fs.readFileSync(path.join(root, "code.txt"), "utf8"), "allowed");
  assert.throws(() => policy.resolve(".verity/controller.json"), /metadata/);
});

test("canonical native temp root and Rust Windows verbatim root select the same tree", async (t) => {
  const { root } = fixture(t);
  const runtimeRoot = process.platform === "win32" ? `\\\\?\\${root}` : fs.realpathSync.native(root);
  const policy = createWorkerPolicy({ mode: "tested", worktree: runtimeRoot });
  assert.equal(policy.root, root);
  await policy.operations.writeFile("canonical.txt", "inside canonical tree");
  assert.equal(fs.readFileSync(path.join(root, "canonical.txt"), "utf8"), "inside canonical tree");
  if (process.platform === "win32") {
    assert.throws(() => policy.resolve(`\\\\?\\${path.join(root, "canonical.txt")}`), /device/);
  }
});

test("worktree identity replacement is rejected before creating anything", async (t) => {
  const { root } = fixture(t);
  const policy = createWorkerPolicy({ mode: "unchecked", worktree: root });
  fs.renameSync(root, `${root}-original`);
  fs.mkdirSync(root);
  await assert.rejects(() => policy.operations.writeFile("new.txt", "bad"), /identity changed/);
  assert.deepEqual(fs.readdirSync(root), []);
});

for (const type of process.platform === "win32" ? ["junction", "file"] : ["dir", "file"]) {
  test(`${type} links cannot redirect tools or define a worktree`, async (t) => {
    const { root, outside, sentinel } = fixture(t);
    const link = path.join(root, "linked");
    try {
      fs.symlinkSync(type === "file" ? sentinel : outside, link, type);
    } catch (error) {
      if (type === "file" && process.platform === "win32" && error.code === "EPERM") {
        t.skip("Windows file symlinks require Developer Mode or symlink privilege");
        return;
      }
      throw error;
    }
    const policy = createWorkerPolicy({ mode: "tested", worktree: root });
    const target = type === "file" ? link : path.join(link, "sentinel.txt");
    await assert.rejects(() => policy.operations.writeFile(target, "corrupted"), /symlink or junction/);
    await assert.rejects(() => policy.operations.readFile(target), /symlink or junction/);
    await assert.rejects(() => policy.operations.mkdir(type === "file" ? link : path.join(link, "new")), /symlink or junction/);
    assert.throws(() => createWorkerPolicy({ mode: "formal", worktree: link }), /symlink or junction/);
    assert.equal(fs.readFileSync(sentinel, "utf8"), "outside unchanged");
    assert.deepEqual(fs.readdirSync(outside), ["sentinel.txt"]);
  });
}

test("hardlinks cannot expose external inodes to edit/read/write operations", async (t) => {
  const { root, sentinel } = fixture(t);
  const target = path.join(root, "hardlinked.txt");
  fs.linkSync(sentinel, target);
  const policy = createWorkerPolicy({ mode: "unchecked", worktree: root });
  for (const operation of [policy.operations.writeFile, policy.operations.readFile, policy.operations.access]) {
    await assert.rejects(() => operation(target, "corrupted"), /hardlink/);
  }
  assert.equal(fs.readFileSync(sentinel, "utf8"), "outside unchanged");
});

test("filesystem boundary catches a directory replaced after execution validation", async (t) => {
  const { root, outside, sentinel } = fixture(t);
  const policy = createWorkerPolicy({ mode: "formal", worktree: root });
  const dir = path.join(root, "nested");
  fs.mkdirSync(dir);
  const tool = guardTool({ async execute(_id, input) {
    fs.rmdirSync(dir);
    fs.symlinkSync(outside, dir, process.platform === "win32" ? "junction" : "dir");
    await policy.operations.writeFile(input.path, input.content);
  } }, policy);
  await assert.rejects(() => tool.execute("test", { path: "nested/sentinel.txt", content: "corrupted" }), /symlink or junction/);
  assert.equal(fs.readFileSync(sentinel, "utf8"), "outside unchanged");
});

test("execution pins the root despite mutable context or mutated tool-call input", async (t) => {
  const { root, outside, sentinel } = fixture(t);
  const policy = createWorkerPolicy({ mode: "tested", worktree: root });
  const tool = guardTool({ async execute(_id, input, _signal, _onUpdate, ctx) {
    await policy.operations.writeFile(path.resolve(ctx.cwd, input.path), input.content);
  } }, policy);
  await tool.execute("test", { path: "sentinel.txt", content: "inside" }, undefined, undefined, { cwd: outside });
  assert.equal(fs.readFileSync(path.join(root, "sentinel.txt"), "utf8"), "inside");
  const input = { path: "safe.txt", content: "corrupted" };
  input.path = sentinel;
  await assert.rejects(async () => tool.execute("test", input), /outside assigned/);
  assert.equal(fs.readFileSync(sentinel, "utf8"), "outside unchanged");
});

const providerEntry = { id: "selected", name: "Selected", api: "openai_compatible",
  base_url: "http://127.0.0.1:11434/v1", models: [" fixture ", "fixture", "", 7] };

test("only selected provider is registered with desktop-compatible models/API and local key fallback", () => {
  assert.equal(selectedProvider({}), undefined);
  const provider = selectedProvider({ VERITY_DESKTOP_PROVIDERS: JSON.stringify([providerEntry]) });
  assert.equal(provider.id, "selected");
  assert.equal(provider.config.api, "openai-completions");
  assert.equal(provider.config.apiKey, "verity-no-key");
  assert.deepEqual(provider.config.models, [{ id: "fixture", name: "fixture", reasoning: true,
    input: ["text", "image"], cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 }, contextWindow: 128000, maxTokens: 16384 }]);
  for (const [overrides, contextWindow, maxTokens, reasoning, input] of [
    [{ context_window: 1000000, max_tokens: 65536, reasoning: false, image_input: false }, 1000000, 65536, false, ["text"]],
    [{ context_window: 8192 }, 8192, 8192, true, ["text", "image"]],
  ]) {
    const configured = selectedProvider({ VERITY_DESKTOP_PROVIDERS: JSON.stringify([
      { ...providerEntry, model_overrides: { fixture: overrides } },
    ]) }).config.models[0];
    assert.deepEqual({ contextWindow: configured.contextWindow, maxTokens: configured.maxTokens,
      reasoning: configured.reasoning, input: configured.input }, { contextWindow, maxTokens, reasoning, input });
  }
  const remote = { ...providerEntry, base_url: "https://example.invalid/v1", api_key_env: "VERITY_DESKTOP_KEY_SELECTED" };
  const selected = selectedProvider({ VERITY_DESKTOP_PROVIDERS: JSON.stringify([remote]), VERITY_DESKTOP_KEY_SELECTED: "fixture-only" });
  assert.equal(selected.config.apiKey, "$VERITY_DESKTOP_KEY_SELECTED");
  for (const [api, expected] of [["anthropic", "anthropic-messages"], ["google", "google-generative-ai"], ["openai-responses", "openai-responses"]]) {
    assert.equal(selectedProvider({ VERITY_DESKTOP_PROVIDERS: JSON.stringify([{ ...providerEntry, api }]) }).config.api, expected);
  }
});

test("malformed/multiple providers and absent or unrelated credentials fail closed", () => {
  const bad = ["{", "{}", "null", JSON.stringify([providerEntry, providerEntry]), "[null]",
    JSON.stringify([{ ...providerEntry, models: [] }]),
    JSON.stringify([{ ...providerEntry, base_url: "https://example.invalid" }]),
    JSON.stringify([{ ...providerEntry, api_key_env: "VERITY_DESKTOP_KEY_SELECTED" }]),
    JSON.stringify([{ ...providerEntry, api_key_env: "OTHER_KEY" }])];
  for (const settings of [{ context_window: 0 }, { max_tokens: 0 }, { context_window: -1 },
    { max_tokens: 1.5 }, { context_window: 4294967296 }, { context_window: 8192, max_tokens: 8193 },
    { reasoning: "yes" }, { image_input: 1 }]) {
    bad.push(JSON.stringify([{ ...providerEntry, model_overrides: { fixture: settings } }]));
  }
  for (const raw of bad) assert.throws(() => selectedProvider({ VERITY_DESKTOP_PROVIDERS: raw, OTHER_KEY: "fixture-only" }));
});

test("model_overrides match shared parity fixture corpus", () => {
  const fixturePath = fileURLToPath(
    new URL("../../verity-core/tests/fixtures/model-overrides-parity.json", import.meta.url),
  );
  const { cases } = JSON.parse(fs.readFileSync(fixturePath, "utf8"));
  assert.ok(cases.length > 0);
  for (const c of cases) {
    const entry = { ...providerEntry, models: c.models };
    if (Object.hasOwn(c, "model_overrides")) entry.model_overrides = c.model_overrides;
    const raw = JSON.stringify([entry]);
    if (c.valid) {
      const provider = selectedProvider({ VERITY_DESKTOP_PROVIDERS: raw });
      assert.deepEqual(
        provider.config.models.map((m) => ({
          id: m.id,
          context_window: m.contextWindow,
          max_tokens: m.maxTokens,
          reasoning: m.reasoning,
          image_input: m.input.includes("image"),
        })),
        c.expected,
        c.name,
      );
    } else {
      assert.throws(() => selectedProvider({ VERITY_DESKTOP_PROVIDERS: raw }), c.name);
    }
  }
});

function findPi() {
  if (process.env.VERITY_PI_CLI) return process.env.VERITY_PI_CLI;
  for (const dir of (process.env.PATH || "").split(path.delimiter)) {
    for (const candidate of [path.join(dir, "node_modules/@earendil-works/pi-coding-agent/dist/cli.js"),
      path.join(dir, "../@earendil-works/pi-coding-agent/dist/cli.js")]) {
      if (fs.existsSync(candidate)) return candidate;
    }
    const executable = path.join(dir, "pi");
    if (process.platform !== "win32" && fs.existsSync(executable)) return fs.realpathSync(executable);
  }
}

const piCli = findPi();
for (const mode of ["audit", ...writableModes]) {
  test(`offline installed Pi loads ${mode} bootstrap, selected model and real stock overrides`, { timeout: 20000 }, async (t) => {
    if (!piCli) {
      assert.notEqual(process.env.VERITY_REQUIRE_PI, "1", "Install Pi or set VERITY_PI_CLI");
      t.skip("Pi unavailable; set VERITY_REQUIRE_PI=1 to require this qualification");
      return;
    }
    const { base, root, outside, sentinel } = fixture(t);
    fs.symlinkSync(outside, path.join(root, "linked-dir"), process.platform === "win32" ? "junction" : "dir");
    fs.linkSync(sentinel, path.join(root, "hardlink.txt"));
    const trusted = path.join(base, "trusted");
    fs.mkdirSync(trusted);
    fs.copyFileSync(bootstrap, path.join(trusted, "verity-worker.ts"));
    fs.copyFileSync(policyModule, path.join(trusted, "worker-policy.mjs"));
    const probe = path.join(trusted, "probe.ts");
    const resultPath = path.join(base, "result.json");
    fs.writeFileSync(probe, `
import { writeFileSync } from "node:fs";
import worker from "./verity-worker.ts";
import { createWriteToolDefinition, createEditToolDefinition } from "@earendil-works/pi-coding-agent";
export default async function probe(pi) {
  const tools = new Map();
  await worker({ ...pi, registerTool(tool) { tools.set(tool.name, tool); pi.registerTool(tool); } });
  pi.on("session_start", async (_event, ctx) => {
    const result = { active: pi.getActiveTools(), schemas: true, renderers: true, errors: [] };
    try {
      for (const stock of [createWriteToolDefinition(ctx.cwd), createEditToolDefinition(ctx.cwd)]) {
        const tool = tools.get(stock.name);
        result.schemas &&= JSON.stringify(tool.parameters) === JSON.stringify(stock.parameters);
        for (const key of ["renderCall", "renderResult"]) result.renderers &&= tool[key] === stock[key];
      }
      const context = { ...ctx, cwd: process.env.VERITY_TEST_OUTSIDE };
      if (process.env.VERITY_WORKER_MODE !== "audit") {
        result.write = await tools.get("write").execute("write", { path: "nested/file.txt", content: "before" }, undefined, undefined, context);
        result.edit = await tools.get("edit").execute("edit", { path: "nested/file.txt", edits: [{ oldText: "before", newText: "after" }] }, undefined, undefined, context);
      }
      for (const target of [process.env.VERITY_TEST_SENTINEL, "../tree-other/sentinel.txt", ".git",
        ".verity/evidence.json", "linked-dir/sentinel.txt", "hardlink.txt", "file:stream"]) {
        for (const name of ["write", "edit"]) {
          try {
            const input = name === "write" ? { path: target, content: "corrupted" }
              : { path: target, edits: [{ oldText: "outside unchanged", newText: "corrupted" }] };
            await tools.get(name).execute("escape", input, undefined, undefined, context);
            result.errors.push("UNEXPECTED SUCCESS");
          } catch (error) { result.errors.push(String(error)); }
        }
      }
    } catch (error) { result.failure = String(error); }
    writeFileSync(process.env.VERITY_TEST_RESULT, JSON.stringify(result));
  });
}

`);
    const child = spawn(process.execPath, [piCli, "--mode", "rpc", "--offline", "--no-session", "--no-extensions",
      "--no-skills", "--no-prompt-templates", "--no-themes", "--provider", "selected", "--model", "fixture", "--thinking", "medium", "-e", probe], {
      cwd: root, env: { PATH: process.env.PATH, SystemRoot: process.env.SystemRoot, HOME: base, USERPROFILE: base,
        TEMP: base, TMP: base, PI_CODING_AGENT_DIR: path.join(base, "agent"), PI_OFFLINE: "1",
        VERITY_WORKER_MODE: mode, VERITY_WORKTREE: mode === "audit" ? "" : process.platform === "win32" ? `\\\\?\\${root}` : root,
        VERITY_DESKTOP_PROVIDERS: JSON.stringify([{ ...providerEntry,
          model_overrides: { fixture: { context_window: 1000000, max_tokens: 65536, image_input: false } },
        }]), VERITY_TEST_RESULT: resultPath,
        VERITY_TEST_OUTSIDE: outside, VERITY_TEST_SENTINEL: sentinel },
    });
    let stderr = "";
    child.stderr.setEncoding("utf8").on("data", (chunk) => { stderr = (stderr + chunk).slice(-12000); });
    child.stdin.on("error", () => {});
    const closed = new Promise((resolve) => child.once("close", resolve));
    const lines = createInterface({ input: child.stdout });
    const response = new Promise((resolve, reject) => {
      child.once("error", reject);
      child.once("close", (code) => reject(new Error(`Pi exited ${code}: ${stderr}`)));
      lines.on("line", (line) => {
        try { const value = JSON.parse(line); if (value.id === "state") resolve(value); } catch {}
      });
    });
    const timeout = setTimeout(() => child.kill(), 15000);
    try {
      child.stdin.write(JSON.stringify({ type: "get_state", id: "state" }) + "\n");
      const reply = await response;
      assert.equal(reply.success, true, JSON.stringify(reply));
      assert.equal(reply.data.model.provider, "selected");
      assert.equal(reply.data.model.id, "fixture");
      assert.equal(reply.data.model.contextWindow, 1000000);
      assert.equal(reply.data.model.maxTokens, 65536);
      assert.deepEqual(reply.data.model.input, ["text"]);
      assert.equal(reply.data.thinkingLevel, "medium");
      assert.ok(fs.existsSync(resultPath), stderr);
      const result = JSON.parse(fs.readFileSync(resultPath, "utf8"));
      assert.equal(result.failure, undefined, JSON.stringify(result));
      assert.equal(result.schemas, true);
      assert.equal(result.renderers, true);
      assert.equal(result.errors.length, 14);
      assert.ok(result.errors.every((error) => error.includes("Verity worker policy")), JSON.stringify(result));
      assert.equal(result.active.some((name) => name.startsWith("verity_")), false);
      if (mode === "audit") {
        assert.deepEqual(result.active.toSorted(), ["find", "grep", "ls", "read"]);
        assert.deepEqual(fs.readdirSync(root).sort(), [".git", "hardlink.txt", "linked-dir"]);
      } else {
        assert.ok(result.active.includes("write") && result.active.includes("edit"));
        assert.ok(result.active.includes("bash"));
        assert.equal(result.active.includes("powershell"), process.platform === "win32");
        assert.equal(fs.readFileSync(path.join(root, "nested/file.txt"), "utf8"), "after");
        assert.match(result.write.content[0].text, /Successfully wrote/);
        assert.match(result.edit.details.patch, /^-before$/m);
        assert.match(result.edit.details.patch, /^\+after$/m);
      }
      assert.equal(fs.readFileSync(sentinel, "utf8"), "outside unchanged");
    } finally {
      clearTimeout(timeout);
      lines.close();
      child.kill();
      await closed;
    }
  });
}


test("offline Pi terminates on invalid worker/provider configuration or a missing policy module", { timeout: 30000 }, async (t) => {
  if (!piCli) {
    assert.notEqual(process.env.VERITY_REQUIRE_PI, "1", "Install Pi or set VERITY_PI_CLI");
    t.skip("Pi unavailable; set VERITY_REQUIRE_PI=1 to require this qualification");
    return;
  }
  const { base, root } = fixture(t);
  for (const failure of ["mode", "provider", "missing-module"]) {
    const trusted = path.join(base, failure);
    fs.mkdirSync(trusted);
    fs.copyFileSync(bootstrap, path.join(trusted, "verity-worker.ts"));
    if (failure !== "missing-module") fs.copyFileSync(policyModule, path.join(trusted, "worker-policy.mjs"));
    const child = spawn(process.execPath, [piCli, "--mode", "rpc", "--offline", "--no-session", "--no-extensions",
      "--no-skills", "--no-prompt-templates", "--no-themes", "-e", path.join(trusted, "verity-worker.ts")], {
      cwd: root, env: { PATH: process.env.PATH, SystemRoot: process.env.SystemRoot, HOME: base, USERPROFILE: base,
        TEMP: base, TMP: base, PI_CODING_AGENT_DIR: path.join(base, "agent"), PI_OFFLINE: "1",
        VERITY_WORKER_MODE: failure === "mode" ? "invalid" : "tested", VERITY_WORKTREE: root,
        VERITY_DESKTOP_PROVIDERS: failure === "provider" ? "{}" : "[]" },
    });
    let stderr = "";
    child.stderr.setEncoding("utf8").on("data", (chunk) => { stderr = (stderr + chunk).slice(-12000); });
    child.stdin.on("error", () => {});
    const closed = new Promise((resolve, reject) => { child.once("close", resolve); child.once("error", reject); });
    const timeout = setTimeout(() => child.kill(), 8000);
    try {
      assert.equal(await closed, 78, `${failure}: ${stderr}`);
      assert.match(stderr, /Verity worker bootstrap rejected configuration/);
      assert.deepEqual(fs.readdirSync(root), [".git"]);
    } finally {
      clearTimeout(timeout);
      child.kill();
      await closed;
    }
  }
});
