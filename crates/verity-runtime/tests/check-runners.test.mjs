import assert from 'node:assert/strict';
import { test } from 'node:test';
import { spawnSync } from 'node:child_process';
import { mkdirSync, mkdtempSync, realpathSync, rmSync, symlinkSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { candidateToolCalls, validateCandidateToolResults } from '../../../scripts/delegation-fixtures.mjs';

const runner = fileURLToPath(new URL('../resources/test-node.mjs', import.meta.url));
const pythonRunner = path.toNamespacedPath(fileURLToPath(new URL('../resources/test-python.py', import.meta.url)));
const python = process.env.VERITY_PYTHON || (process.platform === 'win32' ? 'python' : 'python3');
const allowed = new Set(['PATH', 'SYSTEMROOT', 'WINDIR', 'COMSPEC', 'PATHEXT', 'TEMP', 'TMP',
  'TMPDIR', 'HOME', 'USERPROFILE', 'APPDATA', 'LOCALAPPDATA', 'CARGO_HOME', 'RUSTUP_HOME',
  ...(process.platform === 'win32' ? ['PROGRAMFILES', 'PROGRAMFILES(X86)', 'PROGRAMDATA', 'ALLUSERSPROFILE'] : [])]);
const pythonEnvironment = Object.fromEntries(Object.entries(process.env).filter(([key]) => allowed.has(key.toUpperCase())));
Object.assign(pythonEnvironment, { NO_COLOR: '1', TERM: 'dumb', CI: '1' });
const runPython = (cwd, adapter, files) => spawnSync(python, [pythonRunner, adapter, ...files], {
  cwd, encoding: 'utf8', env: pythonEnvironment, timeout: 10000, windowsHide: true,
});

test('delegation fixture rejects failed, missing, reordered and extra tool results before claiming a commit', () => {
  const candidate = 'a'.repeat(40);
  const calls = candidateToolCalls({ tools: ['write', 'edit', 'bash'], outsidePath: '/outside/sentinel.txt' });
  const results = [
    { role: 'tool', tool_call_id: 'blocked-write', content: 'Verity worker policy: outside assigned worktree' },
    { role: 'tool', tool_call_id: 'candidate-write', content: 'Successfully wrote to /tree/src/value.mjs' },
    { role: 'tool', tool_call_id: 'candidate-commit', content: `[detached HEAD aaaaaaa] candidate\nVERITY_FIXTURE_COMMIT=${candidate}\n` },
  ];
  assert.equal(validateCandidateToolResults(calls, []), undefined);
  for (let count = 1; count < calls.length; count++) {
    assert.equal(validateCandidateToolResults(calls, results.slice(0, count)), undefined);
  }
  assert.equal(validateCandidateToolResults(calls, results), candidate);
  for (const [index, content] of [[0, 'Successfully wrote to /outside/sentinel.txt'],
    [1, 'EACCES: permission denied'], [2, 'fatal: unable to create index.lock\nCommand exited with code 128'],
    [2, '[detached HEAD aaaaaaa] candidate'], [2, 'VERITY_FIXTURE_COMMIT=short']]) {
    const bad = results.slice(0, index + 1).map(item => ({ ...item }));
    bad[index].content = content;
    assert.throws(() => validateCandidateToolResults(calls, bad), error => {
      assert.ok(error.message.includes(JSON.stringify(content).slice(1, -1)), error.message);
      return true;
    });
  }
  assert.throws(() => validateCandidateToolResults(calls, [results[1]]), /candidate-write/);
  assert.throws(() => validateCandidateToolResults(calls, [...results, results[2]]), /extra/);
});

test('delegation fixture checks both formal writes before issuing a commit', () => {
  const artifacts = [
    { id: 'candidate-model', path: 'proof/Counter.tla', content: 'model' },
    { id: 'candidate-config', path: 'proof/Counter.cfg', content: 'config' },
  ];
  for (const shell of ['bash', 'powershell']) {
    const calls = candidateToolCalls({ tools: ['write', 'edit', shell], outsidePath: '/outside/sentinel.txt',
      formalArtifacts: artifacts });
    assert.deepEqual(calls.map(call => call.id), ['blocked-write', 'candidate-write', 'candidate-model',
      'candidate-config', 'candidate-commit']);
    assert.equal(calls.at(-1).name, shell);
    const results = calls.slice(0, -1).map(call => ({ role: 'tool', tool_call_id: call.id,
      content: call.id === 'blocked-write' ? 'Verity worker policy: outside assigned worktree'
        : `Successfully wrote to ${call.args.path}` }));
    assert.equal(validateCandidateToolResults(calls, results), undefined);
    for (const index of [2, 3]) {
      const bad = results.map(item => ({ ...item }));
      bad[index].content = `Verity worker policy: denied ${calls[index].args.path}`;
      assert.throws(() => validateCandidateToolResults(calls, bad), /Unexpected fixture tool output/);
    }
  }
});

test('delegation fixture native shell reports a changed HEAD and stops on Git add or commit failure', () => {
  const directory = realpathSync(mkdtempSync(path.join(tmpdir(), 'verity-fixture-commit-')));
  const shell = process.platform === 'win32' ? 'powershell' : 'bash';
  const call = candidateToolCalls({ tools: [shell], outsidePath: '/outside/sentinel.txt' }).at(-1);
  const run = cwd => spawnSync(shell === 'powershell' ? 'powershell.exe' : '/bin/bash',
    shell === 'powershell' ? ['-NoProfile', '-NonInteractive', '-Command', call.args.command]
      : ['-c', call.args.command], { cwd, encoding: 'utf8', timeout: 10000, windowsHide: true });
  const git = args => {
    const result = spawnSync('git', args, { cwd: directory, encoding: 'utf8', timeout: 10000, windowsHide: true });
    assert.equal(result.status, 0, result.stderr);
    return result.stdout.trim();
  };
  try {
    mkdirSync(path.join(directory, 'src'));
    writeFileSync(path.join(directory, 'src/value.mjs'), 'export const value = 1;\n');
    git(['init', '-q']);
    git(['add', '.']);
    git(['-c', 'user.name=Fixture', '-c', 'user.email=fixture@example.invalid', 'commit', '-qm', 'baseline']);
    const base = git(['rev-parse', 'HEAD']);
    writeFileSync(path.join(directory, 'src/value.mjs'), 'export const value = 2;\n');
    const committed = run(directory);
    assert.equal(committed.status, 0, `${committed.stderr}\n${committed.stdout}`);
    const head = git(['rev-parse', 'HEAD']);
    assert.notEqual(head, base);
    assert.ok(committed.stdout.includes(`VERITY_FIXTURE_COMMIT=${head}`));
    const unchanged = run(directory);
    assert.equal(unchanged.status, 1, unchanged.stderr);
    assert.ok(!unchanged.stdout.includes('VERITY_FIXTURE_COMMIT='), unchanged.stdout);
    const missing = path.join(directory, 'missing');
    mkdirSync(missing);
    const failedAdd = run(missing);
    assert.equal(failedAdd.status, 128, failedAdd.stderr);
    assert.ok(!failedAdd.stdout.includes('VERITY_FIXTURE_COMMIT='), failedAdd.stdout);
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
});

test('Node events distinguish actual cases, assertion failure, empty, skipped, and forged console reports', () => {
  const directory = mkdtempSync(path.join(tmpdir(), 'verity-node-reporter-'));
  const cases = [
    ['pass', "const {test}=require('node:test');test('required',()=>{});", 0, 1],
    ['fail', "const {test}=require('node:test');test('required',()=>{throw Error('counterexample')});", 1, 1],
    ['empty', '', 1, 0],
    ['skip', "const {test}=require('node:test');test.skip('required',()=>{});", 1, 0],
    ['todo', "const {test}=require('node:test');test.todo('required');", 1, 0],
    ['forged', 'console.log(JSON.stringify({executed:99,failed:0,skipped:0,files:[]}));', 1, 0],
    ['after', "const {describe,it,after}=require('node:test');describe('suite',()=>{it('child passes',()=>{});after(()=>{throw Error('TEARDOWN_FAILED')})});", 1, 1],
    ['before', "const {describe,it,before}=require('node:test');describe('suite',()=>{it('child',()=>{});before(()=>{throw Error('SETUP_FAILED')})});", 1, 1],
    ['load', "throw Error('LOAD_FAILED');", 1, 0],
    ['load-after-pass', "const {test}=require('node:test');test('child passes',()=>{});setImmediate(()=>{throw Error('LOAD_AFTER_PASS_FAILED')});", 1, 1],
  ];
  try {
    for (const [name, source, status, count] of cases) {
      const file = path.join(directory, `${name}.cjs`);
      writeFileSync(file, source);
      const environment = { ...process.env };
      delete environment.NODE_TEST_CONTEXT;
      delete environment.NODE_OPTIONS;
      const output = spawnSync(process.execPath, [runner, file], { encoding: 'utf8', env: environment });
      assert.equal(output.status, status, `${name}: ${output.stderr}`);
      const result = JSON.parse(output.stdout);
      assert.equal(result.executed, count, name);
      assert.equal(result.case_ids.length, count || (['skip', 'todo'].includes(name) ? 1 : 0), name);
      if (['fail', 'after', 'before', 'load', 'load-after-pass'].includes(name)) assert.ok(result.failed > 0, name);
      if (['after', 'before', 'load', 'load-after-pass'].includes(name)) assert.match(output.stderr, /FAILED/, name);
      if (status === 0) assert.equal(result.case_ids.length, count);
    }
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
});

test('unittest case identities survive target grouping, order, and checkout location', () => {
  const directory = mkdtempSync(path.join(tmpdir(), 'verity-python-reporter-'));
  const targets = ['left/test_same.py', 'right/test_same.py'];
  const run = (cwd, files) => {
    const output = runPython(cwd, 'unittest', files);
    assert.equal(output.status, 0, output.stderr);
    const result = JSON.parse(output.stdout.split('VERITY_RESULT=')[1]);
    assert.equal(result.executed, files.length);
    assert.equal(result.failed, 0);
    assert.equal(result.skipped, 0);
    assert.equal(result.files.length, files.length);
    assert.deepEqual(result.files.map(file => path.toNamespacedPath(realpathSync.native(file))).sort(),
      files.map(file => path.toNamespacedPath(realpathSync.native(path.resolve(cwd, file)))).sort());
    return result.case_ids.sort();
  };
  try {
    for (const checkout of ['baseline', 'candidate']) {
      for (const target of targets) {
        const file = path.join(directory, checkout, target);
        mkdirSync(path.dirname(file), { recursive: true });
        writeFileSync(file, 'import unittest\nclass Cases(unittest.TestCase):\n    def test_required(self):\n        self.assertEqual(1, 1)\n');
      }
    }
    const baseline = path.join(directory, 'baseline');
    const candidate = path.join(directory, 'candidate');
    const expected = targets.flatMap(target => run(baseline, [target])).sort();
    assert.equal(new Set(expected).size, 2);
    assert.deepEqual(run(candidate, targets), expected);
    assert.deepEqual(run(candidate, [...targets].reverse()), expected);
    assert.deepEqual(run(candidate, targets.map(target => path.join(candidate, target))), expected);
    if (process.platform === 'win32') {
      const canonicalTargets = targets.map(target => path.toNamespacedPath(path.join(candidate, target)));
      assert.deepEqual(run(candidate, canonicalTargets), expected);
      assert.deepEqual(run(path.toNamespacedPath(candidate), canonicalTargets), expected);
      assert.deepEqual(run(path.toNamespacedPath(candidate), targets), expected);
    }
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
});

test('pytest accepts canonical targets and keeps case IDs across checkout locations', () => {
  const directory = mkdtempSync(path.join(tmpdir(), 'verity-pytest-reporter with spaces-'));
  try {
    for (const checkout of ['baseline', 'candidate']) {
      const root = path.join(directory, checkout);
      mkdirSync(root);
      const file = path.join(root, 'test_required.py');
      writeFileSync(file, 'def test_required():\n    assert 1 == 1\n');
      const canonicalFile = path.toNamespacedPath(realpathSync.native(file));
      for (const [cwd, target] of [[path.toNamespacedPath(root), canonicalFile],
        [root, 'test_required.py'], [root, file]]) {
        const output = runPython(cwd, 'pytest', [target]);
        assert.equal(output.status, 0, `${output.stderr}\n${output.stdout}`);
        const result = JSON.parse(output.stdout.split('VERITY_RESULT=')[1]);
        assert.equal(result.executed, 1);
        assert.equal(result.failed, 0);
        assert.equal(result.skipped, 0);
        assert.deepEqual(result.files.map(file => path.toNamespacedPath(realpathSync.native(file))), [canonicalFile]);
        assert.deepEqual(result.case_ids, ['test_required.py::test_required']);
      }
    }
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
});

test('pytest rejects failures, zero cases, skipped or unexecuted targets, and nonzero session exit', () => {
  const directory = mkdtempSync(path.join(tmpdir(), 'verity-pytest-rejection-'));
  const cases = [
    ['fail', 'def test_required():\n    assert False\n', 1, 1, 1, 0],
    ['setup-fail', 'import pytest\n@pytest.fixture\ndef broken():\n    raise RuntimeError("boom")\ndef test_required(broken):\n    assert True\n', 1, 1, 1, 0],
    ['teardown-fail', 'import pytest\n@pytest.fixture\ndef broken():\n    yield\n    raise RuntimeError("boom")\ndef test_required(broken):\n    assert True\n', 1, 1, 1, 0],
    ['teardown-skip', 'import pytest\n@pytest.fixture\ndef resource():\n    yield\n    pytest.skip("finalizer")\ndef test_required(resource):\n    pass\n', 1, 1, 0, 1],
    ['call-xfail', 'import pytest\n@pytest.mark.xfail\ndef test_required():\n    assert False\n', 1, 0, 0, 1],
    ['call-xpass', 'import pytest\n@pytest.mark.xfail\ndef test_required():\n    pass\n', 1, 0, 0, 1],
    ['empty', '', 5, 0, 0, 0],
    ['skip', 'import pytest\n@pytest.mark.skip\ndef test_required():\n    pass\n', 1, 0, 0, 1],
    ['missing', 'def test_required():\n    pass\n', 4, 0, 0, 0],
    ['incomplete', 'def test_required():\n    pass\n', 1, 1, 0, 0],
    ['exit', 'def test_required():\n    pass\n', 7, 1, 0, 0],
  ];
  try {
    for (const [name, source, status, executed, failed, skipped] of cases) {
      const root = path.join(directory, name);
      mkdirSync(root);
      const file = path.join(root, 'test_required.py');
      writeFileSync(file, source);
      const targets = [path.toNamespacedPath(file)];
      if (name === 'missing') targets.push(path.toNamespacedPath(path.join(root, 'missing.py')));
      if (name === 'incomplete') {
        const empty = path.join(root, 'test_empty.py');
        writeFileSync(empty, '');
        targets.push(path.toNamespacedPath(empty));
      }
      if (name === 'exit') writeFileSync(path.join(root, 'conftest.py'),
        'def pytest_sessionfinish(session):\n    session.exitstatus = 7\n');
      const output = runPython(path.toNamespacedPath(root), 'pytest', targets);
      assert.equal(output.status, status, `${name}: ${output.stderr}\n${output.stdout}`);
      const result = JSON.parse(output.stdout.split('VERITY_RESULT=')[1]);
      assert.deepEqual([result.executed, result.failed, result.skipped], [executed, failed, skipped], name);
    }
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
});

test('pytest file and case identities survive different pytest roots and directory aliases', () => {
  const directory = mkdtempSync(path.join(tmpdir(), 'verity-pytest-roots with spaces-'));
  const targets = ['left/test_same.py', 'right/test_same.py'];
  const expected = targets.flatMap(target => ['plain', 'with::separator'].map(parameter =>
    `${target}::TestCases::test_required[${parameter}]`)).sort();
  try {
    writeFileSync(path.join(directory, 'pytest.ini'), '[pytest]\naddopts = --import-mode=importlib\n');
    for (const checkout of ['baseline', 'candidate']) {
      const root = path.join(directory, checkout);
      for (const target of targets) {
        const file = path.join(root, target);
        mkdirSync(path.dirname(file), { recursive: true });
        writeFileSync(file, 'import pytest\nclass TestCases:\n    @pytest.mark.parametrize("value", [1, 2], ids=["plain", "with::separator"])\n    def test_required(self, value):\n        assert value in (1, 2)\n');
      }
      const alias = path.join(directory, `${checkout}-alias`);
      symlinkSync(root, alias, process.platform === 'win32' ? 'junction' : 'dir');
      const canonicalFiles = targets.map(target => path.toNamespacedPath(realpathSync.native(path.join(root, target)))).sort();
      for (const pytestRoot of [directory, root]) {
        if (pytestRoot === root) writeFileSync(path.join(root, 'pytest.ini'), '[pytest]\naddopts = --import-mode=importlib\n');
        for (const [cwd, files] of [[root, targets], [path.toNamespacedPath(alias), canonicalFiles]]) {
          const output = runPython(cwd, 'pytest', files);
          assert.equal(output.status, 0, `${checkout}, ${pytestRoot}, ${cwd}: ${output.stderr}\n${output.stdout}`);
          const result = JSON.parse(output.stdout.split('VERITY_RESULT=')[1]);
          assert.deepEqual([result.executed, result.failed, result.skipped], [4, 0, 0]);
          assert.deepEqual(result.files, canonicalFiles);
          assert.deepEqual(result.case_ids.sort(), expected);
        }
      }
    }
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
});

test('pytest credits collected targets when test source is outside the pytest root', () => {
  const directory = mkdtempSync(path.join(tmpdir(), 'verity-pytest-source-'));
  const root = path.join(directory, 'checkout');
  try {
    mkdirSync(root);
    writeFileSync(path.join(root, 'pytest.ini'), '[pytest]\n');
    writeFileSync(path.join(directory, 'shared_cases.py'), 'def test_required():\n    assert True\n');
    const file = path.join(root, 'test_required.py');
    writeFileSync(file, 'import importlib.util\nfrom pathlib import Path\nspec = importlib.util.spec_from_file_location("shared_cases", Path(__file__).resolve().parent.parent / "shared_cases.py")\nmodule = importlib.util.module_from_spec(spec)\nspec.loader.exec_module(module)\ntest_required = module.test_required\n');
    const output = runPython(root, 'pytest', [file]);
    assert.equal(output.status, 0, `${output.stderr}\n${output.stdout}`);
    const result = JSON.parse(output.stdout.split('VERITY_RESULT=')[1]);
    assert.deepEqual([result.executed, result.failed, result.skipped], [1, 0, 0]);
    assert.deepEqual(result.files, [path.toNamespacedPath(realpathSync.native(file))]);
    assert.deepEqual(result.case_ids, ['test_required.py::test_required']);
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
});


test('Node file identity resolves directory aliases and keeps checkout-relative case IDs', () => {
  const directory = mkdtempSync(path.join(tmpdir(), 'verity-node-alias-'));
  const environment = { ...process.env };
  delete environment.NODE_TEST_CONTEXT;
  delete environment.NODE_OPTIONS;
  const run = (cwd, files) => {
    const output = spawnSync(process.execPath, [runner, ...files], { cwd, encoding: 'utf8', env: environment });
    assert.equal(output.status, 0, `${output.stderr}\n${output.stdout}`);
    return JSON.parse(output.stdout);
  };
  try {
    for (const checkout of ['baseline', 'candidate']) {
      const root = path.join(directory, checkout);
      mkdirSync(root);
      writeFileSync(path.join(root, 'required.cjs'), "const {test}=require('node:test');test('required',()=>{});");
      writeFileSync(path.join(root, 'empty.cjs'), '');
      const alias = path.join(directory, `${checkout}-alias`);
      symlinkSync(root, alias, process.platform === 'win32' ? 'junction' : 'dir');
      const result = run(alias, [path.join(alias, 'required.cjs')]);
      assert.equal(result.executed, 1);
      assert.deepEqual(result.files, [realpathSync.native(path.join(root, 'required.cjs'))]);
      assert.deepEqual(result.case_ids, [JSON.stringify(['required.cjs', 'required'])]);
      assert.deepEqual(run(root, ['required.cjs']).case_ids, result.case_ids);
      if (process.platform === 'win32') {
        const namespacedRoot = path.toNamespacedPath(root);
        const namespacedFile = path.toNamespacedPath(path.join(root, 'required.cjs'));
        const canonical = run(namespacedRoot, [namespacedFile]);
        assert.deepEqual(canonical.case_ids, result.case_ids);
        assert.deepEqual(canonical.files, result.files);
      }
      const incomplete = spawnSync(process.execPath, [runner, path.join(alias, 'required.cjs'), path.join(alias, 'empty.cjs')], {
        cwd: alias, encoding: 'utf8', env: environment,
      });
      assert.equal(incomplete.status, 1);
      assert.equal(JSON.parse(incomplete.stdout).executed, 1);
    }
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
});

test('Node runner distinguishes module load failures from zero-case files', () => {
  const directory = mkdtempSync(path.join(tmpdir(), 'verity-node-load-failure-'));
  const environment = { ...process.env };
  delete environment.NODE_TEST_CONTEXT;
  delete environment.NODE_OPTIONS;
  try {
    const emptyFile = path.join(directory, 'empty.mjs');
    const missingImportFile = path.join(directory, 'missing-import.mjs');
    const syntaxErrorFile = path.join(directory, 'syntax-error.mjs');
    writeFileSync(emptyFile, "import assert from 'node:assert/strict'; assert.equal(1, 1);\n");
    writeFileSync(missingImportFile, "import './does-not-exist.mjs';\n");
    writeFileSync(syntaxErrorFile, 'const = ;\n');

    const runOne = file => {
      const output = spawnSync(process.execPath, [runner, file], { encoding: 'utf8', env: environment });
      assert.equal(output.status, 1, `${file}: ${output.stderr}`);
      return JSON.parse(output.stdout);
    };

    const empty = runOne(emptyFile);
    assert.deepEqual(empty.synthetic_files, [realpathSync.native(emptyFile)]);
    assert.deepEqual(empty.load_failures, []);
    assert.equal(empty.executed, 0);
    assert.equal(empty.failed, 0);

    const missing = runOne(missingImportFile);
    assert.deepEqual(missing.synthetic_files, []);
    assert.equal(missing.load_failures.length, 1);
    assert.equal(missing.load_failures[0].file, realpathSync.native(missingImportFile));
    assert.match(missing.load_failures[0].error, /ERR_MODULE_NOT_FOUND/);
    assert.ok(missing.failed > 0);

    const syntax = runOne(syntaxErrorFile);
    assert.deepEqual(syntax.synthetic_files, []);
    assert.equal(syntax.load_failures.length, 1);
    assert.equal(syntax.load_failures[0].file, realpathSync.native(syntaxErrorFile));
    assert.match(syntax.load_failures[0].error, /SyntaxError/);
    assert.ok(syntax.failed > 0);
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
});
