import { mkdirSync } from 'node:fs';
import { join } from 'node:path';
import { createInterface } from 'node:readline';
import { log } from './log.ts';
import { PROTOCOL_VERSION } from './protocol.ts';
import type { Method, Outgoing } from './protocol.ts';
import { Store } from './store.ts';
import { WhatsApp } from './wa.ts';

declare const BAILEYS_VERSION: string;
declare const BRIDGE_VERSION: string;

const dir = process.argv[2];
if (!dir) {
  process.stderr.write('usage: bridge <data folder>\n');
  process.exit(2);
}
mkdirSync(dir, { recursive: true });

const write = (o: Outgoing) => { process.stdout.write(`${JSON.stringify(o)}\n`) };
const store = new Store(join(dir, 'bridge.db'));

// At most WINDOW events are in flight, so a huge history sync cannot pile up in memory on either side.
const WINDOW = 50;
let ready = false;
let sent = 0;
let acked = 0;
const flush = () => {
  while (ready && sent - acked < WINDOW) {
    const page = store.pending(sent);
    if (!page.length) return;
    for (const e of page) { write(e); sent = e.seq }
  }
};

const wa = new WhatsApp(dir, store, write, flush);

let closing = false;
const shutdown = async (code = 0) => {
  if (closing) return;
  closing = true;
  setTimeout(() => process.exit(code), 3000).unref();
  await wa.close();
  store.close();
  process.exit(code);
};

const call = async (method: Method, params: never): Promise<unknown> => {
  switch (method) {
    case 'hello':
      if ((params as { protocol: number }).protocol !== PROTOCOL_VERSION) throw new Error(`protocol ${PROTOCOL_VERSION} required`);
      ready = true;
      queueMicrotask(flush);
      return { protocol: PROTOCOL_VERSION, store: store.id, bridge: BRIDGE_VERSION, baileys: BAILEYS_VERSION, node: process.versions.node };
    case 'ack': {
      const seq = (params as { seq?: unknown } | null | undefined)?.seq;
      if (typeof seq !== 'number' || !Number.isSafeInteger(seq) || seq < 0) throw new Error('Invalid acknowledgement sequence.');
      acked = Math.max(acked, seq);
      store.ack(acked);
      flush();
      return null;
    }
    case 'connect': return wa.connect();
    case 'pair': return wa.pair(params);
    case 'send': return wa.send(params);
    case 'edit': return wa.edit(params);
    case 'sendFile': return wa.sendFile(params);
    case 'react': return wa.react(params);
    case 'forward': return wa.forward(params);
    case 'star': return wa.star(params);
    case 'pin': return wa.pin(params);
    case 'remove': return wa.remove(params);
    case 'read': return wa.read(params);
    case 'typing': return wa.typing(params);
    case 'presence': return wa.presence(params);
    case 'watch': return wa.watch(params);
    case 'download': return wa.download(params);
    case 'profilePhoto': return wa.profilePhoto(params);
    case 'fullPhoto': return wa.fullPhoto(params);
    case 'modify': return wa.modify(params);
    case 'disappearing': return wa.disappearing(params);
    case 'block': return wa.block(params);
    case 'clear': return wa.clear(params);
    case 'deleteChat': return wa.deleteChat(params);
    case 'leave': return wa.leave(params);
    case 'callLink': return wa.callLink(params);
    case 'call': return wa.call(params);
    case 'joinCall': return wa.joinCall(params);
    case 'answer': return wa.answer(params);
    case 'decline': return wa.decline(params);
    case 'hangup': return wa.hangup(params);
    case 'callMute': return wa.callMute(params);
    case 'callVideo': return wa.callVideo(params);
    case 'account': return wa.account();
    case 'setPrivacy': return wa.setPrivacy(params);
    case 'setTimer': return wa.setTimer(params);
    case 'setProfile': return wa.setProfile(params);
    case 'setPhoto': return wa.setPhoto(params);
    case 'createGroup': return wa.createGroup(params);
    case 'joinChannel': return wa.joinChannel(params);
    case 'logout': return wa.logout();
    case 'shutdown': setImmediate(() => void shutdown()); return null;
    default: throw new Error(`unknown method ${String(method satisfies never)}`);
  }
};

const input = createInterface({ input: process.stdin, crlfDelay: Infinity });
input.on('line', async line => {
  let id = 0;
  let method = '';
  try {
    const parsed: unknown = JSON.parse(line);
    if (typeof parsed !== 'object' || parsed === null || Array.isArray(parsed)) throw new Error('Invalid request: expected a JSON object.');
    const m = parsed as { id: number; method: Method; params: never };
    id = m.id;
    method = m.method;
    if (typeof method !== 'string') throw new Error('Invalid request: method must be a string.');
    write({ id, ok: (await call(m.method, m.params ?? ({} as never))) ?? null });
  } catch (e) {
    log('warn', `${method} failed`, e);
    write({ id, error: e instanceof Error ? e.message : String(e) });
  }
});
// The app closed or died: never linger as an orphan holding the session.
input.on('close', () => void shutdown());
process.stdout.on('error', () => void shutdown());
process.on('SIGTERM', () => void shutdown());
process.on('unhandledRejection', e => log('error', 'unhandled', e));
process.on('uncaughtException', e => { log('error', 'crashed', e); void shutdown(1) });
