import * as fs from "node:fs";
import * as path from "node:path";

const readTools = Object.freeze(["read", "grep", "find", "ls"]);
const writeTools = Object.freeze([...readTools, "bash", ...(process.platform === "win32" ? ["powershell"] : []), "write", "edit"]);
const modes = Object.freeze({ audit: readTools, tested: writeTools, formal: writeTools, unchecked: writeTools });

function deny(reason) {
  throw new Error(`Verity worker policy: ${reason}`);
}

function samePath(a, b) {
  return path.relative(a, b) === "";
}

function components(value) {
  return value.slice(path.parse(value).root.length).split(path.sep).filter(Boolean);
}

function checkSpelling(value) {
  if (typeof value !== "string" || !value || /[\x00-\x1f\x7f]/.test(value)) deny("invalid path");
  if (/^[\\/]{2}/.test(value) || /^[A-Za-z]:(?![\\/])/.test(value)) deny("UNC, device, or drive-relative path");
  if (process.platform !== "win32" && /[\\:]/.test(value)) deny("non-native Windows path");
  if (process.platform === "win32" && /^[\\/]/.test(value)) deny("path must name its drive");
  const body = value.replace(/^[A-Za-z]:[\\/]/, "");
  for (const part of body.split(/[\\/]/)) {
    if (part === "..") deny("parent traversal");
    if (part !== "." && /[. ]$/.test(part)) deny("ambiguous trailing dot or space");
    if (/[<>:"|?*]/.test(part) || /^(con|prn|aux|nul|com[1-9\u00b9\u00b2\u00b3]|lpt[1-9\u00b9\u00b2\u00b3])(?:\.|$)/i.test(part)) {
      deny("Windows stream or device name");
    }
    if (process.platform === "win32" && /~[0-9]/.test(part)) deny("Windows short-name alias");
  }
}

function inspect(value) {
  const stat = fs.lstatSync(value, { throwIfNoEntry: false });
  if (!stat) return undefined;
  if (stat.isSymbolicLink()) deny("symlink or junction traversal");
  if (!samePath(fs.realpathSync.native(value), value)) deny("non-canonical filesystem alias");
  if (!stat.isDirectory() && (!stat.isFile() || stat.nlink !== 1)) deny("special file or hardlink");
  return stat;
}

export function createWorkerPolicy({ mode, worktree }) {
  if (!Object.hasOwn(modes, mode)) deny("unknown worker mode");
  const allowedTools = modes[mode];
  if (mode === "audit") {
    const blocked = () => deny("audit has no writable worktree");
    return Object.freeze({ mode, root: undefined, allowedTools, resolve: blocked,
      operations: Object.freeze({ mkdir: blocked, writeFile: blocked, readFile: blocked, access: blocked }) });
  }
  if (process.platform === "win32" && typeof worktree === "string" && /^\\\\\?\\[A-Za-z]:\\/.test(worktree)) {
    worktree = worktree.slice(4);
  }
  checkSpelling(worktree);
  if (!path.isAbsolute(worktree)) deny("worktree must be absolute");
  const root = path.normalize(worktree);
  let ancestor = path.parse(root).root;
  for (const part of components(root)) {
    ancestor = path.join(ancestor, part);
    if (!inspect(ancestor)?.isDirectory()) deny("worktree ancestor is not a directory");
  }
  const identity = inspect(root);
  if (!identity?.isDirectory()) deny("worktree is not a directory");

  function resolve(value) {
    checkSpelling(value);
    const target = path.resolve(root, value);
    const relative = path.relative(root, target);
    if (relative === ".." || relative.startsWith(`..${path.sep}`) || path.isAbsolute(relative)) deny("outside assigned worktree");
    if (relative.split(path.sep).some((part) => /^(\.git|\.verity)$/i.test(part))) deny("controller or Git metadata");
    let current = path.parse(root).root;
    for (const part of components(root)) {
      current = path.join(current, part);
      if (!inspect(current)?.isDirectory()) deny("worktree ancestor changed");
    }
    const stat = inspect(root);
    if (stat?.dev !== identity.dev || stat?.ino !== identity.ino) deny("worktree identity changed");
    for (const part of relative.split(path.sep).filter(Boolean)) {
      current = path.join(current, part);
      inspect(current);
    }
    return target;
  }

  function withFile(value, flags, action) {
    const target = resolve(value);
    const fd = fs.openSync(target, flags | (fs.constants.O_NOFOLLOW || 0));
    try {
      const opened = fs.fstatSync(fd);
      const named = fs.lstatSync(resolve(target));
      if (!opened.isFile() || opened.nlink !== 1 || opened.dev !== named.dev || opened.ino !== named.ino) {
        deny("file identity changed or hardlink");
      }
      return action(fd);
    } finally {
      fs.closeSync(fd);
    }
  }

  const operations = Object.freeze({
    async mkdir(value) {
      const target = resolve(value);
      let current = root;
      for (const part of path.relative(root, target).split(path.sep).filter(Boolean)) {
        current = path.join(current, part);
        resolve(current);
        if (!fs.existsSync(current)) fs.mkdirSync(current);
        if (!inspect(current)?.isDirectory()) deny("parent is not a directory");
      }
    },
    async writeFile(value, content) {
      const target = resolve(value);
      const flags = fs.existsSync(target) ? fs.constants.O_WRONLY : fs.constants.O_WRONLY | fs.constants.O_CREAT | fs.constants.O_EXCL;
      withFile(target, flags, (fd) => {
        fs.ftruncateSync(fd, 0);
        fs.writeFileSync(fd, content, "utf8");
      });
    },
    async readFile(value) {
      return withFile(value, fs.constants.O_RDONLY, (fd) => fs.readFileSync(fd));
    },
    async access(value) {
      fs.accessSync(resolve(value), fs.constants.R_OK | fs.constants.W_OK);
    },
  });
  return Object.freeze({ mode, root, allowedTools, resolve, operations });
}

export function guardTool(tool, policy) {
  return {
    ...tool,
    execute(id, input, signal, onUpdate, ctx) {
      const target = policy.resolve(input.path);
      return tool.execute(id, { ...input, path: target }, signal, onUpdate, { ...ctx, cwd: policy.root });
    },
  };
}

const apiMap = Object.freeze({
  openai_compatible: "openai-completions", custom: "openai-completions",
  anthropic: "anthropic-messages", google: "google-generative-ai",
});
const allowedOverrideKeys = new Set(["context_window", "max_tokens", "reasoning", "image_input"]);

function isPlainObject(value) {
  if (value === null || typeof value !== "object" || Array.isArray(value)) return false;
  const proto = Object.getPrototypeOf(value);
  return proto === Object.prototype || proto === null;
}

export function selectedProvider(env) {
  const entries = JSON.parse(env.VERITY_DESKTOP_PROVIDERS || "[]");
  if (!Array.isArray(entries) || entries.length > 1) deny("expected zero or one selected custom provider");
  if (!entries.length) return undefined;
  const entry = entries[0];
  if (!entry || typeof entry !== "object" || typeof entry.id !== "string" || !entry.id.trim() ||
    typeof entry.base_url !== "string" || !entry.base_url.trim()) deny("invalid selected provider");
  const id = entry.id.trim();
  const baseUrl = entry.base_url.trim();
  const url = new URL(baseUrl);
  if (!["http:", "https:"].includes(url.protocol)) deny("invalid provider URL protocol");
  const keyName = typeof entry.api_key_env === "string" ? entry.api_key_env.trim() : "";
  if (keyName && !/^VERITY_DESKTOP_KEY_[A-Za-z0-9_]+$/.test(keyName)) deny("invalid provider credential variable");
  const local = ["localhost", "127.0.0.1", "::1", "[::1]"].includes(url.hostname.toLowerCase());
  if (keyName && !env[keyName]) deny("selected provider credential missing");
  if (!keyName && !local) deny("selected remote provider credential missing");
  const api = typeof entry.api === "string" && entry.api.trim() ? entry.api.trim() : "openai-completions";
  const models = Array.isArray(entry.models) ? [...new Set(entry.models.filter((v) => typeof v === "string").map((v) => v.trim()).filter(Boolean))] : [];
  if (!models.length) deny("selected custom provider has no models");
  let rawOverrides = {};
  if (entry.model_overrides !== undefined) {
    if (!isPlainObject(entry.model_overrides)) deny("invalid model_overrides");
    const modelSet = new Set(models);
    for (const key of Object.keys(entry.model_overrides)) {
      if (!modelSet.has(key)) deny(`model overrides reference unknown model '${key}'`);
    }
    rawOverrides = entry.model_overrides;
  }
  return { id, config: {
    name: typeof entry.name === "string" && entry.name.trim() ? entry.name.trim() : id,
    baseUrl, api: Object.hasOwn(apiMap, api) ? apiMap[api] : api,
    apiKey: keyName ? `$${keyName}` : "verity-no-key",
    models: models.map((id) => {
      let overrides = {};
      if (Object.hasOwn(rawOverrides, id)) {
        const settings = rawOverrides[id];
        if (!isPlainObject(settings)) deny(`invalid model overrides for ${id}`);
        overrides = settings;
      }
      for (const key of Object.keys(overrides)) {
        if (!allowedOverrideKeys.has(key)) deny(`invalid model overrides for ${id}`);
      }
      const contextWindow = Object.hasOwn(overrides, "context_window") ? overrides.context_window : 128000;
      if (typeof contextWindow !== "number" || !Number.isInteger(contextWindow) || contextWindow <= 0 || contextWindow > 0xffffffff) {
        deny(`invalid model overrides for ${id}`);
      }
      const maxTokens = Object.hasOwn(overrides, "max_tokens") ? overrides.max_tokens : Math.min(16384, contextWindow);
      if (typeof maxTokens !== "number" || !Number.isInteger(maxTokens) || maxTokens <= 0 || maxTokens > contextWindow) {
        deny(`invalid model overrides for ${id}`);
      }
      if (Object.hasOwn(overrides, "reasoning") && typeof overrides.reasoning !== "boolean") {
        deny(`invalid model overrides for ${id}`);
      }
      if (Object.hasOwn(overrides, "image_input") && typeof overrides.image_input !== "boolean") {
        deny(`invalid model overrides for ${id}`);
      }
      const reasoning = Object.hasOwn(overrides, "reasoning") ? overrides.reasoning : true;
      const imageInput = Object.hasOwn(overrides, "image_input") ? overrides.image_input : true;
      return { id, name: id, reasoning,
        input: imageInput ? ["text", "image"] : ["text"],
        cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 }, contextWindow, maxTokens };
    }),
  } };
}
