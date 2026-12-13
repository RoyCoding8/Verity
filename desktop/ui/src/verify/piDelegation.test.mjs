import assert from "node:assert/strict";
import { createRequire } from "node:module";
import { existsSync, realpathSync, readFileSync } from "node:fs";
import path from "node:path";
import * as fsPromises from "node:fs/promises";
import * as os from "node:os";
import { getEventListeners } from "node:events";
import { test } from "node:test";
import ts from "typescript";

const piCli = process.env.VERITY_PI_CLI || (process.env.PATH || "").split(path.delimiter).flatMap(dir => [
  path.join(dir, "../@earendil-works/pi-coding-agent/dist/cli.js"),
  path.join(dir, "node_modules/@earendil-works/pi-coding-agent/dist/cli.js"),
  ...(process.platform !== "win32" && existsSync(path.join(dir, "pi")) ? [realpathSync(path.join(dir, "pi"))] : []),
]).find(existsSync);
assert.ok(piCli, "Install Pi or set VERITY_PI_CLI");
const piRequire = createRequire(process.env.VERITY_PI_PACKAGE || piCli);
const { Type } = piRequire("typebox");
const { Value } = piRequire("typebox/value");
const source = readFileSync(new URL("../../../src-tauri/resources/verity-extension.ts", import.meta.url), "utf8");
const compiled = ts.transpileModule(source, { compilerOptions: { module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2022 } }).outputText;
let requestDeadline;
function loadExtension(files = fsPromises) {
  const exports = {};
  new Function("exports", "require", "setTimeout", compiled)(exports, name => {
    if (name === "node:path") return path;
    if (name === "node:fs/promises") return files;
    if (name === "node:os") return os;
    if (name === "typebox") return { Type };
    if (name === "@earendil-works/pi-coding-agent") return { truncateTail: content => ({ content }) };
    throw new Error(`Unexpected extension dependency ${name}`);
  }, (callback, delay) => {
    if (delay >= 120_000) requestDeadline = callback;
    return setTimeout(callback, delay);
  });
  return exports;
}
const exports = loadExtension();

test("relative repositories resolve once against the Pi context for every tool", async () => {
  const saved = process.env.VERITY_MCP_BIN;
  process.env.VERITY_MCP_BIN = path.resolve("fixture-verity-cli");
  try {
    const tools = new Map();
    const calls = [];
    exports.default({
      registerTool: tool => tools.set(tool.name, tool), on() {}, getThinkingLevel: () => "high",
      async exec(_binary, args, options) {
        calls.push({ args, options });
        if (args[0] === "delegate") {
          const request = JSON.parse(readFileSync(args[1].slice(1), "utf8"));
          assert.equal(request.repo_path, options.cwd);
          return { code: 0, stdout: JSON.stringify({ schema_version: 1, task_id: "relative", mode: "audit", lifecycle: "completed", checking: "not_checked", reason: "Done" }), stderr: "" };
        }
        return { code: 0, stdout: args[0] === "results" ? "[]" : "{}", stderr: "" };
      },
    });
    const ctx = { cwd: path.resolve("pi session"), model: { provider: "p", id: "m" } };
    for (const repo of ["child repo", "../sibling repo", path.resolve("absolute repo")]) {
      const expected = path.resolve(ctx.cwd, repo);
      await tools.get("verity_delegate").execute("id", { repo_path: repo, task_id: "relative", goal: "Goal", timeout_secs: 1, max_tool_calls: 1, mode: { kind: "audit" } }, undefined, undefined, ctx);
      assert.equal(calls.at(-1).options.cwd, expected);
      for (const name of ["verity_cancel", "verity_cleanup", "verity_list_results"]) {
        await tools.get(name).execute("id", { repo_path: repo, task_id: "relative", expected_candidate: "b".repeat(40) }, undefined, undefined, ctx);
        assert.equal(calls.at(-1).args[1], expected);
        assert.equal(calls.at(-1).options.cwd, expected);
      }
    }
  } finally {
    if (saved === undefined) delete process.env.VERITY_MCP_BIN;
    else process.env.VERITY_MCP_BIN = saved;
  }
});

test("request cleanup preserves write failures and reports real unlink failures", async () => {
  const saved = process.env.VERITY_MCP_BIN;
  process.env.VERITY_MCP_BIN = path.resolve("fixture-verity-cli");
  try {
    for (const failure of ["write", "unlink"]) {
      const tools = new Map();
      const expected = Object.assign(new Error(`${failure} denied`), { code: "EACCES" });
      let directory;
      const files = {
        ...fsPromises,
        async mkdtemp(prefix) { directory = await fsPromises.mkdtemp(prefix); return directory; },
        async writeFile(...args) { if (failure === "write") throw expected; return fsPromises.writeFile(...args); },
        async unlink(file) { await fsPromises.unlink(file); if (failure === "unlink") throw expected; },
      };
      loadExtension(files).default({
        registerTool: tool => tools.set(tool.name, tool), on() {}, getThinkingLevel: () => "high",
        async exec() { return { code: 0, stdout: "{}", stderr: "" }; },
      });
      try {
        await assert.rejects(tools.get("verity_delegate").execute("id", { task_id: "fixture", goal: "Goal", timeout_secs: 1, max_tool_calls: 1, mode: { kind: "audit" } }, undefined, undefined, { cwd: path.resolve("repo"), model: { provider: "p", id: "m" } }), error => error === expected);
        assert.equal(existsSync(directory), false);
      } finally {
        if (directory) await fsPromises.rm(directory, { recursive: true, force: true });
      }
    }
  } finally {
    if (saved === undefined) delete process.env.VERITY_MCP_BIN;
    else process.env.VERITY_MCP_BIN = saved;
  }
});

test("production tools use one structured CLI request and the actual Pi selection", async () => {
  const saved = { ...process.env };
  try {
    process.env.VERITY_MCP_BIN = path.resolve("fixture-verity-cli");
    delete process.env.VERITY_MCP_ERROR;
    delete process.env.VERITY_DISABLE_SUBAGENT_TOOLS;
    delete process.env.VERITY_DESKTOP_PROVIDERS;
    const tools = new Map();
    const events = new Map();
    const calls = [];
    let active = ["read", "edit", "write"];
    let code = 0;
    let stdout = "";
    let executionError;
    const pi = {
      registerTool(tool) { tools.set(tool.name, tool); active.push(tool.name); },
      on(name, handler) { events.set(name, handler); },
      getActiveTools: () => active, setActiveTools(next) { active = next; },
      getThinkingLevel: () => "high",
      async exec(binary, args, options) {
        calls.push({ binary, args, options, request: args[0] === "delegate" ? JSON.parse(readFileSync(args[1].slice(1), "utf8")) : undefined });
        if (args[0] === "delegate" && executionError) throw executionError;
        return args.length === 0 ? { code: 2, stdout: "Verity 1\n  verity delegate <request>\n  verity results <repo>\n  verity cleanup <repo>", stderr: "" }
          : { code, stdout, stderr: "", killed: false };
      },
    };
    exports.default(pi);
    const names = ["verity_cancel", "verity_cleanup", "verity_delegate", "verity_list_results"];
    assert.deepEqual([...tools.keys()].sort(), names);
    const statuses = [];
    const ctx = { cwd: path.resolve("repo with spaces"), model: { provider: "chosen-provider", id: "selected-model" }, ui: {
      setStatus: (...args) => statuses.push(args), notify: (...args) => statuses.push(args),
    } };
    await events.get("session_start")({}, ctx);
    assert.deepEqual(active.filter(name => name.startsWith("verity_")).sort(), names);
    assert.deepEqual(active.filter(name => !name.startsWith("verity_")), ["read", "edit", "write"]);
    const delegate = tools.get("verity_delegate");
    const workspace = { base_ref: "HEAD", write_scope: ["src"], forbidden: [] };
    const modes = [
      { kind: "audit" },
      { kind: "tested", ...workspace, acceptance: "Acceptance", checks: [{ id: "node", language: "javascript", adapter: "node", project_dir: ".", targets: ["test.js"], protected_paths: ["package.json"] }] },
      { kind: "formal", ...workspace, contract: { identity: "contract", checks: [{ id: "proof", adapter: "lean", project_dir: ".", targets: ["Proof.lean"], obligations: [{ name: "proof", statement: "True" }], artifacts: [{ path: "Proof.lean", content: "proof".repeat(15_000) }], scope: "model", assumptions: [], bounds: [], allowed_axioms: [] }] } },
      { kind: "unchecked", ...workspace, exception_reason: "Unsupported checker" },
    ];
    for (const mode of modes) {
      const params = { task_id: "fixture", goal: "A goal with spaces and $()", timeout_secs: 9, max_tool_calls: 3, mode };
      assert.equal(Value.Check(delegate.parameters, params), true);
      const result = { schema_version: 1, lifecycle: "completed", checking: mode.kind === "audit" || mode.kind === "unchecked" ? "not_checked" : "passed", task_id: "fixture", mode: mode.kind, reason: "Runtime verdict", worktree_path: mode.kind === "audit" ? null : "C:/actual/worktree", candidate_commit: "b".repeat(40), evidence: ["runtime.json"], checks: [{ id: "required", case_ids: ["retained case identity"] }] };
      stdout = JSON.stringify(result);
      const updates = [];
      const returned = await delegate.execute("id", params, undefined, update => updates.push(update), ctx);
      const call = calls.at(-1);
      assert.equal(call.args.length, 2);
      assert.equal(call.args[0], "delegate");
      assert.ok(call.args.join(" ").length < 32_768);
      assert.ok(call.args[1].startsWith("@"));
      assert.equal(existsSync(call.args[1].slice(1)), false);
      assert.equal(call.options.signal, undefined);
      assert.equal(call.options.timeout, undefined);
      const request = call.request;
      assert.deepEqual(request.execution, { provider: "chosen-provider", model: "selected-model", thinking: "high", timeout_secs: 9, max_tool_calls: 3 });
      assert.deepEqual(request.mode, mode);
      assert.equal(request.repo_path, ctx.cwd);
      assert.equal(request.goal, params.goal);
      assert.deepEqual(returned.details.result, result);
      assert.deepEqual(updates.at(-1).details.result, result);
      for (const text of [returned.content[0].text, updates.at(-1).content[0].text]) {
        const projected = JSON.parse(text);
        assert.equal(projected.lifecycle, "completed");
        assert.equal(projected.reason, undefined);
        assert.equal(projected.worktree_path, undefined);
        assert.equal(projected.evidence, undefined);
        assert.equal(text.includes("Runtime verdict"), false);
        assert.equal(text.includes("C:/actual/worktree"), false);
        assert.equal(text.includes("runtime.json"), false);
      }
    }
    const params = { task_id: "fixture", goal: "Goal", timeout_secs: 9, max_tool_calls: 3, mode: { kind: "audit" } };
    executionError = new Error("Controller could not start");
    await assert.rejects(delegate.execute("id", params, undefined, undefined, ctx), /Controller could not start/);
    assert.equal(existsSync(calls.at(-1).args[1].slice(1)), false);
    executionError = undefined;
    stdout = JSON.stringify({ schema_version: 1, task_id: "fixture", mode: "tested", lifecycle: "completed", checking: "not_checked", reason: "Unchecked checked work" });
    await assert.rejects(delegate.execute("id", { ...params, mode: modes[1] }, undefined, undefined, ctx), /invalid delegation identity/);
    assert.equal(Value.Check(delegate.parameters, { ...params, mode: { kind: "unknown" } }), false);
    assert.equal(Value.Check(delegate.parameters, { ...params, mode: { kind: "unchecked", ...workspace, exception_reason: "" } }), false);
    assert.equal(Value.Check(delegate.parameters, { ...params, mode: { ...modes[1], checks: [{ ...modes[1].checks[0], command: "echo success" }] } }), false);
    stdout = "not JSON";
    await assert.rejects(delegate.execute("id", params, undefined, undefined, ctx), /malformed JSON/);
    stdout = JSON.stringify({ task_id: "other", mode: "audit", reason: "Fake" });
    await assert.rejects(delegate.execute("id", params, undefined, undefined, ctx), /invalid delegation identity/);
    code = 1; stdout = JSON.stringify({ schema_version: 1, task_id: "fixture", mode: "audit", lifecycle: "failed", checking: "not_checked", reason: "Runtime failure", evidence: ["worker-stderr.log"] });
    const retainedFailure = await delegate.execute("id", params, undefined, undefined, ctx);
    assert.equal(retainedFailure.isError, true);
    assert.equal(retainedFailure.details.result.reason, "Runtime failure");
    assert.deepEqual(retainedFailure.details.result.evidence, ["worker-stderr.log"]);
    code = 2; stdout = "invalid task id";
    const failure = await delegate.execute("id", params, undefined, undefined, ctx);
    assert.equal(failure.isError, true);
    assert.equal(failure.details.verdictAvailable, false);
    await assert.rejects(delegate.execute("id", params, undefined, undefined, { ...ctx, model: undefined }), /Select a provider/);
    code = 0; stdout = "[]";
    await tools.get("verity_list_results").execute("id", {}, undefined, undefined, ctx);
    assert.deepEqual(calls.at(-1).args, ["results", ctx.cwd]);
    stdout = '{"cleaned":true}';
    await tools.get("verity_cleanup").execute("id", { task_id: "fixture", expected_candidate: "b".repeat(40) }, undefined, undefined, ctx);
    assert.deepEqual(calls.at(-1).args, ["cleanup", ctx.cwd, "fixture", "b".repeat(40)]);
    stdout = '{"status":"cancellation_requested"}';
    const cancelled = await tools.get("verity_cancel").execute("id", { task_id: "fixture" }, undefined, undefined, ctx);
    assert.deepEqual(calls.at(-1).args, ["cancel", ctx.cwd, "fixture"]);
    assert.equal(cancelled.details.cancellationRequested, true);
    assert.equal(calls.at(-1).options.signal, undefined);
  } finally {
    for (const key of Object.keys(process.env)) if (!(key in saved)) delete process.env[key];
    Object.assign(process.env, saved);
  }
});

test("abort and deadline reach durable cancellation across reservation races and retain the controller result", async () => {
  const saved = { ...process.env };
  try {
    process.env.VERITY_MCP_BIN = path.resolve("fixture-verity-cli");
    delete process.env.VERITY_DISABLE_SUBAGENT_TOOLS;
    const tools = new Map();
    for (const trigger of ["before", "during", "deadline"]) {
      const abort = new AbortController();
      if (trigger === "before") abort.abort();
      let complete;
      let launched;
      const started = new Promise(resolve => { launched = resolve; });
      const running = new Promise(resolve => { complete = resolve; });
      let attempts = 0;
      let requestFile;
      const result = { schema_version: 1, task_id: "cancel-fixture", mode: "audit", lifecycle: "cancelled", checking: "not_checked", reason: "cancelled", evidence: ["worker.stderr"] };
      exports.default({
        registerTool: tool => tools.set(tool.name, tool), on() {}, getThinkingLevel: () => "high",
        async exec(_binary, args, options) {
          if (args[0] === "delegate") {
            assert.equal(options.signal, undefined);
            assert.equal(options.timeout, undefined);
            requestFile = args[1].slice(1);
            assert.ok(readFileSync(requestFile, "utf8").includes("cancel-fixture"));
            launched();
            return running;
          }
          assert.deepEqual(args, ["cancel", path.resolve("repo"), "cancel-fixture"]);
          if (++attempts === 1) return { code: 1, stdout: "", stderr: "task is not active" };
          complete({ code: 1, killed: false, stdout: JSON.stringify(result), stderr: "" });
          return { code: 0, stdout: '{"status":"cancellation_requested"}', stderr: "" };
        },
      });
      const pending = tools.get("verity_delegate").execute("id", {
        task_id: "cancel-fixture", goal: "Cancel", timeout_secs: 1, max_tool_calls: 1, mode: { kind: "audit" },
      }, abort.signal, undefined, { cwd: path.resolve("repo"), model: { provider: "p", id: "m" } });
      await started;
      if (trigger === "deadline") requestDeadline();
      else abort.abort();
      const returned = await pending;
      assert.equal(attempts, 2);
      assert.deepEqual(returned.details.result, result);
      assert.equal(returned.isError, true);
      assert.equal(existsSync(requestFile), false);
      assert.equal(getEventListeners(abort.signal, "abort").length, 0);
    }
  } finally {
    for (const key of Object.keys(process.env)) if (!(key in saved)) delete process.env[key];
    Object.assign(process.env, saved);
  }
});

test("unavailable cancellation is reported with the eventual retained result", async () => {
  const saved = { ...process.env };
  try {
    process.env.VERITY_MCP_BIN = path.resolve("fixture-verity-cli");
    delete process.env.VERITY_DISABLE_SUBAGENT_TOOLS;
    const tools = new Map();
    let complete;
    let cancelAttempted;
    const attempted = new Promise(resolve => { cancelAttempted = resolve; });
    const result = { schema_version: 1, task_id: "fixture", mode: "audit", lifecycle: "completed", checking: "not_checked", reason: "Completed" };
    exports.default({
      registerTool: tool => tools.set(tool.name, tool), on() {}, getThinkingLevel: () => "high",
      async exec(_binary, args) {
        if (args[0] === "delegate") return new Promise(resolve => { complete = resolve; });
        cancelAttempted();
        return { code: 1, stdout: "", stderr: "cancellation unavailable" };
      },
    });
    const abort = new AbortController();
    abort.abort();
    const updates = [];
    const pending = tools.get("verity_delegate").execute("id", {
      task_id: "fixture", goal: "Goal", timeout_secs: 1, max_tool_calls: 1, mode: { kind: "audit" },
    }, abort.signal, update => updates.push(update), { cwd: path.resolve("repo"), model: { provider: "p", id: "m" } });
    await attempted;
    complete({ code: 0, killed: false, stdout: JSON.stringify(result), stderr: "" });
    const returned = await pending;
    assert.equal(returned.isError, true);
    assert.match(returned.details.cancellationError, /verity subagent failed \(error_class=cancelled, exit_code=1\)/);
    assert.doesNotMatch(returned.details.cancellationError, /cancellation unavailable/);
    assert.deepEqual(returned.details.result, result);
    assert.ok(returned.content.some(item => /Cancellation failed/.test(item.text)));
    assert.ok(updates.some(update => /Waiting for the controller/.test(update.content[0].text)));
  } finally {
    for (const key of Object.keys(process.env)) if (!(key in saved)) delete process.env[key];
    Object.assign(process.env, saved);
  }
});
