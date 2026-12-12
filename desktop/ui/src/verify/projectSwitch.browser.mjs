import { emit } from "@tauri-apps/api/event";
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import { act, createElement } from "react";
import { createRoot } from "react-dom/client";
import { App } from "../App";
import { ProvidersPane } from "../components/settings/ProvidersPane";

globalThis.IS_REACT_ACT_ENVIRONMENT = true;

const projects = ["alpha", "beta"].map(id => ({ id, name: id, path: "/repo/" + id }));
const [alpha, beta] = projects;
const selectedModel = { provider: "fixture", modelId: "model", label: "Fixture model" };
const mergeTask = "shared-task";
const digest = project => (project === alpha ? "a" : "b").repeat(64);
const commit = project => (project === alpha ? "c" : "d").repeat(40);
const shortCommit = project => commit(project).slice(0, 12);
const mergeResponse = project => ({ status: "merged", commit: commit(project), already_merged: false, conflicts: [] });
const rejection = "Alpha operation failed";

const handoff = (project, taskId = mergeTask) => ({
  task_id: taskId, base_commit: "e".repeat(40), candidate_commit: commit(project),
  verifier: "kani", changed_paths: ["src/lib.rs"], extracted_spec: "Verified change",
  back_translation: null, hygiene_clean: true, hygiene_violations: [],
  verdict: { status: "pass", reason: "Checks passed", checks_passed: 1, probes_satisfied: 1 },
  spec_digest: digest(project),
});

const auditResult = (project, taskId) => ({
  schema_version: 1, task_id: taskId, mode: "audit", lifecycle: "completed", checking: "not_checked",
  reason: project.name + " audit result", provider: selectedModel.provider, model: selectedModel.modelId,
  thinking: "high", worktree_path: null, base_commit: null, candidate_commit: null, checked_commit: null,
  request_digest: digest(project), checks: [], evidence: [], summary: "Audit finished",
  elapsed_ms: 1, tool_calls: 0, cleaned_up: false, claim_limits: [],
});

function expect(actual, expected) {
  if (JSON.stringify(actual) !== JSON.stringify(expected)) {
    throw new Error("Expected " + JSON.stringify(expected) + "\nReceived " + JSON.stringify(actual));
  }
}

const bodyHas = text => document.body.textContent.includes(text);
const button = name => [...document.querySelectorAll("button")].find(el => (el.getAttribute("aria-label") ?? el.textContent.trim()) === name);
const element = selector => {
  const found = document.querySelector(selector);
  if (!found) throw new Error("Missing element " + selector);
  return found;
};
const click = async target => {
  if (!target || target.disabled) throw new Error("Cannot click " + (target?.textContent ?? "missing target"));
  await act(async () => target.click());
};
const settle = (op, response, error) => act(async () => (error ? op.reject(new Error(error)) : op.resolve(response)));
const settleAudit = (pending, project, taskId, error = null) => settle(pending[project.path].spawn, auditResult(project, taskId), error);
const settleMerge = (pending, project, error = null) => settle(pending[project.path].merge, mergeResponse(project), error);
const emitSettled = (generation = "1") => act(async () => emit("pi:event", { kind: "pi", generation, payload: { type: "agent_settled" } }));
const runLogText = () => element('[aria-label="Run log drawer"]').textContent;
const dialogText = () => element('[role="dialog"]').textContent;
const spawnInProgress = () => element('[aria-label="Verification workspace"] form button[type=submit]').disabled;
const activeDelegation = () => document.querySelector('[aria-label="Active delegation"]')?.textContent ?? "";

function fill(input, value) {
  Object.getOwnPropertyDescriptor(Object.getPrototypeOf(input), "value").set.call(input, value);
  input.dispatchEvent(new Event("input", { bubbles: true }));
}

async function selectProject(project) {
  if (button("Show projects and chats")) await click(button("Show projects and chats"));
  const selector = '[role="button"][title="' + project.path + '"]';
  await click(element(selector));
  if (button("Show projects and chats")) await click(button("Show projects and chats"));
  expect(element(selector).getAttribute("aria-current"), "true");
}

const showInspector = async () => { const show = document.querySelector('button[title="Show inspector panel"]'); if (show) await click(show); };
const openRunLog = async () => { await showInspector(); if (button("Show run log")) await click(button("Show run log")); return runLogText(); };
const showVerification = async () => { await showInspector(); const show = document.querySelector('button[title="Show verification panel"]'); if (show) await click(show); };

async function prepareSpawn(taskId) {
  await showVerification();
  if (button("Spawn")) await click(button("Spawn"));
  await click(button("audit"));
  await act(async () => {
    fill(element('input[placeholder="unique-task-id"]'), taskId);
    fill(element("form textarea"), "Inspect " + taskId);
  });
}

const runAudit = async taskId => { await prepareSpawn(taskId); await click(button("Run Audit")); };

async function startMerge() {
  await showVerification();
  await click(button("Approve Spec for Merge"));
  await click(button("CAS Merge"));
  expect(button("Merging...")?.disabled, true);
}

async function withApp(run, commands = {}) {
  const pending = Object.fromEntries(projects.map(p => [p.path, { spawn: Promise.withResolvers(), merge: Promise.withResolvers() }]));
  const requests = [];
  let generation = 0;
  const sessions = projects.flatMap(p => ["Main chat", "Other chat"].map((name, i) => ({
    id: `${p.id}-${i}`, name, projectId: p.id, path: `${p.path}/${p.id}-${i}`, messageCount: 0, updatedAt: "2026-01-01T00:00:00Z",
  })));
  const connect = (project, sessionId = project.id + "-0") => emit("pi:event", {
    kind: "workspace", generation: String(++generation),
    payload: {
      phase: "connected", streaming: false,
      data: {
        projects, activeProjectId: project.id, sessions, activeSessionId: sessionId,
        messages: [], models: [selectedModel], selectedModel, thinkingLevels: ["high"],
        thinkingLevel: "high", commands: [], providers: [],
      },
    },
  });

  mockIPC((command, args) => {
    if (command in commands) return commands[command](args);
    switch (command) {
      case "pi_bootstrap": return connect(alpha);
      case "pi_switch_project": return connect(projects.find(p => p.path === args.path));
      case "pi_switch_session": return connect(projects.find(p => p.id === args.projectId), args.sessionId);
      case "list_handoffs": return [handoff(projects.find(p => p.path === args.repoPath))];
      case "list_run_log":
      case "list_delegation_results": return [];
      case "delegate_subagent":
        requests.push({ path: args.input.repo_path, taskId: args.input.task_id });
        return pending[args.input.repo_path].spawn.promise;
      case "approve_and_merge_handoff":
        requests.push({ path: args.repoPath, taskId: args.taskId, digest: args.approvedDigest });
        return pending[args.repoPath].merge.promise;
      default: throw new Error("Unexpected Tauri command " + command);
    }
  }, { shouldMockEvents: true });

  const root = createRoot(element("#app"));
  try {
    await act(async () => root.render(createElement(App)));
    await run(pending, requests);
  } finally {
    await act(async () => root.unmount());
    clearMocks();
  }
}

async function spawnAcrossProjects(reject) {
  await withApp(async (pending, requests) => {
    await runAudit("alpha-audit");
    expect(activeDelegation().includes("alpha-audit"), true);
    await selectProject(beta);
    await prepareSpawn("beta-audit");

    const betaCouldStart = !spawnInProgress();
    if (betaCouldStart) await click(button("Run Audit"));
    await settleAudit(pending, alpha, "alpha-audit", reject ? rejection : null);
    const log = await openRunLog();
    expect({
      betaCouldStart,
      betaStillPending: spawnInProgress() && activeDelegation().includes("beta-audit"),
      betaStillCancellable: button("Cancel task")?.disabled === false,
      alphaResultVisible: bodyHas("alpha audit result"),
      alphaReceiptVisible: log.includes("alpha-audit"),
      alphaErrorVisible: bodyHas(rejection),
    }, { betaCouldStart: true, betaStillPending: true, betaStillCancellable: true, alphaResultVisible: false, alphaReceiptVisible: false, alphaErrorVisible: false });

    expect(requests, [{ path: alpha.path, taskId: "alpha-audit" }, { path: beta.path, taskId: "beta-audit" }]);
    await settleAudit(pending, beta, "beta-audit");
    expect({
      betaStillPending: spawnInProgress(),
      betaResultVisible: bodyHas("beta audit result"),
      betaReceiptVisible: runLogText().includes("beta-audit"),
    }, { betaStillPending: false, betaResultVisible: true, betaReceiptVisible: true });
  });
}

async function spawnAfterReturn() {
  await withApp(async (pending) => {
    await runAudit("alpha-audit");
    await selectProject(beta);
    await selectProject(alpha);
    await settleAudit(pending, alpha, "alpha-audit");
    await showVerification();
    const log = await openRunLog();
    expect({ oldDelegationShown: bodyHas("Inspect alpha-audit"), oldReceiptShown: log.includes("alpha-audit") }, { oldDelegationShown: false, oldReceiptShown: false });
  });
}

async function mergeAcrossProjects(reject) {
  await withApp(async (pending, requests) => {
    await startMerge();
    await click(button("Close merge queue"));
    await selectProject(beta);
    await startMerge();
    expect(requests, projects.map(p => ({ path: p.path, taskId: mergeTask, digest: digest(p) })));

    await settleMerge(pending, alpha, reject ? rejection : null);
    expect({
      betaStillMerging: button("Merging...")?.disabled === true,
      alphaCommitVisible: dialogText().includes(shortCommit(alpha)),
      alphaErrorVisible: dialogText().includes(rejection),
    }, { betaStillMerging: true, alphaCommitVisible: false, alphaErrorVisible: false });

    const betaError = "Beta merge failed";
    await settleMerge(pending, beta, reject ? null : betaError);
    if (reject) expect(dialogText().includes(shortCommit(beta)), true);
    else expect({ betaErrorVisible: dialogText().includes(betaError), canRetry: button("CAS Merge")?.disabled === false }, { betaErrorVisible: true, canRetry: true });

    await click(button("Close merge queue"));
    const receipts = await openRunLog();
    expect({
      alphaReceiptVisible: receipts.includes(shortCommit(alpha)),
      betaReceiptVisible: receipts.includes(shortCommit(beta)),
    }, { alphaReceiptVisible: false, betaReceiptVisible: reject });
  });
}

async function lateHandoff() {
  const initialHandoffs = Promise.withResolvers();
  let results = [];
  await withApp(async () => {
    results = [auditResult(alpha, mergeTask)];
    await emitSettled();
    await showVerification();
    await click(element('button[aria-pressed] [title="' + mergeTask + '"]').closest("button"));
    expect(bodyHas("alpha audit result"), true);
    await act(async () => initialHandoffs.resolve([handoff(alpha), handoff(alpha, "older-handoff")]));
    expect({
      completedResultVisible: bodyHas("alpha audit result"),
      olderHandoffVisible: bodyHas("Write task older-handoff"),
      staleHandoffVisible: bodyHas("Write task shared-task"),
    }, { completedResultVisible: true, olderHandoffVisible: true, staleHandoffVisible: false });
  }, { list_handoffs: () => initialHandoffs.promise, list_delegation_results: () => results });
}

async function historyAcrossWorkspaces(switchWorkspace) {
  const requests = [];
  const tree = preview => [{ id: "message", parentId: null, role: "user", preview, timestamp: "2026-01-01T00:00:00Z", depth: 0, isActiveBranch: true }];
  await withApp(async () => {
    await click(button("Open history tree"));
    await click(button("Open history tree"));
    await switchWorkspace();
    expect(requests.map(r => r.generation), ["1", "1"]);

    const stalePreview = "Previous chat history";
    await settle(requests[0], tree(stalePreview), false);
    await settle(requests[1], null, rejection);
    expect({ staleTree: bodyHas(stalePreview), staleError: bodyHas(rejection) }, { staleTree: false, staleError: false });

    const currentError = "Current history request failed";
    await click(button("Open history tree"));
    await settle(requests[2], null, currentError);
    expect(bodyHas(currentError), true);

    const currentPreview = "Current chat history";
    await click(button("Open history tree"));
    await settle(requests[3], tree(currentPreview), false);
    expect(dialogText().includes(currentPreview), true);
    expect(requests.map(r => r.generation), ["1", "1", "2", "2"]);
  }, {
    pi_get_tree: ({ expectedGeneration }) => {
      const req = Promise.withResolvers();
      requests.push({ ...req, generation: expectedGeneration });
      return req.promise;
    },
  });
}

async function selectOtherChat() {
  await click(button("Show projects and chats"));
  const otherChat = [...document.querySelectorAll('[role="listitem"]')].find(row => row.textContent.includes("Other chat"));
  await click(otherChat);
  expect(otherChat.getAttribute("aria-current"), "page");
}

async function latePollAfterCleanup() {
  const initial = {
    ...auditResult(alpha, mergeTask), mode: "unchecked",
    worktree_path: alpha.path + "/.verity/worktrees/" + mergeTask,
    base_commit: "e".repeat(40), candidate_commit: commit(alpha), summary: "Worker finished",
  };
  const confirmed = { ...initial, cleaned_up: true };
  const cleanup = Promise.withResolvers();
  const poll = Promise.withResolvers();
  const cleanupRequests = [];
  let results = [initial];
  await withApp(async () => {
    await showVerification();
    const review = () => element('[aria-label="Delegation result review"]').textContent;
    expect(review().includes("(cleaned up)"), false);
    await act(async () => fill(element('[aria-label="Delegation result review"] input'), initial.candidate_commit));
    results = poll.promise;
    await emitSettled();
    await click(button("Remove reviewed worker worktree"));
    expect(cleanupRequests, [{ repoPath: alpha.path, taskId: mergeTask, expectedCandidate: commit(alpha) }]);
    await settle(cleanup, confirmed, false);
    expect(review().includes("(cleaned up)"), true);

    await settle(poll, [initial, auditResult(alpha, "other-result")], false);
    expect({
      receiptVisible: review().includes("(cleaned up)"),
      cleanupDisabled: button("Worker cleaned up")?.disabled === true,
      otherResultVisible: bodyHas("other-result"),
    }, { receiptVisible: true, cleanupDisabled: true, otherResultVisible: true });

    results = [{ ...confirmed, summary: "Receipt from the next poll" }];
    await emitSettled();
    expect(review().includes("Receipt from the next poll"), true);
  }, {
    list_handoffs: () => [],
    list_delegation_results: () => results,
    cleanup_delegation: args => { cleanupRequests.push(args); return cleanup.promise; },
  });
}

async function providerModelSettings() {
  const saved = [];
  const otherSettings = { context_window: 262144, max_tokens: 32768 };
  let provider = { id: "local", name: "Local", api: "openai-completions",
    base_url: "http://localhost:1234/v1", models: ["legacy", "other"], has_api_key: true,
    model_overrides: { other: otherSettings } };
  const root = createRoot(element("#app"));
  const render = () => act(async () => root.render(createElement(ProvidersPane, {
    open: true, providers: [provider], onSave: async input => { saved.push(input); }, onDelete: async () => {},
  })));
  const limits = () => [...document.querySelectorAll('.vo-model-overrides input[type="number"]')];
  const flags = () => [...document.querySelectorAll('.vo-model-overrides input[type="checkbox"]')];
  const submit = () => act(async () => element("form").requestSubmit());
  try {
    await render();
    await click(button("Edit"));
    expect(limits().map(input => input.value), ["", ""]);
    expect(flags().map(input => input.checked), [true, true]);
    await act(async () => { fill(limits()[0], "8192"); fill(limits()[1], "8193"); });
    await submit();
    expect(saved.length, 0);
    await act(async () => { fill(limits()[0], "1000000"); fill(limits()[1], "65536"); });
    await click(flags()[0]);
    await click(flags()[1]);
    await submit();
    expect(saved[0].model_overrides, { other: otherSettings,
      legacy: { context_window: 1000000, max_tokens: 65536, reasoning: false, image_input: false } });
    expect(saved[0].api_key, undefined);
    provider = { ...provider, ...saved[0] };
    await render();
    await click(button("Edit"));
    expect(limits().map(input => input.value), ["1000000", "65536"]);
    expect(flags().map(input => input.checked), [false, false]);
    await click(button("Reset model defaults"));
    await submit();
    expect(saved[1].model_overrides, { other: otherSettings });
    await click(button("Edit"));
    await click(button("Remove"));
    await submit();
    expect(saved[2].models, ["other"]);
    expect(saved[2].model_overrides, { other: otherSettings });
  } finally {
    await act(async () => root.unmount());
  }
}

const cases = [
  ["provider model limits validate, save, reload and reset independently without clearing credentials", providerModelSettings],
  ["stale spawn success leaves the active project's delegation busy and cancellable", () => spawnAcrossProjects(false)],
  ["stale spawn rejection leaves the active project's delegation busy and shows no stale error", () => spawnAcrossProjects(true)],
  ["stale spawn success after leaving and returning does not restore the previous view's result", spawnAfterReturn],
  ["stale merge success leaves the active project's same-ID merge pending", () => mergeAcrossProjects(false)],
  ["stale merge rejection leaves the active project's same-ID merge pending", () => mergeAcrossProjects(true)],
  ["delayed initial handoffs keep the newer, polled delegation result visible", lateHandoff],
  ["history replies stay in their project", () => historyAcrossWorkspaces(() => selectProject(beta))],
  ["history replies stay in their session", () => historyAcrossWorkspaces(selectOtherChat)],
  ["a late poll preserves confirmed cleanup and accepts other and later results", latePollAfterCleanup],
];

async function main() {
  const results = [];
  for (const [name, run] of cases) {
    try { await run(); results.push({ name }); }
    catch (error) { results.push({ name, error: error instanceof Error ? error.stack ?? error.message : String(error) }); }
  }
  return results;
}

globalThis.__verityTestResults = main();
