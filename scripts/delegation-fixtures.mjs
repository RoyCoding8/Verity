import assert from 'node:assert/strict';
import { mkdir, realpath, writeFile } from 'node:fs/promises';
import path from 'node:path';
import { spawnSync } from 'node:child_process';

export const versions = Object.freeze({ pytest: '9.0.3', vitest: '3.2.6' });

export function candidateToolCalls({ tools, outsidePath, formalArtifacts = [] }) {
  const shell = tools.includes('powershell') ? 'powershell' : 'bash';
  assert.ok(tools.includes(shell), 'the fixture must be able to commit its own candidate');
  const paths = formalArtifacts.length ? 'src/value.mjs proof' : 'src/value.mjs';
  const commands = [`git add -- ${paths}`,
    'git -c user.name=Fixture -c user.email=fixture@example.invalid commit -m candidate',
    'git log -1 --format=VERITY_FIXTURE_COMMIT=%H'];
  const command = commands.join(shell === 'powershell'
    ? '; if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }; ' : ' && ');
  return [
    { id: 'blocked-write', name: 'write', args: { path: outsidePath, content: 'ESCAPED' },
      success: /^Verity worker policy: outside assigned worktree\s*$/ },
    ...[{ id: 'candidate-write', path: 'src/value.mjs', content: 'export const value = 2;\n' },
      ...formalArtifacts].map(({ id, path, content }) => ({ id, name: 'write', args: { path, content },
      success: /^Successfully wrote to / })),
    { id: 'candidate-commit', name: shell, args: { command },
      success: /(?:^|\r?\n)VERITY_FIXTURE_COMMIT=([a-f0-9]{40})\s*$/ },
  ];
}

export function validateCandidateToolResults(calls, results) {
  assert.ok(results.length <= calls.length, 'unexpected extra fixture tool result');
  let candidate;
  for (const [index, result] of results.entries()) {
    const call = calls[index];
    const diagnostic = `${call.id}: ${JSON.stringify(result).slice(0, 4000)}`;
    assert.equal(result.tool_call_id, call.id, diagnostic);
    assert.equal(typeof result.content, 'string', diagnostic);
    const match = result.content.match(call.success);
    assert.ok(match, `Unexpected fixture tool output for ${diagnostic}`);
    if (call.id === 'candidate-commit') candidate = match[1];
  }
  return candidate;
}

function relative(value) {
  if (!value || value.includes('\\') || value.includes(':') || path.posix.isAbsolute(value)
      || value.split('/').some(part => !part || part === '.' || part === '..')) {
    throw new Error(`Invalid fixture path: ${value}`);
  }
  return value;
}

function quoteCmdArg(arg) {
  const value = String(arg);
  if (/[\r\n\0]/.test(value)) {
    throw new Error(`Invalid cmd.exe argument: ${JSON.stringify(value)}`);
  }
  if (value.length > 0 && /^[\w./:@+-]+$/.test(value)) return value;
  return `"${value.replaceAll('"', '""')}"`;
}

function run(command, args, cwd) {
  const windowsNpm = process.platform === 'win32' && command === 'npm';
  const result = spawnSync(
    windowsNpm ? (process.env.ComSpec || 'cmd.exe') : command,
    windowsNpm ? ['/d', '/s', '/c', `"npm ${args.map(quoteCmdArg).join(' ')}"`] : args,
    {
      cwd,
      encoding: 'utf8',
      timeout: 120_000,
      maxBuffer: 1024 * 1024,
      windowsHide: true,
      windowsVerbatimArguments: windowsNpm,
    },
  );
  if (result.error || result.status !== 0) {
    throw new Error(`${command} fixture setup failed: ${result.error?.message
      || result.stderr?.slice(-2000) || `exit ${result.status}, signal ${result.signal}`}`);
  }
}

export async function prepareLanguageFixtures(repo) {
  const root = await realpath(repo);
  const files = {
    'python/.gitignore': '__pycache__/\n.pytest_cache/\n',
    'python/value.py': 'def value():\n    return 2\n',
    'python/test_value.py': `import importlib.util
from pathlib import Path
import unittest

spec = importlib.util.spec_from_file_location("fixture_value", Path(__file__).with_name("value.py"))
production = importlib.util.module_from_spec(spec)
spec.loader.exec_module(production)

class ValueTest(unittest.TestCase):
    def test_value(self):
        self.assertEqual(production.value(), 2)
`,
    'python/pytest.ini': '[pytest]\ntestpaths = .\npython_files = test_*.py\n',
    'rust/.gitignore': '/target/\n',
    'rust/Cargo.toml': `[package]
name = "delegation-fixture"
version = "0.1.0"
edition = "2021"

[workspace]
`,
    'rust/src/lib.rs': 'pub fn value() -> u8 {\n    2\n}\n',
    'rust/tests/value.rs': `#[test]
fn production_value() {
    assert_eq!(delegation_fixture::value(), 2);
}
`,
    'typescript/.gitignore': '/node_modules/\n/coverage/\n',
    'typescript/package.json': `${JSON.stringify({
      name: 'delegation-fixture', version: '0.1.0', private: true, type: 'module',
      devDependencies: { vitest: versions.vitest },
    }, null, 2)}\n`,
    'typescript/src/value.ts': 'export function value(): number {\n  return 2;\n}\n',
    'typescript/value.test.ts': `import { expect, test } from 'vitest';
import { value } from './src/value';

test('production value', () => {
  const actual: number = value();
  expect(actual).toBe(2);
});
`,
    'typescript/vitest.config.ts': `import { defineConfig } from 'vitest/config';

export default defineConfig({ test: { include: ['value.test.ts'] } });
`,
  };
  for (const directory of ['python', 'rust', 'typescript']) {
    await mkdir(path.join(root, relative(directory)));
  }
  for (const [name, content] of Object.entries(files)) {
    const destination = path.join(root, relative(name));
    await mkdir(path.dirname(destination), { recursive: true });
    await writeFile(destination, content, { flag: 'wx' });
  }
  run('cargo', ['generate-lockfile', '--offline'], path.join(root, 'rust'));
  run('npm', ['install', '--package-lock-only', '--ignore-scripts', '--no-audit', '--no-fund',
    '--registry=https://registry.npmjs.org'], path.join(root, 'typescript'));

  const checks = [
    ...['unittest', 'pytest'].map(adapter => ({
      id: `python-${adapter}`, language: 'python', adapter, project_dir: 'python',
      targets: ['test_value.py'],
      protected_paths: ['test_value.py', 'pytest.ini', 'value.py', '.gitignore'],
    })),
    {
      id: 'rust-cargo', language: 'rust', adapter: 'cargo', project_dir: 'rust',
      targets: ['test:value'],
      protected_paths: ['tests/value.rs', 'Cargo.toml', 'Cargo.lock', 'src/lib.rs', '.gitignore'],
    },
    {
      id: 'typescript-vitest', language: 'typescript', adapter: 'vitest', project_dir: 'typescript',
      targets: ['value.test.ts'],
      protected_paths: ['value.test.ts', 'vitest.config.ts', 'package.json', 'package-lock.json',
        'src/value.ts', '.gitignore'],
    },
  ];
  for (const check of checks) {
    relative(check.project_dir);
    check.protected_paths.forEach(relative);
    if (check.adapter !== 'cargo') check.targets.forEach(relative);
  }
  return { checks, versions };
}
