import assert from "node:assert/strict";
import { spawn, spawnSync } from "node:child_process";
import { existsSync, realpathSync } from "node:fs";
import { chmod, copyFile, mkdtemp, readFile, rm, unlink, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { delimiter, join } from "node:path";
import { createInterface } from "node:readline";
import { test } from "node:test";
import { fileURLToPath } from "node:url";

const extension = fileURLToPath(
  new URL("../../../src-tauri/resources/verity-extension.ts", import.meta.url),
);
const modelOverridesParityFixture = fileURLToPath(
  new URL("../../../../crates/verity-core/tests/fixtures/model-overrides-parity.json", import.meta.url),
);
const verityTools = ["verity_cancel", "verity_cleanup", "verity_delegate", "verity_list_results"];
const host = spawnSync("rustc", ["-vV"], { encoding: "utf8" }).stdout?.match(/^host: (.+)$/m)?.[1];
assert.ok(host, "rustc must report the host target for the staged CLI test");
const stagedCli = process.env.VERITY_TEST_CLI || fileURLToPath(new URL(
  `../../../src-tauri/binaries/verity-${host}${host.includes("windows") ? ".exe" : ""}`, import.meta.url,
));
const piPackageCli = "@earendil-works/pi-coding-agent/dist/cli.js";
const piCli = process.env.VERITY_PI_CLI || (process.env.PATH || "").split(delimiter).flatMap((dir) => [
  join(dir, "..", piPackageCli), join(dir, "node_modules", piPackageCli),
  ...(process.platform !== "win32" && existsSync(join(dir, "pi")) ? [realpathSync(join(dir, "pi"))] : []),
]).find(existsSync);
assert.ok(piCli, "Install Pi or set VERITY_PI_CLI to its dist/cli.js");

async function readPiRegistration({ enabled, cliConfigured, cliPath = stagedCli, resolutionError = "", listResults = false, executeCliTool = false, recovery = false, modelOverrides }) {
  const dir = await mkdtemp(join(tmpdir(), "verity-pi-test-"));
  const probe = join(dir, "probe.ts");
  const resultPath = join(dir, "tools.json");
  const selectedCli = recovery ? join(dir, `verity${process.platform === "win32" ? ".exe" : ""}`) : cliPath;
  try {
    if (cliPath.startsWith("./")) await copyFile(stagedCli, join(dir, cliPath));
    if (listResults) {
      const initialized = spawnSync("git", ["init", "-q", dir], { encoding: "utf8" });
      assert.equal(initialized.status, 0, initialized.stderr);
    }
    await writeFile(probe, `
import { writeFileSync } from "node:fs";
import verityExtension from ${JSON.stringify(extension.replaceAll("\\", "/"))};
export default function probe(pi) {
  const tools = new Map();
  verityExtension({ ...pi, registerTool(tool) { tools.set(tool.name, tool); pi.registerTool(tool); } });
  pi.on("session_start", async (_, ctx) => {
    const result = { tools: pi.getAllTools().map(tool => tool.name), activeTools: pi.getActiveTools(),
      delegateSchema: tools.get("verity_delegate")?.parameters };
    if (${Boolean(listResults)}) {
      try {
        result.listing = await tools.get("verity_list_results").execute("test", {}, undefined, undefined, ctx);
      } catch (error) {
        result.error = String(error);
      }
    }
    if (${executeCliTool}) {
      result.execution = await tools.get("verity_delegate").execute("test", {
        task_id: "../invalid", mode: { kind: "audit" }, timeout_secs: 1, max_tool_calls: 1, goal: "CLI boundary test",
      }, undefined, undefined, ctx);
    }
    writeFileSync(process.env.VERITY_TEST_TOOL_RESULT, JSON.stringify(result));
  });
}
`);
    const child = spawn(process.execPath, [piCli, "--mode", "rpc", "--offline", "--no-session",
      "--no-extensions", "--no-skills", "--no-prompt-templates", "--no-themes",
      "-e", probe], {
      cwd: dir,
      env: {
        PATH: process.env.PATH,
        SystemRoot: process.env.SystemRoot,
        HOME: dir,
        USERPROFILE: dir,
        TEMP: dir,
        TMP: dir,
        PI_CODING_AGENT_DIR: join(dir, "agent"),
        PI_OFFLINE: "1",
        VERITY_TEST_TOOL_RESULT: resultPath,
        VERITY_MCP_BIN: cliConfigured ? selectedCli : "",
        VERITY_MCP_ERROR: resolutionError,
        VERITY_DISABLE_SUBAGENT_TOOLS: enabled ? "0" : "1",
        VERITY_DESKTOP_PROVIDERS: JSON.stringify([{
          id: "verity-fixture",
          name: "Fixture Provider",
          api: "openai-completions",
          base_url: "http://127.0.0.1:11434/v1",
          models: ["fixture-model"],
          model_overrides: modelOverrides,
        }]),
      },
    });
    let stderr = "";
    child.stderr.setEncoding("utf8").on("data", (chunk) => { stderr += chunk; });
    const closed = new Promise((resolve) => child.once("close", resolve));
    const lines = createInterface({ input: child.stdout });
    const diagnostics = [];
    let timeout;
    try {
      lines.on("line", (line) => {
        try {
          const event = JSON.parse(line);
          if (event.type === "extension_ui_request") diagnostics.push(event);
        } catch {}
      });
      const request = (type, id) => new Promise((resolve, reject) => {
        const onLine = (line) => {
          try {
            const response = JSON.parse(line);
            if (response.id === id) {
              clearTimeout(timeout);
              lines.off("line", onLine);
              resolve(response);
            }
          } catch (error) {
            reject(error);
          }
        };
        lines.on("line", onLine);
        child.once("error", reject);
        child.once("close", (code) => reject(new Error(`Pi exited with ${code}. ${stderr}`)));
        timeout = setTimeout(() => reject(new Error(`Pi did not return ${id}. ${stderr}`)), 15_000);
        child.stdin.write(JSON.stringify({ type, id }) + "\n");
      });
      child.stdin.on("error", () => {});
      const reply = await request("get_available_models", "models");
      assert.equal(reply.success, true, stderr);
      const model = reply.data.models.find((item) =>
        item.provider === "verity-fixture" && item.id === "fixture-model");
      assert.ok(model, `Pi did not register the configured model. ${stderr}`);
      if (recovery) {
        const snapshot = async () => ({
          ...JSON.parse(await readFile(resultPath, "utf8")),
          status: diagnostics.filter((event) => event.method === "setStatus").at(-1),
        });
        const snapshots = [await snapshot()];
        for (const ready of [true, false, true]) {
          if (ready) await copyFile(stagedCli, selectedCli);
          else await unlink(selectedCli);
          const reply = await request("new_session", `session-${snapshots.length}`);
          assert.equal(reply.success, true, JSON.stringify(reply));
          snapshots.push(await snapshot());
        }
        return { snapshots, diagnostics };
      }
      const result = JSON.parse(await readFile(resultPath, "utf8"));
      result.model = model;
      result.tools = result.tools.filter((name) => name.startsWith("verity_")).sort();
      result.builtinTools = result.activeTools.filter((name) => !name.startsWith("verity_")).sort();
      result.activeTools = result.activeTools.filter((name) => name.startsWith("verity_")).sort();
      result.diagnostics = diagnostics;
      return result;
    } finally {
      clearTimeout(timeout);
      lines.close();
      child.kill();
      await closed;
    }
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
}

test("offline Pi loads the embedded extension, custom model, and configured tool set", async () => {
  const ready = await readPiRegistration({ enabled: true, cliConfigured: true });
  assert.equal(ready.model.contextWindow, 128000);
  assert.equal(ready.model.maxTokens, 16384);
  for (const [settings, contextWindow, maxTokens, reasoning, input] of [
    [{ context_window: 1000000, max_tokens: 65536, reasoning: false, image_input: false }, 1000000, 65536, false, ["text"]],
    [{ context_window: 8192 }, 8192, 8192, true, ["text", "image"]],
  ]) {
    const { model } = await readPiRegistration({ enabled: true, cliConfigured: true,
      modelOverrides: { "fixture-model": settings } });
    assert.deepEqual({ contextWindow: model.contextWindow, maxTokens: model.maxTokens,
      reasoning: model.reasoning, input: model.input }, { contextWindow, maxTokens, reasoning, input });
  }
  assert.deepEqual(ready.tools, verityTools);
  assert.deepEqual(ready.activeTools, verityTools);
  assert.equal(ready.diagnostics.some((event) => event.method === "notify"), false, JSON.stringify(ready.diagnostics));
  assert.deepEqual((await readPiRegistration({ enabled: false, cliConfigured: true })).tools, []);
  assert.deepEqual((await readPiRegistration({ enabled: true, cliConfigured: false })).tools, []);
});

test("an invalid CLI is inactive and produces a persistent startup status and warning", async () => {
  for (const cliPath of [join(tmpdir(), "verity-does-not-exist"), process.execPath, `./verity${process.platform === "win32" ? ".exe" : ""}`]) {
    const result = await readPiRegistration({ enabled: true, cliConfigured: true, cliPath });
    assert.deepEqual(result.activeTools, []);
    assert.deepEqual(result.builtinTools, ["bash", "edit", "read", "write"]);
    assert.ok(result.diagnostics.some((event) => event.method === "setStatus" && /unavailable/i.test(event.statusText)));
    assert.ok(result.diagnostics.some((event) => event.method === "notify" && event.notifyType === "warning" && event.message.includes(cliPath)));
    if (cliPath.startsWith("./")) assert.ok(result.diagnostics.some((event) => /must be an absolute path/.test(event.message)));
  }
});

test("real offline Pi registers the four-mode schema while an unavailable CLI stays inactive", async () => {
  const result = await readPiRegistration({ enabled: true, cliConfigured: true, cliPath: join(tmpdir(), "verity-does-not-exist") });
  assert.deepEqual(result.tools, verityTools);
  assert.deepEqual(result.activeTools, []);
  const modes = result.delegateSchema.properties.mode.anyOf;
  assert.deepEqual(modes.map(mode => mode.properties.kind.const), ["audit", "tested", "formal", "unchecked"]);
  assert.deepEqual(modes[0].required, ["kind"]);
  assert.ok(modes[1].required.includes("checks"));
  assert.ok(modes[1].required.includes("acceptance"));
  assert.ok(modes[2].required.includes("contract"));
  assert.ok(modes[3].required.includes("exception_reason"));
  assert.equal(modes[1].properties.checks.items.additionalProperties, false);
});

test("a nonexecutable CLI is inactive without disabling Pi built-ins", async () => {
  const dir = await mkdtemp(join(tmpdir(), "verity-nonexecutable-"));
  try {
    const cliPath = join(dir, "verity.txt");
    await writeFile(cliPath, "not an executable");
    await chmod(cliPath, 0o644);
    const result = await readPiRegistration({ enabled: true, cliConfigured: true, cliPath });
    assert.deepEqual(result.activeTools, []);
    assert.deepEqual(result.builtinTools, ["bash", "edit", "read", "write"]);
    assert.ok(result.diagnostics.some((event) => event.method === "notify" && event.message.includes(cliPath)));
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
});

test("repeated Pi sessions suspend and recover tools as the CLI disappears and returns", async () => {
  const { snapshots } = await readPiRegistration({ enabled: true, cliConfigured: true, recovery: true });
  for (const [index, snapshot] of snapshots.entries()) {
    assert.deepEqual(snapshot.activeTools.filter((name) => name.startsWith("verity_")).sort(), index % 2 ? verityTools : []);
    assert.deepEqual(snapshot.activeTools.filter((name) => !name.startsWith("verity_")).sort(), ["bash", "edit", "read", "write"]);
    if (index % 2) assert.equal(snapshot.status.statusText, undefined);
    else assert.match(snapshot.status.statusText, /unavailable/i);
  }
});

test("desktop resolution errors show the rejected path and intentional disable remains quiet", async () => {
  const resolutionError = "VERITY_MCP_BIN does not name a CLI file: /missing/explicit/verity";
  const rejected = await readPiRegistration({ enabled: true, cliConfigured: false, resolutionError });
  assert.deepEqual(rejected.activeTools, []);
  assert.deepEqual(rejected.builtinTools, ["bash", "edit", "read", "write"]);
  assert.ok(rejected.diagnostics.some((event) => event.method === "notify" && event.message === resolutionError));
  assert.deepEqual((await readPiRegistration({ enabled: false, cliConfigured: false, resolutionError })).diagnostics, []);
});

test("an active delegation tool executes the staged CLI and reports its argument rejection", async () => {
  const result = await readPiRegistration({ enabled: true, cliConfigured: true, executeCliTool: true });
  assert.deepEqual(result.activeTools, verityTools);
  assert.equal(result.execution.isError, true);
  assert.notEqual(result.execution.details.exitCode, 0);
  assert.match(result.execution.content[0].text, /error_class=invalid_arguments, exit_code=/);
  assert.doesNotMatch(result.execution.content[0].text, /path cannot contain/);
  assert.equal(result.execution.details.verdictAvailable, false);
});

test("missing CLI produces a persistent startup status and warning; intentional disable stays silent", async () => {
  const missing = await readPiRegistration({ enabled: true, cliConfigured: false });
  assert.deepEqual(missing.activeTools, []);
  assert.ok(missing.diagnostics.some((event) => event.method === "setStatus" && /unavailable/i.test(event.statusText)));
  assert.ok(missing.diagnostics.some((event) => event.method === "notify" && event.notifyType === "warning" && /CLI/i.test(event.message)));
  const disabled = await readPiRegistration({ enabled: false, cliConfigured: false });
  assert.deepEqual(disabled.diagnostics, []);
});

test("result listing executes the staged runtime CLI without inventing checked outcomes", async () => {
  const result = await readPiRegistration({ enabled: true, cliConfigured: true, listResults: true });
  assert.equal(result.error, undefined);
  assert.deepEqual(result.listing.details.results, []);
  assert.deepEqual(JSON.parse(result.listing.content[0].text), []);
});

test("autoBackgroundAfterSecs settings, one-way background handoff, and batched wake recovery", async () => {
  const dir = await mkdtemp(join(tmpdir(), "verity-pi-bg-test-"));
  const probe = join(dir, "probe-bg.ts");
  const resultPath = join(dir, "bg-results.json");
  try {
    await writeFile(probe, `
import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import verityExtension, { readAutoBackgroundAfterSecs } from ${JSON.stringify(extension.replaceAll("\\", "/"))};

export default function probe(pi) {
  pi.on("session_start", async () => {
    const out = { settings: [], handoff: [] };
    // 1. Table-driven ui-settings.json checks (default 120, 0 disables, custom value)
    const settingCases = [
      { name: "missing", content: null, expected: 120 },
      { name: "disabled_zero", content: JSON.stringify({ autoBackgroundAfterSecs: 0 }), expected: 0 },
      { name: "custom_value", content: JSON.stringify({ autoBackgroundAfterSecs: 0.05 }), expected: 0.05 },
      { name: "invalid_json", content: "{bad", expected: 120 },
    ];
    for (const sc of settingCases) {
      const repo = join(${JSON.stringify(dir.replaceAll("\\", "/"))}, "repo-" + sc.name);
      mkdirSync(join(repo, ".verity"), { recursive: true });
      if (sc.content !== null) writeFileSync(join(repo, ".verity", "ui-settings.json"), sc.content);
      out.settings.push({ name: sc.name, actual: await readAutoBackgroundAfterSecs(repo), expected: sc.expected });
    }

    const makeHarness = (failure, rejectOn = 0) => {
      const tools = new Map();
      const pending = new Map();
      const cancelCalls = [];
      const attempts = [];
      const wakes = [];
      let blocked = failure === "persistent";
      let rejectPending;
      const mockPi = {
        ...pi,
        on() {},
        registerProvider() {},
        registerTool(tool) { tools.set(tool.name, tool); },
        getThinkingLevel() { return "off"; },
        exec(_bin, args) {
          if (args[0] === "cancel") {
            cancelCalls.push(args[2]);
            return Promise.resolve({ code: 0, stdout: "", stderr: "", killed: false });
          }
          let resolveExec;
          const p = new Promise((resolve) => { resolveExec = resolve; });
          pending.set(pending.size, { args, resolve: resolveExec });
          return p;
        },
        sendMessage(msg, opts) {
          attempts.push({ msg, opts });
          if (blocked || attempts.length < rejectOn || (attempts.length === 1 && failure === "throw")) {
            throw new Error("sender unavailable");
          }
          if (attempts.length === rejectOn) {
            return new Promise((_, reject) => {
              rejectPending = () => reject(new Error("transient sendMessage error"));
            });
          }
          const accept = () => { wakes.push({ msg, opts }); };
          if (rejectOn > 0) return Promise.resolve().then(accept);
          accept();
        },
      };
      verityExtension(mockPi);
      const makeCtx = (cwd) => ({
        cwd,
        model: { provider: "verity-fixture", id: "fixture-model" },
        thinkingLevel: "off",
      });
      return { delegate: tools.get("verity_delegate"), pending, cancelCalls, attempts, wakes, makeCtx,
        rejectPending: () => rejectPending?.(), restoreSender: () => { blocked = false; } };
    };

    const pause = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
    const waitFor = async (condition) => {
      const deadline = Date.now() + 2000;
      while (!condition() && Date.now() < deadline) await pause(20);
    };

    const okResult = (taskId, summary) => ({
      code: 0,
      killed: false,
      stderr: "",
      stdout: JSON.stringify({
        schema_version: 1, task_id: taskId, mode: "audit", lifecycle: "completed",
        checking: "not_checked", reason: "ok", summary,
      }),
    });

    // Case A: timer-triggered one-way handoff detaches parent abort and wakes once on completion
    {
      const repo = join(${JSON.stringify(dir.replaceAll("\\", "/"))}, "repo-custom_value");
      const h = makeHarness();
      const ac = new AbortController();
      const receipt = await h.delegate.execute("c1", {
        task_id: "bg-timer", goal: "audit", timeout_secs: 60, max_tool_calls: 2, mode: { kind: "audit" },
      }, ac.signal, undefined, h.makeCtx(repo));
      ac.abort();
      await new Promise((r) => setTimeout(r, 20));
      h.pending.get(0).resolve(okResult("bg-timer", "timer done"));
      await waitFor(() => h.wakes.length > 0);
      out.handoff.push({
        name: "timer_handoff_detaches_abort",
        receipt: JSON.parse(receipt.content[0].text),
        cancelCalls: h.cancelCalls,
        wakes: h.wakes,
      });
    }

    const repo = join(${JSON.stringify(dir.replaceAll("\\", "/"))}, "repo-disabled_zero");
    const recover = async ({ failure, rejectOn = 0 }) => {
      const h = makeHarness(failure, rejectOn);
      const launch = taskId => h.delegate.execute(taskId, {
        task_id: taskId, goal: "audit", background: true, timeout_secs: 60, max_tool_calls: 2, mode: { kind: "audit" },
      }, undefined, undefined, h.makeCtx(repo));
      const receipts = [await launch("bg-1"), await launch("bg-2"), await launch("bg-later")];
      h.pending.get(0).resolve(okResult("bg-1", "first finished"));
      h.pending.get(1).resolve(okResult("bg-2", "second finished"));
      await waitFor(() => h.attempts.length >= (rejectOn || 1));
      h.pending.get(2).resolve(okResult("bg-later", "later finished"));
      let attemptsBeforeRecovery;
      if (rejectOn > 0) {
        if (rejectOn === 1) await pause(450);
        else await new Promise((resolve) => setImmediate(resolve));
        attemptsBeforeRecovery = h.attempts.length;
        h.rejectPending();
      } else if (failure === "persistent") {
        await waitFor(() => h.attempts.length >= 4);
        await pause(500);
        attemptsBeforeRecovery = h.attempts.length;
        h.restoreSender();
        await launch("bg-rearm");
        h.pending.get(3).resolve(okResult("bg-rearm", "rearm finished"));
      }
      const batchIds = sends => sends.map(({ msg }) => msg.details.notices.map(({ taskId }) => taskId));
      const lastId = failure === "persistent" ? "bg-rearm" : "bg-later";
      await waitFor(() => batchIds(h.wakes).flat().includes(lastId));
      return { failure, statuses: receipts.map(receipt => JSON.parse(receipt.content[0].text).status),
        attemptsBeforeRecovery, attempted: batchIds(h.attempts), accepted: batchIds(h.wakes),
        rendered: h.wakes[0]?.msg.content };
    };
    out.recovery = await Promise.all([
      { failure: "throw" },
      { failure: "reject", rejectOn: 1 },
      { failure: "final-reject", rejectOn: 3 },
      { failure: "persistent" },
    ].map(recover));

    // Case C: autoBackgroundAfterSecs=0 stays foreground and returns final result directly
    {
      const repo = join(${JSON.stringify(dir.replaceAll("\\", "/"))}, "repo-disabled_zero");
      const h = makeHarness();
      const execPromise = h.delegate.execute("c4", {
        task_id: "fg-zero", goal: "audit fg", timeout_secs: 60, max_tool_calls: 2, mode: { kind: "audit" },
      }, undefined, undefined, h.makeCtx(repo));
      await new Promise((r) => setTimeout(r, 80));
      h.pending.get(0).resolve(okResult("fg-zero", "fg done"));
      const fgResult = await execPromise;
      out.handoff.push({
        name: "zero_disables_auto_background",
        result: JSON.parse(fgResult.content[0].text),
        wakes: h.wakes,
      });
    }

    writeFileSync(process.env.VERITY_TEST_TOOL_RESULT, JSON.stringify(out));
  });
}
`);
    const child = spawn(process.execPath, [piCli, "--mode", "rpc", "--offline", "--no-session",
      "--no-extensions", "--no-skills", "--no-prompt-templates", "--no-themes",
      "-e", probe], {
      cwd: dir,
      env: {
        PATH: process.env.PATH,
        SystemRoot: process.env.SystemRoot,
        HOME: dir,
        USERPROFILE: dir,
        TEMP: dir,
        TMP: dir,
        PI_CODING_AGENT_DIR: join(dir, "agent"),
        PI_OFFLINE: "1",
        VERITY_TEST_TOOL_RESULT: resultPath,
        VERITY_MCP_BIN: stagedCli,
        VERITY_DISABLE_SUBAGENT_TOOLS: "0",
      },
    });
    const closed = new Promise((resolve) => child.once("close", resolve));
    const lines = createInterface({ input: child.stdout });
    try {
      await new Promise((resolve, reject) => {
        const timer = setTimeout(() => reject(new Error("Timed out waiting for bg probe")), 15_000);
        lines.on("line", (line) => {
          try {
            const resp = JSON.parse(line);
            if (resp.id === "bg-check") { clearTimeout(timer); resolve(resp); }
          } catch {}
        });
        child.once("error", reject);
        child.stdin.write(JSON.stringify({ type: "get_available_models", id: "bg-check" }) + "\n");
      });
      const out = JSON.parse(await readFile(resultPath, "utf8"));
      for (const row of out.settings) {
        assert.equal(row.actual, row.expected, `ui-settings case ${row.name}`);
      }
      const [timerCase, fgCase] = out.handoff;
      assert.equal(timerCase.receipt.task_id, "bg-timer");
      assert.equal(timerCase.receipt.status, "backgrounded");
      assert.equal(typeof timerCase.receipt.elapsed_secs, "number");
      assert.deepEqual(timerCase.cancelCalls, []);
      assert.equal(timerCase.wakes.length, 1);
      assert.equal(timerCase.wakes[0].msg.customType, "verity-subagent-complete");
      assert.equal(timerCase.wakes[0].msg.display, true);
      assert.deepEqual(timerCase.wakes[0].opts, { deliverAs: "followUp", triggerTurn: true });
      assert.match(timerCase.wakes[0].msg.content, /bg-timer.*status=completed/s);
      assert.doesNotMatch(timerCase.wakes[0].msg.content, /timer done|Worker summary:/);

      for (const { failure, statuses, attemptsBeforeRecovery, attempted, accepted, rendered } of out.recovery) {
        assert.deepEqual(statuses, ["backgrounded", "backgrounded", "backgrounded"], failure);
        assert.deepEqual(attempted[0], ["bg-1", "bg-2"], failure);
        const expectedIds = ["bg-1", "bg-2", "bg-later"];
        const failedAttempts = { throw: 1, reject: 1, "final-reject": 3, persistent: 4 }[failure];
        if (failure !== "throw") assert.equal(attemptsBeforeRecovery, failedAttempts, failure);
        if (failure === "final-reject") {
          assert.deepEqual(attempted, [
            ["bg-1", "bg-2"], ["bg-1", "bg-2"], ["bg-1", "bg-2"], expectedIds,
          ], failure);
        }
        if (failure === "persistent") {
          assert.deepEqual(attempted.slice(1, 4), [expectedIds, expectedIds, expectedIds], failure);
          expectedIds.push("bg-rearm");
        }
        assert.deepEqual(accepted.flat(), expectedIds, failure);
        assert.deepEqual(attempted.slice(failedAttempts), accepted, failure);
        assert.match(rendered, /bg-1.*status=completed.*bg-2.*status=completed/s, failure);
        assert.doesNotMatch(rendered, /first finished|second finished|Worker summary:/, failure);
      }

      assert.equal(fgCase.result.task_id, "fg-zero");
      assert.equal(fgCase.result.lifecycle, "completed");
      assert.deepEqual(fgCase.wakes, []);
    } finally {
      lines.close();
      child.kill();
      await closed;
    }
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
});

test("verity-extension buildModels matches shared model-overrides parity fixture", async () => {
  const dir = await mkdtemp(join(tmpdir(), "verity-pi-overrides-"));
  const probe = join(dir, "probe-overrides.ts");
  const resultPath = join(dir, "overrides-results.json");
  try {
    await writeFile(probe, `
import { readFileSync, writeFileSync } from "node:fs";
import { buildModels } from ${JSON.stringify(extension.replaceAll("\\", "/"))};

export default function probe(pi) {
  pi.on("session_start", async () => {
    const { cases } = JSON.parse(readFileSync(${JSON.stringify(modelOverridesParityFixture.replaceAll("\\", "/"))}, "utf8"));
    const results = cases.map((c) => {
      const rawOverrides = Object.hasOwn(c, "model_overrides") ? c.model_overrides : undefined;
      try {
        const models = buildModels(c.models, rawOverrides).map((m) => ({
          id: m.id,
          context_window: m.contextWindow,
          max_tokens: m.maxTokens,
          reasoning: m.reasoning,
          image_input: m.input.includes("image"),
        }));
        return { name: c.name, ok: true, models };
      } catch (error) {
        return { name: c.name, ok: false, error: String(error) };
      }
    });
    writeFileSync(process.env.VERITY_TEST_TOOL_RESULT, JSON.stringify({ cases, results }));
  });
}
`);
    const child = spawn(process.execPath, [piCli, "--mode", "rpc", "--offline", "--no-session",
      "--no-extensions", "--no-skills", "--no-prompt-templates", "--no-themes",
      "-e", probe], {
      cwd: dir,
      env: {
        PATH: process.env.PATH,
        SystemRoot: process.env.SystemRoot,
        HOME: dir,
        USERPROFILE: dir,
        TEMP: dir,
        TMP: dir,
        PI_CODING_AGENT_DIR: join(dir, "agent"),
        PI_OFFLINE: "1",
        VERITY_TEST_TOOL_RESULT: resultPath,
        VERITY_DISABLE_SUBAGENT_TOOLS: "1",
      },
    });
    const closed = new Promise((resolve) => child.once("close", resolve));
    const lines = createInterface({ input: child.stdout });
    try {
      await new Promise((resolve, reject) => {
        const timer = setTimeout(() => reject(new Error("Timed out waiting for overrides probe")), 15_000);
        lines.on("line", (line) => {
          try {
            const resp = JSON.parse(line);
            if (resp.id === "overrides-check") { clearTimeout(timer); resolve(resp); }
          } catch {}
        });
        child.once("error", reject);
        child.stdin.write(JSON.stringify({ type: "get_available_models", id: "overrides-check" }) + "\n");
      });
      const { cases, results } = JSON.parse(await readFile(resultPath, "utf8"));
      assert.equal(results.length, cases.length);
      for (let i = 0; i < cases.length; i++) {
        const c = cases[i];
        const r = results[i];
        if (c.valid) {
          assert.equal(r.ok, true, `${c.name}: unexpected error ${r.error}`);
          assert.deepEqual(r.models, c.expected, c.name);
        } else {
          assert.equal(r.ok, false, `${c.name}: expected rejection`);
        }
      }
    } finally {
      lines.close();
      child.kill();
      await closed;
    }
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
});

test("formatWakeBatch, formatSubagentOutput, and tool handlers never leak worker prose or raw stderr canaries", async () => {
  const dir = await mkdtemp(join(tmpdir(), "verity-pi-canary-"));
  const probe = join(dir, "probe-canary.ts");
  const resultPath = join(dir, "canary-results.json");
  const summaryCanary = "CANARY_PI_WORKER_SUMMARY_8a7b6c";
  const reasonCanary = "CANARY_PI_REASON_5d4e3f";
  const checkReasonCanary = "CANARY_PI_CHECK_REASON_2a1b0c";
  const stderrCanary = "CANARY_PI_RAW_STDERR_9e8d7c";
  const evidenceCanary = "CANARY_PI_EVIDENCE_1f2e3d";
  const worktreeCanary = "/tmp/CANARY_PI_WORKTREE_4c5b6a";
  try {
    await writeFile(probe, `
import { writeFileSync } from "node:fs";
import verityExtension, { formatSubagentOutput, formatWakeBatch } from ${JSON.stringify(extension.replaceAll("\\", "/"))};

export default function probe(pi) {
  pi.on("session_start", async () => {
    const wakeText = formatWakeBatch([
      {
        taskId: "canary-bg-1",
        mode: "tested",
        elapsedSecs: 4.2,
        status: "failed",
        checking: "failed",
        failureKind: "checker_failed",
        phase: "checking",
        reason: "checker_failed",
        summary: ${JSON.stringify(summaryCanary)},
        isError: true,
      },
    ]);

    const rawDelegationResult = {
      schema_version: 1,
      task_id: "canary-sub-1",
      mode: "tested",
      lifecycle: "failed",
      checking: "failed",
      failure_kind: "checker_failed",
      phase: "checking",
      candidate_commit: "a".repeat(40),
      request_digest: "b".repeat(64),
      worktree_path: ${JSON.stringify(worktreeCanary)},
      evidence: [${JSON.stringify(evidenceCanary)}],
      reason: ${JSON.stringify(reasonCanary)},
      summary: ${JSON.stringify(summaryCanary)},
      checks: [
        {
          id: "unit-check",
          outcome: "failed",
          reason: ${JSON.stringify(checkReasonCanary)},
          unavailable: false,
          executed: 2,
          failed: 1,
          skipped: 0,
          case_ids: ["case_one"],
          evidence: [${JSON.stringify(evidenceCanary)}],
          counterexamples: [
            {
              kind: "code_example",
              check_id: "unit-check",
              target: "test.mjs",
              case_id: "case_one",
              summary: "assertion failed",
              scope: "code",
              replay: "confirmed",
              evidence_digest: "c".repeat(64),
            },
          ],
        },
      ],
    };
    const receiptStdout = JSON.stringify(rawDelegationResult);
    const receiptText = formatSubagentOutput(
      receiptStdout,
      "line 1\n" + ${JSON.stringify(stderrCanary)} + "\nline 3",
      1,
    );

    const errorText = formatSubagentOutput(
      "",
      "fatal: " + ${JSON.stringify(stderrCanary)} + "\nstack trace line 2",
      1,
    );

    const tools = new Map();
    const mockPi = {
      ...pi,
      on() {},
      registerProvider() {},
      registerTool(tool) { tools.set(tool.name, tool); },
      getThinkingLevel() { return "off"; },
      async exec(_bin, args) {
        if (args[0] === "delegate") {
          return { code: 1, killed: false, stdout: receiptStdout, stderr: ${JSON.stringify(stderrCanary)} };
        }
        if (args[0] === "results") {
          return { code: 0, killed: false, stdout: JSON.stringify([rawDelegationResult]), stderr: ${JSON.stringify(stderrCanary)} };
        }
        if (args[0] === "cleanup") {
          return {
            code: 0,
            killed: false,
            stdout: JSON.stringify({ ...rawDelegationResult, cleaned_up: true }),
            stderr: ${JSON.stringify(stderrCanary)},
          };
        }
        return { code: 1, killed: false, stdout: "", stderr: ${JSON.stringify(stderrCanary)} };
      },
    };
    process.env.VERITY_DISABLE_SUBAGENT_TOOLS = "0";
    process.env.VERITY_MCP_BIN = "/mock/verity";
    verityExtension(mockPi);
    const ctx = { cwd: ${JSON.stringify(dir.replaceAll("\\", "/"))}, model: { provider: "p", id: "m" }, thinkingLevel: "off" };
    const delegateUpdates = [];
    const delegateRes = await tools.get("verity_delegate").execute(
      "t1",
      {
        task_id: "canary-sub-1",
        goal: "canary check",
        timeout_secs: 60,
        max_tool_calls: 2,
        mode: {
          kind: "tested",
          base_ref: "HEAD",
          write_scope: ["src"],
          forbidden: [],
          acceptance: "passes",
          checks: [{ id: "unit-check", language: "javascript", adapter: "node", project_dir: ".", targets: ["test.mjs"] }],
        },
      },
      undefined,
      (u) => delegateUpdates.push(u),
      ctx,
    );
    const listRes = await tools.get("verity_list_results").execute("t2", {}, undefined, undefined, ctx);
    const cleanupRes = await tools.get("verity_cleanup").execute(
      "t3",
      { task_id: "canary-sub-1", expected_candidate: "a".repeat(40) },
      undefined,
      undefined,
      ctx,
    );

    writeFileSync(
      process.env.VERITY_TEST_TOOL_RESULT,
      JSON.stringify({
        wakeText,
        receiptText,
        errorText,
        delegateText: delegateRes.content[0].text,
        delegateUpdateText: delegateUpdates.at(-1)?.content[0]?.text ?? "",
        listText: listRes.content[0].text,
        cleanupText: cleanupRes.content[0].text,
      }),
    );
  });
}
`);
    const child = spawn(process.execPath, [piCli, "--mode", "rpc", "--offline", "--no-session",
      "--no-extensions", "--no-skills", "--no-prompt-templates", "--no-themes",
      "-e", probe], {
      cwd: dir,
      env: {
        PATH: process.env.PATH,
        SystemRoot: process.env.SystemRoot,
        HOME: dir,
        USERPROFILE: dir,
        TEMP: dir,
        TMP: dir,
        PI_CODING_AGENT_DIR: join(dir, "agent"),
        PI_OFFLINE: "1",
        VERITY_TEST_TOOL_RESULT: resultPath,
        VERITY_DISABLE_SUBAGENT_TOOLS: "1",
      },
    });
    const closed = new Promise((resolve) => child.once("close", resolve));
    const lines = createInterface({ input: child.stdout });
    try {
      await new Promise((resolve, reject) => {
        const timer = setTimeout(() => reject(new Error("Timed out waiting for canary probe")), 15_000);
        lines.on("line", (line) => {
          try {
            const resp = JSON.parse(line);
            if (resp.id === "canary-check") { clearTimeout(timer); resolve(resp); }
          } catch {}
        });
        child.once("error", reject);
        child.stdin.write(JSON.stringify({ type: "get_available_models", id: "canary-check" }) + "\n");
      });
      const {
        wakeText,
        receiptText,
        errorText,
        delegateText,
        delegateUpdateText,
        listText,
        cleanupText,
      } = JSON.parse(await readFile(resultPath, "utf8"));

      assert.match(wakeText, /canary-bg-1.*status=failed.*checking=failed.*failureKind=checker_failed.*phase=checking/);
      assert.equal(wakeText.includes(summaryCanary), false);
      assert.equal(wakeText.includes("Worker summary:"), false);

      const allCanaries = [summaryCanary, reasonCanary, checkReasonCanary, stderrCanary, evidenceCanary, worktreeCanary];
      for (const [label, text] of [
        ["receiptText", receiptText],
        ["delegateText", delegateText],
        ["delegateUpdateText", delegateUpdateText],
        ["listText", listText],
        ["cleanupText", cleanupText],
      ]) {
        for (const canary of allCanaries) {
          assert.equal(text.includes(canary), false, `${label} leaked ${canary}`);
        }
      }

      const verifyProjected = (projected, label) => {
        assert.equal(projected.task_id, "canary-sub-1", label);
        assert.equal(projected.lifecycle, "failed", label);
        assert.equal(projected.checking, "failed", label);
        assert.equal(projected.failure_kind, "checker_failed", label);
        assert.equal(projected.phase, "checking", label);
        assert.equal(projected.candidate_commit, "a".repeat(40), label);
        assert.equal(projected.checks.length, 1, label);
        assert.equal(projected.checks[0].id, "unit-check", label);
        assert.equal(projected.checks[0].reason, undefined, label);
        assert.equal(projected.counterexamples.length, 1, label);
        assert.equal(projected.counterexamples[0].check_id, "unit-check", label);
        assert.equal(projected.summary, undefined, label);
        assert.equal(projected.reason, undefined, label);
        assert.equal(projected.worktree_path, undefined, label);
        assert.equal(projected.evidence, undefined, label);
      };

      verifyProjected(JSON.parse(receiptText), "formatSubagentOutput");
      verifyProjected(JSON.parse(delegateText), "verity_delegate");
      verifyProjected(JSON.parse(delegateUpdateText), "verity_delegate onUpdate");
      const listed = JSON.parse(listText);
      assert.equal(listed.length, 1);
      verifyProjected(listed[0], "verity_list_results");
      const cleaned = JSON.parse(cleanupText);
      verifyProjected(cleaned, "verity_cleanup");
      assert.equal(cleaned.cleaned_up, true);

      assert.match(errorText, /error_class=cli_error, exit_code=1/);
      assert.equal(errorText.includes(stderrCanary), false);
      assert.equal(errorText.includes("stack trace"), false);
    } finally {
      lines.close();
      child.kill();
      await closed;
    }
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
});
