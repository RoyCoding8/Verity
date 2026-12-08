import assert from "node:assert/strict";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { createServer } from "vite";

const render = (component, props) => renderToStaticMarkup(createElement(component, props));
const noopAsync = async () => {};
const result = {
  schema_version: 1, task_id: "fixture", mode: "tested", lifecycle: "completed", checking: "passed",
  reason: "Independent checker completed", provider: "fixture-provider", model: "chosen-model", thinking: "high",
  worktree_path: "C:/actual-worker/fixture", base_commit: "a".repeat(40), candidate_commit: "b".repeat(40),
  checked_commit: "b".repeat(40), request_digest: "c".repeat(64),
  checks: [{ id: "required", outcome: "passed", reason: "2 executed", unavailable: false, executed: 2,
    failed: 0, skipped: 0, case_ids: ["required case one", "required case two"], version: "Node fixture", evidence: ["checker/output.json"], scope: null, assumptions: [], bounds: [] }],
  evidence: ["submission.json"], summary: "Candidate retained", elapsed_ms: 4321, tool_calls: 7, cleaned_up: false,
  claim_limits: ["Tests do not prove complete task coverage"],
};

test("four-mode desktop boundaries and review preserve runtime evidence", async t => {
  const server = await createServer({ root: fileURLToPath(new URL("../..", import.meta.url)),
    server: { middlewareMode: true, ws: false }, optimizeDeps: { noDiscovery: true, include: [] }, appType: "custom", logLevel: "error" });
  t.after(() => server.close());
  const { parseDelegationResult, parseDelegationMode } = await server.ssrLoadModule("/src/types/delegation.ts");
  const { appendMissingDelegations, delegationTask } = await server.ssrLoadModule("/src/types/delegationTask.ts");
  const { delegationIdentityKey, findDelegationBySelection, mergePolledDelegations, resolveDelegationRepoPath, revokeSpecApproval } = await server.ssrLoadModule("/src/hooks/useDelegationWorkspace.ts");
  const { DelegationReview } = await server.ssrLoadModule("/src/components/DelegationReview.tsx");
  const { SubagentRail, statusPresentation } = await server.ssrLoadModule("/src/components/SubagentRail.tsx");
  const { containsExactTaskId, anchorSubagentsToTurns } = await server.ssrLoadModule("/src/components/ChatTranscript.tsx");
  const { tauriApi } = await server.ssrLoadModule("/src/api/tauri.ts");
  const workspace = { base_ref: "HEAD", write_scope: ["src"], forbidden: ["secrets"] };
  const check = { id: "node-check", language: "javascript", adapter: "node", project_dir: ".", targets: ["test/required.test.js"], protected_paths: ["package.json"] };
  const testedMode = (checks, acceptance = "Behavior") => ({ kind: "tested", ...workspace, acceptance, checks });
  const patchCheck = patch => ({ checks: [{ ...result.checks[0], ...patch }] });
  assert.deepEqual(parseDelegationMode({ kind: "audit" }), { kind: "audit" });
  assert.equal(parseDelegationMode(testedMode([check], "Required behavior")).kind, "tested");
  assert.equal(parseDelegationMode({ kind: "formal", ...workspace, contract: { identity: "contract-v1", checks: [{
    id: "proof", adapter: "lean", project_dir: ".", targets: ["Proof.lean"], obligations: [{ name: "safe", statement: "True" }],
    artifacts: [{ path: "Proof.lean", content: "theorem safe : True := by trivial" }], scope: "model", assumptions: [], bounds: [], allowed_axioms: [],
  }] } }).kind, "formal");
  assert.equal(parseDelegationMode({ kind: "unchecked", ...workspace, exception_reason: "Unsupported runner" }).kind, "unchecked");
  for (const mode of [
    { kind: "future" }, { kind: "unchecked", ...workspace, exception_reason: " " },
    testedMode([]), testedMode([{ ...check, language: "typescript", adapter: "node" }]),
    testedMode([{ ...check, adapter: "echo success" }]), testedMode([{ ...check, command: "echo pass" }]),
    { kind: "formal", ...workspace, contract: { identity: "x", checks: [] } },
  ]) assert.throws(() => parseDelegationMode(mode));

  assert.deepEqual(parseDelegationResult(result), result);
  for (const patch of [
    { mode: "unknown" }, { mode: "unchecked" }, { mode: "audit" }, { schema_version: 9 },
    { lifecycle: "unknown" }, { checking: "pass" }, { checking: "not_checked" }, { checked_commit: "d".repeat(40) }, { checks: [] },
    ...[ { case_ids: [42] }, { case_ids: undefined }, { executed: 0 }, { skipped: 1 }, { unavailable: true }, { outcome: "failed" } ].map(patchCheck),
    { elapsed_ms: -1 }, { tool_calls: "7" }, { request_digest: "fake" }, { candidate_commit: "not-a-sha" }, { cleaned_up: "true" },
  ]) assert.throws(() => parseDelegationResult({ ...result, ...patch }), JSON.stringify(patch));

  const task = delegationTask(parseDelegationResult(result));
  assert.equal(task.worktreePath, result.worktree_path);
  assert.equal(task.budget.toolCallsUsed, 7);
  assert.equal(task.budget.wallClockSecsUsed, 4.321);
  assert.equal(task.handoff, undefined);
  assert.equal(delegationTask({ ...result, checking: "failed" }).status, "failed");
  assert.equal(delegationTask({ ...result, checking: "not_checked" }).status, "failed");
  for (const mode of ["audit", "tested", "formal", "unchecked"]) {
    const unchecked = mode === "audit" || mode === "unchecked";
    const sample = parseDelegationResult({ ...result, mode, checking: unchecked ? "not_checked" : "passed",
      worktree_path: mode === "audit" ? null : result.worktree_path,
      checked_commit: unchecked ? null : result.checked_commit, checks: unchecked ? [] : result.checks });
    const html = render(DelegationReview, { result: sample, onCleanup: noopAsync });
    assert.ok(html.includes(result.reason));
    if (sample.checked_commit) assert.ok(html.includes(result.checked_commit));
    assert.ok(html.includes(result.request_digest));
    assert.ok(html.includes("4321"));
    if (sample.checks.length) {
      assert.ok(html.includes("checker/output.json"));
      for (const identity of result.checks[0].case_ids) assert.ok(html.includes(identity));
    }
    assert.ok(html.includes("Tests do not prove complete task coverage"));
    assert.equal(html.includes("Approve Spec for Merge"), false);
    if (mode === "audit") assert.ok(html.includes("No worktree (audit)"));
    else { assert.ok(html.includes(result.worktree_path)); assert.match(html, /<button[^>]*disabled=""[^>]*>Remove reviewed worker worktree/); }
  }
  const cleaned = render(DelegationReview, { result: { ...result, cleaned_up: true }, onCleanup: noopAsync });
  assert.ok(cleaned.includes("(cleaned up)"));
  assert.match(cleaned, /<button[^>]*disabled=""[^>]*>Worker cleaned up/);
  const active = parseDelegationResult({ ...result, lifecycle: "running", checking: "not_checked", checked_commit: null, checks: [] });
  assert.equal(delegationTask(active).status, "running");
  const activeHtml = render(DelegationReview, { result: active, onCleanup: noopAsync, onCancel: noopAsync });
  assert.ok(activeHtml.includes(result.task_id));
  assert.ok(activeHtml.includes(result.worktree_path));
  assert.match(activeHtml, /<button[^>]*>Cancel task/);
  assert.equal(activeHtml.includes("Remove reviewed worker worktree"), false);
  const pendingActive = parseDelegationResult({ ...active, checking: "pending", phase: "checking" });
  assert.equal(pendingActive.checking, "pending");
  assert.equal(pendingActive.phase, "checking");
  assert.ok(render(DelegationReview, { result: pendingActive, onCleanup: noopAsync }).includes("Pending"));
  for (const mode of ["tested", "formal"]) {
    assert.equal(delegationTask(parseDelegationResult({ ...active, mode })).status, "running");
    assert.equal(delegationTask(parseDelegationResult({ ...pendingActive, mode })).status, "running");
    assert.throws(() => parseDelegationResult({ ...active, mode, lifecycle: "completed" }), /checking verdict/);
    assert.throws(() => parseDelegationResult({ ...pendingActive, mode, lifecycle: "completed" }), /checking verdict/);
    assert.throws(() => parseDelegationResult({ ...result, mode, lifecycle: "running" }), /Active tasks/);
  }
  await t.test("delayed initial handoffs preserve the completed result already shown by polling", () => {
    const tasks = appendMissingDelegations([task], [
      { ...task, result: undefined, goal: "Stale handoff", status: "awaiting_spec_review" },
      { ...task, result: undefined, taskId: "older", goal: "Older handoff", status: "awaiting_spec_review" },
    ]);
    assert.deepEqual(tasks.map(({ taskId, status }) => [taskId, status]), [["fixture", "completed"], ["older", "awaiting_spec_review"]]);
    const markup = render(SubagentRail, { tasks, selectedTaskId: task.taskId, onSelectTask() {} });
    assert.match(markup, /Older handoff/);
    assert.doesNotMatch(markup, /Stale handoff/);
  });
  const rail = render(SubagentRail, { tasks: [task], selectedTaskId: task.taskId, onSelectTask() {} });
  assert.ok(rail.includes("7 tools"));
  await assert.rejects(tauriApi.delegate({}), /No worker or checker ran/);
  await assert.rejects(tauriApi.cleanupDelegation("repo", "task", result.candidate_commit), /native runtime/);
  await assert.rejects(tauriApi.cancelDelegation("repo", "task"), /native runtime/);
  await assert.rejects(tauriApi.approveAndMergeHandoff({}), /native runtime/);
  assert.deepEqual(await tauriApi.listDelegationResults("repo"), []);
  for (const [label, args, expected] of [
    ["explicit repoPath wins", ["t1", [{ ...task, taskId: "t1", repoPath: "/repo/task" }], [{ task_id: "t1", repo_path: "/repo/tracked", launch_finished: true }], "/repo/active", "/repo/explicit"], "/repo/explicit"],
    ["task.repoPath wins over activeProjectPath", ["t1", [{ ...task, taskId: "t1", repoPath: "/repo/task" }], [], "/repo/active", undefined], "/repo/task"],
    ["tracked.repo_path wins over activeProjectPath", ["t1", [], [{ task_id: "t1", repo_path: "/repo/tracked", launch_finished: false }], "/repo/active", undefined], "/repo/tracked"],
    ["falls back to activeProjectPath when absent", ["t1", [{ ...task, taskId: "t1" }], [], "/repo/active", undefined], "/repo/active"],
    ["returns null when all absent", ["t1", [], [], null, undefined], null],
  ]) {
    assert.equal(resolveDelegationRepoPath(...args), expected, label);
  }

  const revoked = revokeSpecApproval(
    { "t-rej": true, "t-keep": true },
    [
      { taskId: "t-rej", mergeState: "ready" },
      { taskId: "t-keep", mergeState: "ready" },
    ],
    "t-rej"
  );
  assert.equal("t-rej" in revoked.approvedIds, false);
  assert.equal(revoked.approvedIds["t-keep"], true);
  assert.deepEqual(revoked.mergeEntries.map((e) => e.taskId), ["t-keep"]);

  for (const [lifecycle, failureKind, expectedStatus, expectedLabel] of [
    ["timed_out", "wall_clock_timeout", "timed_out", "Timed out"],
    ["failed", "checker_failed", "failed", "Failed"],
  ]) {
    const failedRes = parseDelegationResult({
      ...result, lifecycle, checking: "failed", failure_kind: failureKind,
      checks: [{ ...result.checks[0], outcome: "failed", failed: 1 }],
    });
    assert.equal(failedRes.failure_kind, failureKind);
    const failedTask = delegationTask(failedRes);
    assert.equal(failedTask.status, expectedStatus);
    const revHtml = render(DelegationReview, { result: failedRes, onCleanup: noopAsync });
    assert.ok(revHtml.includes(expectedLabel), `DelegationReview missing ${expectedLabel}`);
    assert.ok(revHtml.includes(failureKind), `DelegationReview missing ${failureKind}`);
    const railHtml = render(SubagentRail, { tasks: [failedTask], selectedTaskId: failedTask.taskId, onSelectTask() {} });
    assert.ok(railHtml.includes(expectedLabel), `SubagentRail missing ${expectedLabel}`);
    assert.ok(railHtml.includes(failureKind), `SubagentRail missing ${failureKind}`);
  }
  assert.throws(() => parseDelegationResult({ ...result, failure_kind: 123 }));

  const withLimits = parseDelegationResult({ ...result, limits: { timeout_secs: 180, max_tool_calls: 25 } });
  const fromPersisted = delegationTask(withLimits, null, { toolCallsUsed: 0, toolCallsLimit: 10, wallClockSecsUsed: 0, wallClockSecsLimit: 60 });
  assert.equal(fromPersisted.budget.toolCallsLimit, 25);
  assert.equal(fromPersisted.budget.wallClockSecsLimit, 180);
  const fromPrevious = delegationTask(parseDelegationResult(result), null, fromPersisted.budget);
  assert.equal(fromPrevious.budget.toolCallsLimit, 25);
  assert.equal(fromPrevious.budget.wallClockSecsLimit, 180);
  for (const [status, mode, phase, expectedLabel] of [
    ["running", "tested", "checking", "Checking"],
    ["running", "formal", "checking", "Checking"],
    ["running", "audit", "checking", "Running"],
    ["running", "tested", "worker", "Running"],
  ]) {
    assert.equal(statusPresentation(status, mode, phase).label, expectedLabel);
  }

  for (const [haystack, id, expected] of [
    ["Spawned job-10 now", "job-1", false],
    ["Spawned job-1 now", "job-1", true],
    ["task_id=job-1, status=ok", "job-1", true],
    ["my_job-1_extra", "job-1", false],
  ]) {
    assert.equal(containsExactTaskId(haystack, id), expected, `${haystack} vs ${id}`);
  }
  const anchored = anchorSubagentsToTurns(
    [{ kind: "assistant_turn", id: "t1", messages: [{ id: "m1", role: "assistant", content: "Launched job-10", timestamp: "10:00" }] }],
    [
      { ...task, taskId: "job-1", parentSessionId: "sess-a" },
      { ...task, taskId: "job-10", parentSessionId: "sess-a" },
      { ...task, taskId: "job-other", parentSessionId: "sess-b" },
    ],
    "sess-a"
  );
  assert.deepEqual(anchored.byTurnId.get("t1")?.map((s) => s.taskId), ["job-10"]);
  assert.deepEqual(anchored.orphans.map((s) => s.taskId), ["job-1"]);

  const mergedDup = mergePolledDelegations([
    { repoPath: "/repo-a", results: [{ ...result, task_id: "dup-1", lifecycle: "running" }], links: { "dup-1": "sess-a" } },
    { repoPath: "/repo-b", results: [{ ...result, task_id: "dup-1", lifecycle: "running" }], links: { "dup-1": "sess-b" } },
  ]);
  assert.equal(mergedDup.entries.length, 2);
  assert.equal(mergedDup.linksByKey.get(delegationIdentityKey("/repo-a", "dup-1")), "sess-a");
  assert.equal(mergedDup.linksByKey.get(delegationIdentityKey("/repo-b", "dup-1")), "sess-b");
  const dupTasks = mergedDup.entries.map((entry) => ({
    ...delegationTask(entry.result),
    repoPath: entry.repoPath,
    parentSessionId: mergedDup.linksByKey.get(entry.key) ?? null,
  }));
  assert.equal(resolveDelegationRepoPath("dup-1", dupTasks, [], "/repo-b"), "/repo-b");
  assert.equal(resolveDelegationRepoPath("dup-1", dupTasks, [], "/repo-a", "/repo-b"), "/repo-b");
  assert.equal(findDelegationBySelection(dupTasks, delegationIdentityKey("/repo-b", "dup-1"))?.repoPath, "/repo-b");
  assert.equal(findDelegationBySelection(dupTasks, delegationIdentityKey("/repo-a", "dup-1"))?.repoPath, "/repo-a");
});
