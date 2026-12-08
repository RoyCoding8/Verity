import { createInterface } from 'node:readline';
import { writeFileSync } from 'node:fs';

const [scenario, marker] = process.argv.slice(2);
const emit = value => process.stdout.write(JSON.stringify(value) + '\n');
const input = createInterface({ input: process.stdin });
const watchdog = setTimeout(() => process.exit(79), 10_000);
input.on('line', line => {
  const request = JSON.parse(line);
  if (request.type === 'set_model') {
    const respond = () => emit({ type: 'response', id: request.id, success: true });
    if (scenario === 'selection-budget') setTimeout(respond, 1200);
    else respond();
  } else if (request.type === 'get_state') {
    if (scenario !== 'pass') input.pause();
    emit({ type: 'response', id: request.id, success: true, data: { model: { provider: 'fixture', id: 'model' } } });
    writeFileSync(marker, String(process.pid));
  } else if (request.type === 'prompt') {
    emit({ type: 'agent_settled', summary: `received ${request.message.length} bytes` });
  }
});
input.on('close', () => clearTimeout(watchdog));
