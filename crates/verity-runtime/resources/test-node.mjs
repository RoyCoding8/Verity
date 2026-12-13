import { run } from 'node:test';
import path from 'node:path';
import { realpathSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { inspect } from 'node:util';

const resolveFile = file => realpathSync.native(file.startsWith('file://') ? fileURLToPath(file) : file);
const cwd = realpathSync.native(process.cwd());
const files = process.argv.slice(2).map(file => realpathSync.native(path.resolve(file)));
const result = { executed: 0, failed: 0, skipped: 0, files: [], synthetic_files: [], load_failures: [], case_ids: [] };
const observed = new Set();
const syntheticSeen = new Set();
const failedFiles = new Map();
const stderrByFile = new Map();
const stream = run({ files });
for await (const event of stream) {
  const data = event.data;
  if (event.type === 'test:pass' || event.type === 'test:fail') {
    if (event.type === 'test:fail') {
      process.stderr.write(`${data.file ?? ''}: ${data.name}: ${inspect(data.details?.error ?? 'test failed')}\n`);
    }
    const synthetic = data.file && data.name === data.file && data.line === 1 && data.column === 1;
    if (synthetic) {
      const file = resolveFile(data.file);
      if (event.type === 'test:pass') {
        syntheticSeen.add(file);
      } else {
        failedFiles.set(file, inspect(data.details?.error ?? 'test failed'));
      }
    }
    if (event.type === 'test:fail' && data.details?.error?.failureType !== 'subtestsFailed') {
      result.failed++;
    }
    if (synthetic || data.details?.type === 'suite') continue;
    if (data.file) {
      const file = resolveFile(data.file);
      observed.add(file);
      result.case_ids.push(JSON.stringify([path.relative(cwd, file).split(path.sep).join('/'), data.name]));
    }
    if (data.skip || data.todo) result.skipped++;
    else result.executed++;
  }
  if (event.type === 'test:stderr' && data.file) {
    const file = resolveFile(data.file);
    const prev = stderrByFile.get(file) ?? '';
    if (prev.length < 4096) {
      stderrByFile.set(file, (prev + data.message).slice(0, 4096));
    }
  }
  if (event.type === 'test:stdout' || event.type === 'test:stderr') process.stderr.write(data.message);
  if (event.type === 'test:diagnostic') process.stderr.write(`${data.message}\n`);
}
result.files = [...observed];
result.synthetic_files = [...syntheticSeen].filter(file => !observed.has(file) && !failedFiles.has(file));
result.load_failures = [...failedFiles.entries()]
  .filter(([file]) => !observed.has(file))
  .map(([file, fallback]) => ({ file, error: (stderrByFile.get(file) ?? '').trim() || fallback }));
console.log(JSON.stringify(result));
process.exitCode = result.failed || result.skipped || !result.executed || files.some(file => !observed.has(file)) || new Set(result.case_ids).size !== result.case_ids.length ? 1 : 0;
