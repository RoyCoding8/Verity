import { spawnSync } from "node:child_process";
import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

const uiDir = fileURLToPath(new URL("../ui", import.meta.url));
const pkg = JSON.parse(readFileSync(join(uiDir, "package.json"), "utf8"));
const lockPath = join(uiDir, "package-lock.json");
const lockPackages = existsSync(lockPath)
  ? JSON.parse(readFileSync(lockPath, "utf8")).packages ?? {}
  : {};

const directDeps = [
  ...Object.keys(pkg.dependencies ?? {}),
  ...Object.keys(pkg.devDependencies ?? {}),
];

const stale = [];
for (const name of directDeps) {
  const installedPath = join(uiDir, "node_modules", ...name.split("/"), "package.json");
  if (!existsSync(installedPath)) {
    stale.push(`${name} (missing)`);
    continue;
  }
  const expected = lockPackages[`node_modules/${name}`]?.version;
  if (!expected) continue;
  try {
    const installed = JSON.parse(readFileSync(installedPath, "utf8")).version;
    if (installed !== expected) {
      stale.push(`${name} (${installed ?? "unknown"} != ${expected})`);
    }
  } catch {
    stale.push(`${name} (unreadable)`);
  }
}

if (stale.length === 0) {
  process.exit(0);
}

console.log(`Syncing desktop/ui dependencies (${stale.join(", ")})...`);

const npmExec = process.env.npm_execpath;
const useNodeExec = Boolean(npmExec && /\.[cm]?js$/i.test(npmExec));
const result = useNodeExec
  ? spawnSync(process.execPath, [npmExec, "ci"], {
      cwd: uiDir,
      stdio: "inherit",
    })
  : spawnSync("npm", ["ci"], {
      cwd: uiDir,
      stdio: "inherit",
      shell: process.platform === "win32",
    });

if (result.error) throw result.error;
if (result.status !== 0) {
  process.exit(result.status ?? 1);
}
