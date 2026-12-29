import { createInterface } from 'node:readline';
import { existsSync } from 'node:fs';
import { setTimeout as sleep } from 'node:timers/promises';

const releaseFile = process.argv[2];
const emit = value => process.stdout.write(JSON.stringify(value) + '\n');
for await (const line of createInterface({ input: process.stdin })) {
  const request = JSON.parse(line);
  if (request.type === 'set_model' || request.type === 'set_thinking_level') emit({ type: 'response', id: request.id, command: request.type, success: true });
  else if (request.type === 'get_state') emit({ type: 'response', id: request.id, command: request.type, success: true, data: { model: { provider: 'fixture', id: 'model' }, thinkingLevel: 'off' } });
  else if (request.type === 'prompt') {
    while (!existsSync(releaseFile)) await sleep(20);
    emit({ type: 'message_update', delta: 'audit ok' });
    emit({ type: 'agent_settled' });
  }
}
