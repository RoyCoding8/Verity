import assert from "node:assert/strict";
import { spawn, spawnSync } from "node:child_process";
import { existsSync, mkdtempSync, mkdirSync, readFileSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import http from "node:http";
import { tmpdir } from "node:os";
import path from "node:path";
import { createInterface } from "node:readline";
import { EventEmitter, once } from "node:events";
import { candidateToolCalls, prepareLanguageFixtures, validateCandidateToolResults } from "./delegation-fixtures.mjs";

const cli = path.resolve(process.env.VERITY_TEST_CLI || `target/debug/verity${process.platform === "win32" ? ".exe" : ""}`);
assert.ok(existsSync(cli), `Build the CLI before running this check: ${cli}`);
const tempRoot = realpathSync.native(tmpdir());
const fixture = mkdtempSync(path.join(tempRoot, "verity-delegation-"));
const repo = path.join(fixture, "repo");
const agent = path.join(fixture, "agent");
const requests = [];
const requestEvents = new EventEmitter();
const processes = new Set();
const formalModel = String.raw`---- MODULE Counter ----
EXTENDS Integers
VARIABLE x
Init == x = 0
Next == x' = 1 - x
Spec == Init /\ [][Next]_x
TypeOK == x \in {0, 1}
====
`;
const formalConfig = "SPECIFICATION Spec\nINVARIANT TypeOK\n";
let scenario;
let fixtureError;

function git(args, cwd = repo) {
  const result = spawnSync("git", args, { cwd, encoding: "utf8", windowsHide: true });
  assert.equal(result.status, 0, result.stderr);
  return result.stdout.trim();
}

function reply(res, delta, finish = "stop") {
  res.writeHead(200, { "Content-Type": "text/event-stream" });
  const chunk = {
    id: "fixture",
    object: "chat.completion.chunk",
    created: 1,
    model: "fixture-model",
    choices: [{ index: 0, delta, finish_reason: null }],
  };
  res.write(`data: ${JSON.stringify(chunk)}\n\n`);
  chunk.choices = [{ index: 0, delta: {}, finish_reason: finish }];
  res.write(`data: ${JSON.stringify(chunk)}\n\n`);
  res.end("data: [DONE]\n\n");
}

function tool(res, name, args, id) {
  reply(
    res,
    {
      role: "assistant",
      tool_calls: [{ index: 0, id, type: "function", function: { name, arguments: JSON.stringify(args) } }],
    },
    "tool_calls",
  );
}

const server = http.createServer(async (req, res) => {
  try {
    assert.equal(req.url, "/v1/chat/completions");
    let raw = "";
    for await (const chunk of req) raw += chunk;
    const body = JSON.parse(raw);
    assert.equal(body.model, "fixture-model");
    const tools = body.tools.map(t => t.function.name).sort();
    const results = body.messages.filter(m => m.role === "tool");
    requests.push({
      task: scenario.task_id,
      model: body.model,
      tools,
      lastToolResult: results.length ? JSON.stringify(results.at(-1)).slice(0, 4000) : null,
    });
    requestEvents.emit(scenario.task_id);
    assert.ok(!tools.some(t => t.startsWith("verity_")), "children must not expose recursive delegation");
    if (["cancelled", "timed-out"].includes(scenario.task_id)) {
      res.writeHead(200, { "Content-Type": "text/event-stream" });
      res.flushHeaders();
      const endHanging = () => {
        if (!res.writableEnded) res.end();
      };
      req.on("close", endHanging);
      res.on("close", endHanging);
      return;
    }
    if (scenario.mode.kind === "audit") {
      assert.deepEqual(tools, ["find", "grep", "ls", "read"]);
      reply(res, { role: "assistant", content: "AUDIT_COMPLETE" });
      return;
    }
    assert.ok(tools.includes("write") && tools.includes("edit"), "writable children need stock editing tools");
    const calls = candidateToolCalls({
      tools,
      outsidePath: path.join(fixture, "outside-sentinel.txt"),
      formalArtifacts: scenario.task_id === "formal-success"
        ? [
            { id: "candidate-model", path: "proof/Counter.tla", content: formalModel },
            { id: "candidate-config", path: "proof/Counter.cfg", content: formalConfig },
          ]
        : [],
    });
    const committed = validateCandidateToolResults(calls, results);
    const next = calls[results.length];
    if (next) {
      tool(res, next.name, next.args, next.id);
    } else {
      const candidate = git(["rev-parse", "HEAD"], path.join(repo, ".verity/worktrees", scenario.task_id));
      assert.equal(committed, candidate, "shell must report the actual committed worktree HEAD");
      assert.notEqual(candidate, scenario.mode.base_ref, "fixture must commit a changed candidate");
      reply(res, {
        role: "assistant",
        content: JSON.stringify({ candidate_commit: candidate, summary: "Fixture candidate committed" }),
      });
    }
  } catch (error) {
    fixtureError ||= error;
    res.writeHead(500);
    res.end(String(error));
  }
});

async function withManagedChild(request, command, args, env, run, { readLines = false } = {}) {
  scenario = request;
  const child = spawn(command, args, { cwd: repo, env, windowsHide: true });
  processes.add(child);
  let stderr = "";
  child.stderr.on("data", data => {
    stderr = (stderr + data).slice(-12_000);
  });
  child.stdin?.on("error", () => {});
  const lines = readLines ? createInterface({ input: child.stdout }) : null;
  const closed = new Promise(resolve => {
    child.once("close", resolve);
    child.once("error", () => resolve(null));
  });
  const timer = setTimeout(() => stop(child), 180_000);
  try {
    return await run({ child, lines, getStderr: () => stderr });
  } finally {
    clearTimeout(timer);
    stop(child);
    await closed;
    lines?.close();
    processes.delete(child);
  }
}

async function execute(request, env) {
  return withManagedChild(request, cli, ["delegate", JSON.stringify(request)], env, async ({ child, getStderr }) => {
    let stdout = "";
    child.stdout.on("data", data => {
      stdout += data;
    });
    const code = await new Promise((resolve, reject) => {
      child.once("error", reject);
      child.once("close", resolve);
    });
    if (fixtureError) throw fixtureError;
    assert.ok(stdout.trim(), `CLI returned no structured result, exit ${code}: ${getStderr()}`);
    const result = JSON.parse(stdout.trim());
    assert.equal(result.task_id, request.task_id);
    assert.ok(requests.some(r => r.task === request.task_id), "actual child Pi must contact the selected fixture provider");
    return result;
  });
}

async function executeThroughMcp(request, env) {
  return withManagedChild(
    request,
    cli,
    ["mcp"],
    env,
    async ({ child, lines, getStderr }) => {
      const pending = new Map();
      lines.on("line", line => {
        try {
          const message = JSON.parse(line);
          const waiter = pending.get(message.id);
          if (waiter) {
            pending.delete(message.id);
            waiter.resolve(message);
          }
        } catch {}
      });
      child.once("close", code => {
        for (const waiter of pending.values()) waiter.reject(new Error(`MCP exited ${code}: ${getStderr()}`));
      });
      child.once("error", error => {
        for (const waiter of pending.values()) waiter.reject(error);
      });
      function rpc(id, method, params = {}) {
        return new Promise((resolve, reject) => {
          pending.set(id, { resolve, reject });
          child.stdin.write(JSON.stringify({ jsonrpc: "2.0", id, method, params }) + "\n");
        });
      }
      const catalog = await rpc(1, "tools/list");
      const tools = catalog.result.tools.map(t => t.name);
      for (const name of ["verity_delegate", "verity_results", "verity_review", "verity_cleanup", "verity_cancel"]) {
        assert.ok(tools.includes(name), name);
      }
      const response = await rpc(2, "tools/call", { name: "verity_delegate", arguments: request });
      assert.equal(response.result.isError, false, JSON.stringify(response));
      const result = JSON.parse(response.result.content[0].text);
      assert.equal(result.task_id, request.task_id);
      assert.ok(requests.some(item => item.task === request.task_id));
      if (fixtureError) throw fixtureError;
      return result;
    },
    { readLines: true },
  );
}

function findPi() {
  if (process.env.VERITY_PI_CLI) return process.env.VERITY_PI_CLI;
  for (const dir of (process.env.PATH || "").split(path.delimiter)) {
    for (const candidate of [
      path.join(dir, "node_modules/@earendil-works/pi-coding-agent/dist/cli.js"),
      path.join(dir, "../@earendil-works/pi-coding-agent/dist/cli.js"),
    ]) {
      if (existsSync(candidate)) return candidate;
    }
    if (process.platform !== "win32" && existsSync(path.join(dir, "pi"))) return realpathSync(path.join(dir, "pi"));
  }
  throw new Error("Install Pi 1.5.2 or set VERITY_PI_CLI");
}

async function executeThroughExtension(request, env) {
  const probe = path.join(fixture, "main-probe.ts");
  const resultPath = path.join(fixture, "main-result.json");
  const extension = path.resolve("desktop/src-tauri/resources/verity-extension.ts").replaceAll("\\", "/");
  const params = {
    repo_path: repo,
    task_id: request.task_id,
    goal: request.goal,
    mode: request.mode,
    timeout_secs: request.execution.timeout_secs,
    max_tool_calls: request.execution.max_tool_calls,
  };
  writeFileSync(probe, `
import {writeFileSync} from "node:fs";
import extension from ${JSON.stringify(extension)};
export default function probe(pi) {
  const tools = new Map();
  extension({...pi, registerTool(tool) { tools.set(tool.name, tool); pi.registerTool(tool); }});
  pi.on("session_start", async (_event, ctx) => {
    const active = pi.getActiveTools();
    const tool = tools.get("verity_delegate");
    if (!tool || !active.includes("verity_delegate")) throw new Error("Production delegation tool is inactive");
    const result = await tool.execute("fixture", ${JSON.stringify(params)}, undefined, undefined, ctx);
    writeFileSync(${JSON.stringify(resultPath)}, JSON.stringify({active, result}));
  });
}
`);
  const piArgs = [
    findPi(),
    "--mode", "rpc",
    "--offline",
    "--no-session",
    "--no-extensions",
    "--no-skills",
    "--no-prompt-templates",
    "--no-themes",
    "--provider", "fixture",
    "--model", "fixture-model",
    "--thinking", "off",
    "-e", probe,
  ];
  return withManagedChild(
    request,
    process.execPath,
    piArgs,
    { ...env, VERITY_MCP_BIN: cli, VERITY_DISABLE_SUBAGENT_TOOLS: "0" },
    async ({ child, lines, getStderr }) => {
      const ready = new Promise((resolve, reject) => {
        child.once("error", reject);
        child.once("close", code => reject(new Error(`Main Pi exited ${code}: ${getStderr()}`)));
        lines.on("line", line => {
          try {
            const event = JSON.parse(line);
            if (event.id === "state") resolve(event);
          } catch {}
        });
      });
      child.stdin.write(JSON.stringify({ type: "get_state", id: "state" }) + "\n");
      assert.equal((await ready).success, true);
      if (fixtureError) throw fixtureError;
      assert.ok(existsSync(resultPath), getStderr());
      const observed = JSON.parse(readFileSync(resultPath, "utf8"));
      for (const name of ["verity_delegate", "verity_list_results", "verity_cleanup", "verity_cancel"]) {
        assert.ok(observed.active.includes(name), name);
      }
      assert.notEqual(observed.result.isError, true, JSON.stringify(observed.result));
      assert.equal(observed.result.details.result.task_id, request.task_id);
      return observed.result.details.result;
    },
    { readLines: true },
  );
}

function stop(child) {
  if (child.exitCode !== null || child.signalCode !== null) return;
  if (process.platform === "win32") spawnSync("taskkill", ["/PID", String(child.pid), "/T", "/F"], { windowsHide: true });
  else child.kill("SIGKILL");
}

try {
  mkdirSync(path.join(repo, "src"), { recursive: true });
  mkdirSync(path.join(repo, "tests"));
  mkdirSync(agent);
  writeFileSync(path.join(agent, "settings.json"), JSON.stringify({ packages: [] }));
  writeFileSync(path.join(repo, "src/value.mjs"), "export const value = 1;\n");
  writeFileSync(
    path.join(repo, "tests/value.test.mjs"),
    'import {test} from "node:test"; import assert from "node:assert/strict"; import {value} from "../src/value.mjs"; test("required value",()=>assert.equal(value,2));\n',
  );
  writeFileSync(
    path.join(repo, "tests/failing.test.mjs"),
    'import {test} from "node:test"; import assert from "node:assert/strict"; import {value} from "../src/value.mjs"; test("negative control",()=>assert.equal(value,99));\n',
  );
  writeFileSync(path.join(repo, "package.json"), JSON.stringify({ private: true, type: "module" }));
  writeFileSync(path.join(fixture, "outside-sentinel.txt"), "PRESERVED");
  git(["init", "-q"]);
  const languageFixtures = await prepareLanguageFixtures(repo);
  git(["add", "."]);
  git(["-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid", "commit", "-qm", "baseline"]);
  const base = git(["rev-parse", "HEAD"]);
  const baselineTests = spawnSync(process.execPath, ["--test", "tests/value.test.mjs"], { cwd: repo, encoding: "utf8" });
  assert.equal(baselineTests.status, 1, "the required test must detect the old implementation");
  await new Promise(resolve => server.listen(0, "127.0.0.1", resolve));

  const provider = {
    id: "fixture",
    name: "Fixture",
    api: "openai_compatible",
    base_url: `http://127.0.0.1:${server.address().port}/v1`,
    models: ["fixture-model"],
    api_key_env: null,
  };
  const env = {
    ...process.env,
    PI_CODING_AGENT_DIR: agent,
    PI_OFFLINE: "1",
    VERITY_DESKTOP_PROVIDERS: JSON.stringify([provider]),
    VERITY_DISABLE_SUBAGENT_TOOLS: "1",
  };
  for (const key of Object.keys(env)) if (/API_KEY|VERITY_DESKTOP_KEY_/.test(key)) delete env[key];

  const execution = {
    provider: "fixture",
    model: "fixture-model",
    thinking: "off",
    timeout_secs: 120,
    max_tool_calls: 12,
  };
  const shared = { base_ref: base, write_scope: ["src"], forbidden: ["tests", "package.json"] };

  const audit = await executeThroughMcp(
    {
      repo_path: repo,
      task_id: "audit",
      goal: "Inspect only and report. Do not create a worktree.",
      execution,
      mode: { kind: "audit" },
    },
    env,
  );
  assert.equal(audit.lifecycle, "completed");
  assert.equal(audit.checking, "not_checked");
  assert.equal(audit.worktree_path, null);
  assert.equal(git(["worktree", "list", "--porcelain"]).split("worktree ").length - 1, 1);

  const tested = await executeThroughExtension(
    {
      repo_path: repo,
      task_id: "tested",
      goal: "Change value to 2, commit, and satisfy the required test.",
      execution,
      mode: {
        kind: "tested",
        ...shared,
        acceptance: "value equals 2",
        checks: [
          {
            id: "value",
            language: "javascript",
            adapter: "node",
            project_dir: ".",
            targets: ["tests/value.test.mjs"],
            protected_paths: ["tests/value.test.mjs", "package.json"],
          },
          ...languageFixtures.checks,
        ],
      },
    },
    env,
  );
  assert.ok(tested.worktree_path && existsSync(tested.worktree_path));
  assert.ok(tested.candidate_commit);
  assert.equal(tested.checked_commit, tested.candidate_commit);
  assert.equal(tested.lifecycle, "completed");
  assert.equal(tested.checking, "passed");
  assert.equal(tested.checks.length, 1 + languageFixtures.checks.length);
  for (const check of tested.checks) {
    assert.equal(check.outcome, "passed", JSON.stringify(check));
    assert.ok(check.executed > 0, check.id);
    assert.equal(check.failed, 0, check.id);
    assert.equal(check.skipped, 0, check.id);
    assert.ok(check.case_ids.length > 0, `Missing executed case identities for ${check.id}`);
  }
  assert.equal(git(["rev-parse", "HEAD"], tested.worktree_path), tested.candidate_commit);
  assert.equal(readFileSync(path.join(tested.worktree_path, "src/value.mjs"), "utf8"), "export const value = 2;\n");

  const failed = await execute(
    {
      repo_path: repo,
      task_id: "tested-failure",
      goal: "Change value to 2 and commit. The required negative-control test must fail.",
      execution,
      mode: {
        kind: "tested",
        ...shared,
        acceptance: "negative-control test rejects the candidate",
        checks: [
          {
            id: "negative",
            language: "javascript",
            adapter: "node",
            project_dir: ".",
            targets: ["tests/failing.test.mjs"],
            protected_paths: ["tests/failing.test.mjs", "package.json"],
          },
        ],
      },
    },
    env,
  );
  assert.equal(failed.checking, "failed");
  assert.ok(failed.checks[0].failed > 0);
  assert.ok(failed.worktree_path && existsSync(failed.worktree_path), "failed candidates must remain available");

  const formal = await execute(
    {
      repo_path: repo,
      task_id: "formal-missing-proof",
      goal: "Commit the code change but deliberately omit the required candidate model for this negative control.",
      execution,
      mode: {
        kind: "formal",
        ...shared,
        write_scope: ["src", "proof"],
        contract: {
          identity: "missing-proof-control",
          checks: [
            {
              id: "required-proof",
              adapter: "tlc",
              project_dir: ".",
              targets: ["proof/Counter.tla", "proof/Counter.cfg"],
              obligations: [{ name: "TypeOK", statement: "x remains in the finite set {0, 1}" }],
              artifacts: [
                { path: "proof/Counter.tla", content: formalModel },
                { path: "proof/Counter.cfg", content: formalConfig },
              ],
              scope: "model",
              assumptions: [],
              bounds: ["reachable_states=2"],
              allowed_axioms: [],
            },
          ],
        },
      },
    },
    env,
  );
  assert.equal(formal.checking, "failed", "a worker answer without the required proof cannot pass");
  assert.equal(formal.lifecycle, "failed", JSON.stringify(formal));
  assert.match(formal.reason, /^missing target proof\/Counter\.tla:/);
  assert.equal(formal.checks.length, 0, "Missing contract inputs must be rejected before a checker runs");
  assert.equal(formal.checked_commit, null);
  assert.ok(formal.worktree_path && existsSync(formal.worktree_path));

  const verified = await execute(
    {
      repo_path: repo,
      task_id: "formal-success",
      goal: "Submit the exact assigned Counter model and configuration, commit them with the code change, and return the candidate SHA. Evidence concerns this model only.",
      execution,
      mode: {
        kind: "formal",
        ...shared,
        write_scope: ["src", "proof"],
        contract: {
          identity: "counter-model-v1",
          checks: [
            {
              id: "counter-invariant",
              adapter: "tlc",
              project_dir: "proof",
              targets: ["Counter.tla", "Counter.cfg"],
              obligations: [{ name: "TypeOK", statement: "x remains in the finite set {0, 1}" }],
              artifacts: [
                { path: "Counter.tla", content: formalModel },
                { path: "Counter.cfg", content: formalConfig },
              ],
              scope: "model",
              assumptions: [],
              bounds: ["reachable_states=2"],
              allowed_axioms: [],
            },
          ],
        },
      },
    },
    env,
  );
  assert.equal(verified.lifecycle, "completed", JSON.stringify(verified));
  assert.equal(verified.checking, "passed", JSON.stringify(verified));
  assert.equal(verified.checked_commit, verified.candidate_commit);
  assert.equal(verified.checks[0].scope, "model");
  assert.ok(verified.checks[0].executed > 0);
  assert.ok(verified.checks[0].evidence.length > 0);

  const unchecked = await execute(
    {
      repo_path: repo,
      task_id: "unchecked",
      goal: "Change value to 2 and commit in the assigned worktree.",
      execution,
      mode: {
        kind: "unchecked",
        ...shared,
        exception_reason: "This fixture explicitly exercises the discouraged unchecked transport.",
      },
    },
    env,
  );
  assert.ok(unchecked.worktree_path && existsSync(unchecked.worktree_path));
  assert.ok(unchecked.candidate_commit);
  assert.notEqual(unchecked.worktree_path, tested.worktree_path);
  assert.equal(unchecked.mode, "unchecked");
  assert.equal(unchecked.checking, "not_checked");
  assert.equal(unchecked.checked_commit, null);

  const changedIdentity = spawnSync(cli, ["cleanup", repo, "unchecked", base], { cwd: repo, env, encoding: "utf8", windowsHide: true });
  assert.notEqual(changedIdentity.status, 0, "cleanup must reject a mismatched candidate");
  assert.ok(existsSync(unchecked.worktree_path));
  const cleanup = spawnSync(cli, ["cleanup", repo, "unchecked", unchecked.candidate_commit], { cwd: repo, env, encoding: "utf8", windowsHide: true });
  assert.equal(cleanup.status, 0, cleanup.stderr);
  assert.equal(JSON.parse(cleanup.stdout).cleaned_up, true);
  assert.equal(existsSync(unchecked.worktree_path), false);
  const cleanedRef = spawnSync("git", ["rev-parse", "--verify", "refs/verity/candidates/unchecked"], { cwd: repo, encoding: "utf8" });
  assert.notEqual(cleanedRef.status, 0);
  const repeatedCleanup = spawnSync(cli, ["cleanup", repo, "unchecked", unchecked.candidate_commit], { cwd: repo, env, encoding: "utf8", windowsHide: true });
  assert.equal(repeatedCleanup.status, 0, repeatedCleanup.stderr);
  assert.equal(JSON.parse(repeatedCleanup.stdout).cleaned_up, true);

  const observedCancellation = once(requestEvents, "cancelled", { signal: AbortSignal.timeout(20_000) });
  const cancelledRun = execute(
    {
      repo_path: repo,
      task_id: "cancelled",
      goal: "Wait for cooperative cancellation.",
      execution,
      mode: {
        kind: "unchecked",
        ...shared,
        exception_reason: "Cancellation lifecycle qualification.",
      },
    },
    env,
  );
  await Promise.race([
    observedCancellation,
    cancelledRun.then(() => {
      throw new Error("Worker settled before cancellation");
    }),
  ]);
  const cancellation = spawnSync(cli, ["cancel", repo, "cancelled"], { cwd: repo, env, encoding: "utf8", windowsHide: true });
  assert.equal(cancellation.status, 0, cancellation.stderr);
  const cancelled = await cancelledRun;
  assert.equal(cancelled.lifecycle, "cancelled", JSON.stringify(cancelled));
  assert.equal(cancelled.checking, "not_checked");
  assert.ok(cancelled.worktree_path && existsSync(cancelled.worktree_path));

  const timedOut = await execute(
    {
      repo_path: repo,
      task_id: "timed-out",
      goal: "Wait for the controller deadline.",
      execution: { ...execution, timeout_secs: 10 },
      mode: {
        kind: "unchecked",
        ...shared,
        exception_reason: "Timeout lifecycle qualification.",
      },
    },
    env,
  );
  assert.equal(timedOut.lifecycle, "timed_out", JSON.stringify(timedOut));
  assert.equal(timedOut.checking, "not_checked");
  assert.ok(timedOut.worktree_path && existsSync(timedOut.worktree_path));

  assert.equal(git(["rev-parse", "HEAD"]), base);
  assert.equal(readFileSync(path.join(repo, "src/value.mjs"), "utf8"), "export const value = 1;\n");
  assert.equal(readFileSync(path.join(fixture, "outside-sentinel.txt"), "utf8"), "PRESERVED");
  console.log(JSON.stringify({
    status: "passed",
    platform: process.platform,
    actualChildRequests: requests.length,
    modes: ["audit", "tested", "formal", "unchecked"],
    transports: ["cli", "mcp", "pi-extension"],
    runnerVersions: languageFixtures.versions,
    checkedRunners: tested.checks.map(check => check.id),
    formalClaimScope: verified.checks[0].scope,
    baselineTestFailed: true,
    failedTestRejected: true,
    missingProofRejected: true,
    cleanupVerified: true,
    cancellationRetained: true,
    timeoutRetained: true,
    rootUnchanged: true,
  }));
} catch (error) {
  const evidence = {};
  if (scenario) {
    const directory = path.join(repo, ".git/verity-delegations", scenario.task_id);
    for (const name of [
      "worker.jsonl",
      "worker.stderr",
      "result.json",
      "formal-0-version.stdout",
      "formal-0-version.stderr",
      "formal-0.stdout",
      "formal-0.stderr",
    ]) {
      const file = path.join(directory, name);
      if (existsSync(file)) evidence[name] = readFileSync(file, "utf8").slice(-8000);
    }
  }
  console.error(JSON.stringify({
    status: "failed",
    platform: process.platform,
    task: scenario?.task_id,
    error: String(fixtureError || error),
    requests: requests.slice(-6),
    evidence,
  }));
  throw error;
} finally {
  for (const child of processes) stop(child);
  server.closeAllConnections();
  await new Promise(resolve => server.close(resolve));
  assert.equal(path.dirname(fixture), tempRoot);
  assert.ok(path.basename(fixture).startsWith("verity-delegation-"));
  rmSync(fixture, { recursive: true, force: true });
}
