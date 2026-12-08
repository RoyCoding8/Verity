import {
  createEditToolDefinition,
  createWriteToolDefinition,
  type ExtensionAPI,
} from "@earendil-works/pi-coding-agent";

async function configureWorker(pi: ExtensionAPI) {
  const { createWorkerPolicy, guardTool, selectedProvider } = await import("./worker-policy.mjs");
  const policy = createWorkerPolicy({
    mode: process.env.VERITY_WORKER_MODE,
    worktree: process.env.VERITY_WORKTREE,
  });
  const provider = selectedProvider(process.env);
  if (provider) {
    pi.registerProvider(provider.id, provider.config as Parameters<ExtensionAPI["registerProvider"]>[1]);
  }
  const cwd = policy.root ?? process.cwd();
  pi.registerTool(guardTool(createWriteToolDefinition(cwd, { operations: policy.operations }), policy));
  pi.registerTool(guardTool(createEditToolDefinition(cwd, { operations: policy.operations }), policy));
  const activate = () => {
    const available = new Set(pi.getAllTools().map((tool) => tool.name));
    pi.setActiveTools(policy.allowedTools.filter((name: string) => available.has(name)));
  };
  pi.on("session_start", activate);
  pi.on("tool_call", (event) => {
    if (!policy.allowedTools.includes(event.toolName)) {
      return { block: true, reason: `Verity ${policy.mode} worker does not allow ${event.toolName}` };
    }
  });
  pi.on("before_agent_start", (event) => {
    activate();
    const instruction = policy.mode === "audit"
      ? "Verity audit worker: no writable worktree. Only read, grep, find, and ls are enabled."
      : `Verity ${policy.mode} worker: assigned worktree is ${policy.root}. Use dedicated write/edit tools only inside this worktree. Shell is cooperative and has no OS sandbox. Never change controller or Git metadata. No delegation tools are available.`;
    return { systemPrompt: `${event.systemPrompt}\n\n${instruction}` };
  });
}

export default async function verityWorker(pi: ExtensionAPI) {
  try {
    await configureWorker(pi);
  } catch (error) {
    // Pi reports extension-load errors and continues with stock tools unless the child exits.
    const reason = error instanceof Error && error.message.startsWith("Verity worker policy:")
      ? error.message : "invalid worker configuration or unavailable Pi tool API";
    process.stderr.write(`Verity worker bootstrap rejected configuration: ${reason}\n`);
    process.exit(78);
  }
}
