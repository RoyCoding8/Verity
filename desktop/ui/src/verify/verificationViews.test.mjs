import assert from "node:assert/strict";
import { after, test } from "node:test";
import { fileURLToPath } from "node:url";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { createServer } from "vite";

const noop = () => {};
const render = (component, props) => renderToStaticMarkup(createElement(component, props));
const digest = "a1".repeat(32);
const cleanHandoff = {
  task_id: "example",
  base_commit: "b".repeat(40),
  candidate_commit: "c".repeat(40),
  verifier: "kani",
  changed_paths: ["src/lib.rs"],
  extracted_spec: "fn verify()",
  back_translation: null,
  hygiene_clean: true,
  hygiene_violations: [],
  verdict: { status: "pass", reason: "Verified", checks_passed: 1, probes_satisfied: 1 },
  spec_digest: digest,
};

function enabledButton(markup, label) {
  const match = [...markup.matchAll(/<button\b([^>]*)>(.*?)<\/button>/gs)].find(([, , content]) => content.endsWith(label));
  assert.ok(match, `Missing button ${label}`);
  return !/\bdisabled(?:=|\s|$)/.test(match[1]);
}

const inspectorProps = (overrides = {}) => ({
  activeTitle: "Main chat",
  projectName: "verity",
  projectPath: "/workspace/verity",
  stats: null,
  isCompacting: false,
  onCompactContext: noop,
  onOpenInFileExplorer: noop,
  subagents: [],
  activeTab: { kind: "main", sessionId: "sess-1", title: "Main chat" },
  parentTitle: null,
  parentRunning: false,
  onJumpToParent: noop,
  onOpenSubagentTab: noop,
  onOpenSpecReview: noop,
  onOpenMergeQueue: noop,
  mergeQueueCount: 0,
  onToggleRunLog: noop,
  runLogOpen: false,
  verificationOpen: false,
  onToggleVerification: noop,
  pendingHandoffCount: 0,
  ...overrides,
});

const extUiProps = (overrides = {}) => ({
  dialogs: [],
  snackbars: [],
  widgets: [],
  onRespond: noop,
  onDismissSnackbar: noop,
  onDismissWidget: noop,
  ...overrides,
});

let sharedServer;
async function getVerifyServer() {
  if (!sharedServer) {
    sharedServer = await createServer({
      root: fileURLToPath(new URL("../..", import.meta.url)),
      server: { middlewareMode: true, ws: false },
      optimizeDeps: { noDiscovery: true, include: [] },
      appType: "custom",
      logLevel: "error",
    });
  }
  return sharedServer;
}
after(() => sharedServer?.close());

test("Tauri link rejection surfaces the error without opening a browser window", async (t) => {
  const server = await getVerifyServer();
  const { handleExternalLinkClick, handleLocalPathClick } = await server.ssrLoadModule("/src/components/ChatTranscript.tsx");
  const url = "https://example.com/";
  const error = "External URL rejected";
  const invoke = t.mock.fn(async () => { throw error; });
  const open = t.mock.fn();
  const preventDefault = t.mock.fn();
  const notify = t.mock.fn();
  const previousWindow = globalThis.window;
  try {
    globalThis.window = { __TAURI_INTERNALS__: { invoke }, open };
    await handleExternalLinkClick({ preventDefault }, url, notify);
    assert.equal(preventDefault.mock.callCount(), 1);
    assert.deepEqual(invoke.mock.calls[0]?.arguments.slice(0, 2), ["pi_open_external_url", { url }]);
    assert.equal(open.mock.callCount(), 0);
    assert.deepEqual(notify.mock.calls[0]?.arguments, [error, "error"]);

    await handleLocalPathClick({ preventDefault }, "crates/verity-core/src/url.rs:355", "/repo", notify);
    assert.equal(preventDefault.mock.callCount(), 2);
    assert.deepEqual(invoke.mock.calls[1]?.arguments.slice(0, 2), [
      "pi_open_local_path",
      { rawPath: "crates/verity-core/src/url.rs:355", workspacePath: "/repo" },
    ]);
    assert.equal(open.mock.callCount(), 0);
  } finally {
    if (previousWindow === undefined) delete globalThis.window;
    else globalThis.window = previousWindow;
  }
});

test("verification views display decisions made from persisted handoff and merge state", async () => {
  const server = await getVerifyServer();
  const { SpecReviewDrawer } = await server.ssrLoadModule("/src/components/SpecReviewDrawer.tsx");
  const { MergeQueueModal } = await server.ssrLoadModule("/src/components/MergeQueueModal.tsx");
  const { RunLogDrawer } = await server.ssrLoadModule("/src/components/RunLogDrawer.tsx");

  const reviewCases = [
    { label: "passing handoff", expected: true },
    { label: "failed hygiene flag", handoff: { hygiene_clean: false } },
    { label: "reported hygiene violation", handoff: { hygiene_violations: [{ rule: "example", path: "src/lib.rs", line: 2, detail: "Review required" }] } },
    ...["counterexample", "inconclusive", "invalid_report"].map((status) => ({
      label: status, handoff: { verdict: { ...cleanHandoff.verdict, status } },
    })),
    { label: "approval in progress", props: { submitting: true }, button: "Approving…" },
    { label: "already approved", props: { approved: true }, button: "Approved for Merge" },
  ];
  for (const { label, handoff, props, expected = false, button = "Approve Spec for Merge" } of reviewCases) {
    const html = render(SpecReviewDrawer, { handoff: { ...cleanHandoff, ...handoff }, onApprove: noop, onReject: noop, ...props });
    assert.equal(enabledButton(html, button), expected, label);
  }

  const handoffWithDiff = { ...cleanHandoff, diff_text: "@@ -1,1 +1,1 @@\n+verified" };
  const diffHtml = render(SpecReviewDrawer, { handoff: handoffWithDiff, diffText: handoffWithDiff.diff_text, onApprove: noop, onReject: noop });
  assert.match(diffHtml, /Changed Paths &amp; Implementation Diff/);

  const mergeEntry = {
    taskId: cleanHandoff.task_id, targetRef: "refs/heads/main", worktreePath: ".verity/worktrees/example",
    handoff: cleanHandoff, approvedDigest: digest, mergeTree: { kind: "unchecked" }, mergeState: "ready",
  };
  const mergeCases = [
    { label: "ready", expected: true },
    { label: "current branch", entry: { targetRef: "HEAD" }, expected: true },
    { label: "normalized digest", entry: { approvedDigest: ` ${digest.toUpperCase()} ` }, expected: true },
    { label: "digest mismatch", entry: { approvedDigest: "f".repeat(64) } },
    { label: "missing digest", entry: { approvedDigest: "" } },
    { label: "conflicting tree", entry: { mergeTree: { kind: "conflict", conflictedPaths: ["src/lib.rs"] } } },
    { label: "in-flight merge", entry: { mergeState: "merging" }, button: "Merging..." },
    { label: "completed merge", entry: { mergeState: "merged" }, button: "Merged" },
    { label: "retryable error", entry: { mergeState: "error", errorMessage: "Retry" }, expected: true },
  ];
  for (const { label, entry, expected = false, button = "CAS Merge" } of mergeCases) {
    const html = render(MergeQueueModal, { open: true, entries: [{ ...mergeEntry, ...entry }], onTriggerMerge: noop, onClose: noop });
    assert.equal(enabledButton(html, button), expected, label);
    if (entry?.targetRef === "HEAD") assert.match(html, /Current checked-out branch \(HEAD\)/);
  }

  const log = render(RunLogDrawer, {
    rawLines: [JSON.stringify({ task_id: "example", kind: "merged", detail: "Merge completed" }), "Unparseable line from a prior run"],
  });
  assert.match(log, /Merge completed/);
  assert.match(log, /Unparseable line from a prior run/);
});

test("InspectorPanel, SubagentTabView, and unified SettingsModal render cleanly", async () => {
  const server = await getVerifyServer();
  const { InspectorPanel } = await server.ssrLoadModule("/src/components/InspectorPanel.tsx");
  const { SubagentTabView } = await server.ssrLoadModule("/src/components/SubagentTabView.tsx");
  const { SettingsModal } = await server.ssrLoadModule("/src/components/settings/SettingsModal.tsx");
  const { parseArgsString, parseKeyValueLines, parseMcpJsonImport } = await server.ssrLoadModule("/src/components/settings/McpPane.tsx");
  const { ChatTranscript, StructuredContent, ThinkingRow, ToolCallRow, resolveNoticeTone } = await server.ssrLoadModule("/src/components/ChatTranscript.tsx");
  const { HistoryTreeModal } = await server.ssrLoadModule("/src/components/HistoryTreeModal.tsx");
  const { ExtensionUiLayer } = await server.ssrLoadModule("/src/components/ExtensionUiLayer.tsx");
  const { resolveCompletions, applyCompletionText } = await server.ssrLoadModule("/src/components/Composer.tsx");
  const { mergeSlashCommands } = await server.ssrLoadModule("/src/lib/slashCommands.ts");

  const doneTask = {
    taskId: "sub-1",
    goal: "Test subagent",
    mode: "formal",
    status: "completed",
    verifier: "kani",
    worktreePath: null,
    writeScope: [],
    budget: { toolCallsUsed: 2, toolCallsLimit: 10, wallClockSecsUsed: 4.4, wallClockSecsLimit: 60 },
    handoff: cleanHandoff,
  };

  const inspectorHtml = render(InspectorPanel, inspectorProps({
    activeTitle: "Test subagent",
    stats: { contextTokens: 20480, contextWindow: 320000, contextUsagePercent: 6.4 },
    subagents: [doneTask],
    activeTab: { kind: "subagent", taskId: "sub-1", parentSessionId: "sess-1", title: "Test subagent", status: "completed" },
    parentTitle: "Launch test subagent",
    mergeQueueCount: 2,
    canCopyChat: true,
    onCopyChat: noop,
  }));
  for (const pat of [
    /Open in File Explorer/, /Initialize Git/, /6\.4% · 20k\/320k/, /Compact context/,
    /Launch test subagent/, /Previous agents \(1\)/, /aria-expanded="true"/, /↑/,
    /Workspace Actions/, /Copy chat/, /Merge Queue/, /Run Log/, /Verification/, /ip-pill-dot/,
  ]) assert.match(inspectorHtml, pat);

  const runningTask = { ...doneTask, taskId: "sub-run", goal: "Audit live worker", status: "running", budget: { toolCallsUsed: 1, toolCallsLimit: 10, wallClockSecsUsed: 4, wallClockSecsLimit: 60 } };
  const runningInspectorHtml = render(InspectorPanel, inspectorProps({ subagents: [runningTask, doneTask] }));
  assert.match(runningInspectorHtml, /Running \(1\)/);
  assert.match(runningInspectorHtml, /4s/);

  const nestedStatsHtml = render(InspectorPanel, inspectorProps({
    stats: { tokens: { total: 150000 }, contextUsage: { tokens: 12000, contextWindow: 200000, percent: 6 } },
    activeTab: { kind: "main", sessionId: "s-1", title: "Main chat" },
  }));
  assert.match(nestedStatsHtml, /6\.0%/);
  assert.match(nestedStatsHtml, /12k\/200k/);
  assert.doesNotMatch(nestedStatsHtml, /150k/);

  const toolHtml = render(ToolCallRow, {
    tool: { id: "t1", name: "bash", status: "error", command: "cargo test", exitCode: 101, partialOutput: "\u001b[31mFAIL\u001b[0m" },
  });
  assert.match(toolHtml, /cargo test/);
  assert.match(toolHtml, /exit 101/);

  const thinkHtml = render(ThinkingRow, { thinking: "## **Check `scope.rs`**", defaultExpanded: false });
  assert.match(thinkHtml, /Check scope\.rs/);
  assert.doesNotMatch(thinkHtml, /\*\*/);

  const thinkLinkHtml = render(ThinkingRow, {
    thinking: "Check [scope](crates/verity-core/src/scope.rs:12) next.",
    defaultExpanded: true,
    workspacePath: "/workspace/verity",
  });
  assert.match(thinkLinkHtml, /data-verity-path="crates\/verity-core\/src\/scope\.rs:12"/);

  const noticeHtml = render(ChatTranscript, {
    messages: [{ id: "n1", role: "notice", customType: "verity-subagent-complete", content: "Subagent **done**.", timestamp: "10:15 AM" }],
    isStreaming: false, liveTools: [], retryBanner: null, onAbortRetry: noop, onExternalLinkError: noop,
  });
  assert.match(noticeHtml, /Subagent completed/);
  assert.match(noticeHtml, /<strong>done<\/strong>/);

  const mdHtml = render(StructuredContent, {
    content: "[win](C:/Temp/report.md) [uri](file:///C:/Temp/report.md) [readme](README.md:10) [q](https://example.com/r?view=full&page=2) ![bad](file:///C:/Temp/x.png)",
    workspacePath: "/workspace/verity",
  });
  assert.match(mdHtml, /data-verity-path="C:\/Temp\/report\.md"/);
  assert.match(mdHtml, /data-verity-path="file:\/\/\/C:\/Temp\/report\.md"/);
  assert.match(mdHtml, /data-verity-path="README\.md:10"/);
  assert.match(mdHtml, /href="https:\/\/example\.com\/r\?view=full&amp;page=2"/);
  assert.doesNotMatch(mdHtml, /&amp;amp;|<img/);

  const subagentHtml = render(SubagentTabView, {
    taskId: "sub-1", title: "Test subagent", parentTitle: "Launch test subagent", repoPath: null, task: doneTask,
    thinkingDisplayMode: "concise", thinkingExpandedOverrides: {},
    onToggleThinkingExpanded: noop, onJumpToParent: noop, onOpenSpecReview: noop,
  });
  for (const pat of [/Subagent of/, /Sent by another agent/, /Worked for 4\.4s/, /Open Spec Review/]) {
    assert.match(subagentHtml, pat);
  }

  const baseSettingsProps = {
    open: true, onClose: noop, autoBackgroundAfterSecs: 120, thinkingDisplayMode: "concise",
    theme: "dark", onToggleTheme: noop,
    providers: [{ id: "local", name: "Local LLM", api: "openai-completions", base_url: "http://127.0.0.1:8000/v1", models: ["llama3"], sign_in_url: null, has_api_key: true }],
    onSaveProvider: async () => {}, onDeleteProvider: async () => {},
    autoCompactionEnabled: true, autoRetryEnabled: true, steeringMode: "one-at-a-time", followUpMode: "one-at-a-time",
    onToggleAutoCompaction: noop, onToggleAutoRetry: noop, onChangeSteeringMode: noop, onChangeFollowUpMode: noop,
    onCycleModel: noop, onCycleThinkingLevel: noop, stats: null, onRefreshStats: noop, commands: [], onInsertCommand: noop,
    canRedoRevert: true, lastRevertedFiles: ["src/App.tsx"], onRedoRevert: noop,
    onOpenHistoryTree: noop, onOpenFork: noop, onCompactContext: noop,
    sessions: [{ id: "arch-1", name: "Archived thread", archived: true, projectId: "proj-1" }],
    projects: [{ id: "proj-1", name: "verity", path: "/workspace/verity" }],
    onArchiveSession: noop, onDeleteSession: noop,
  };
  for (const [section, patterns] of [
    ["general", [/Settings/, /placeholder="Search"/, /Auto-background subagents after \(seconds\)/, /subagent delegations/, /Thinking display mode/, /Concise/, /Verbose/]],
    ["appearance", [/Color theme/, /Dark/, /Light/]],
    ["providers", [/Local LLM/, /Key saved/, /Scan for models/]],
    ["mcp", [/User \(Global\)/, /Workspace/, /Add MCP server/, /Server Name/, /Transport/]],
    ["session", [/Auto-Compaction/, /Auto-Retry/, /Steering Mode/, /Follow-Up Mode/, /Session Stats/, /Slash Commands/]],
    ["snapshots", [/History Tree/, /Inspect session branches and fork from any user checkpoint/, /Fork from Checkpoint/, /Redo revert/, /src\/App\.tsx/]],
    ["archive", [/Archived thread/, /Restore/, /Delete/]],
  ]) {
    const html = render(SettingsModal, { ...baseSettingsProps, initialSection: section });
    for (const pattern of patterns) assert.match(html, pattern, `section=${section} missing ${pattern}`);
  }

  assert.deepEqual(parseArgsString('-y "@scope/pkg name" --flag=1'), ["-y", "@scope/pkg name", "--flag=1"]);
  assert.deepEqual(parseKeyValueLines("API_KEY=${KEY}\nPORT=8080", "=", "Env"), { entries: { API_KEY: "${KEY}", PORT: "8080" } });
  assert.deepEqual(parseKeyValueLines("Authorization: Bearer ${TOK}", ":", "Header"), { entries: { Authorization: "Bearer ${TOK}" } });
  const imported = parseMcpJsonImport('{"mcpServers":{"fs":{"command":"npx","args":["-y","@modelcontextprotocol/server-filesystem","."]},"docs":{"url":"https://docs.example.com/mcp"}}}');
  assert.equal("servers" in imported && imported.servers.length, 2);
  const sseRejected = parseMcpJsonImport('{"legacy":{"type":"sse","url":"https://example.com/sse"}}');
  assert.equal("error" in sseRejected && /SSE/i.test(sseRejected.error), true);

  const historyHtml = render(HistoryTreeModal, {
    open: true, onForkFromNode: noop, onClose: noop,
    nodes: [
      { id: "n-1", parentId: null, role: "user", preview: "Start", timestamp: "10:00", depth: 0, isActiveBranch: false, isActive: true, canFork: true },
      { id: "n-2", parentId: "n-1", role: "system", preview: "Compacted", timestamp: "10:01", depth: 1, isActiveBranch: false, isActive: false, canFork: false, entryKind: "compaction", summary: "Summarized 12 turns" },
    ],
  });
  assert.match(historyHtml, /Active/);
  assert.match(historyHtml, /compaction/);
  assert.match(historyHtml, /Summarized 12 turns/);
  assert.equal((historyHtml.match(/>Fork</g) ?? []).length, 1);

  const extConfirmHtml = render(ExtensionUiLayer, extUiProps({
    dialogs: [{ id: "d1", kind: "confirm", title: "Proceed?", description: "Runs migration", options: [], timeoutMs: null }],
  }));
  assert.match(extConfirmHtml, /Runs migration/);
  const extInputHtml = render(ExtensionUiLayer, extUiProps({
    dialogs: [{ id: "d2", kind: "input", title: "Branch", description: "Target branch", placeholder: "main", prefill: "feat/x", options: [], timeoutMs: null }],
  }));
  assert.match(extInputHtml, /Target branch/);
  assert.match(extInputHtml, /placeholder="main"/);
  assert.match(extInputHtml, /value="feat\/x"/);
  const snackActionHtml = render(ExtensionUiLayer, extUiProps({
    snackbars: [{ id: "s1", message: "Exported session to /tmp/session.html", tone: "info", createdAtMs: 1, action: { label: "Open", path: "/tmp/session.html" } }],
    onOpenSnackbarPath: noop,
  }));
  assert.match(snackActionHtml, /\/tmp\/session\.html/);
  assert.match(snackActionHtml, /vo-snackbar-action[^>]*>Open<\/button>/);
  const selectEmptyHtml = render(ExtensionUiLayer, extUiProps({
    dialogs: [{ id: "d3", kind: "select", title: "Pick prefix", options: ["", "feat"], timeoutMs: null }],
  }));
  assert.match(selectEmptyHtml, /\(empty\)/);
  assert.equal(enabledButton(selectEmptyHtml, "Select"), true);

  for (const [notice, expectedTone, expectedLabel] of [
    [{ status: "failed", lifecycle: "cancelled", isError: true }, "warning", "Cancelled"],
    [{ status: "failed", lifecycle: "timed_out", isError: true }, "warning", "Timed out"],
    [{ status: "failed", lifecycle: "failed", isError: false }, "danger", "Failed"],
    [{ status: "completed", isError: true }, "danger", "Failed"],
    [{ status: "completed", lifecycle: "completed", isError: false }, "success", "Completed"],
  ]) {
    const res = resolveNoticeTone(notice);
    assert.equal(res.tone, expectedTone);
    assert.equal(res.label, expectedLabel);
  }

  const comp = resolveCompletions("/clfoo --flag", 3, mergeSlashCommands([]), [], [], null);
  assert.ok(comp && comp.triggerStart === 0 && comp.triggerEnd === 6);
  const applied = applyCompletionText("/clfoo --flag", comp, comp.items[0].insertText);
  assert.equal(applied.nextDraft, "/clone --flag");
  assert.equal(applied.nextCaret, 6);
});
