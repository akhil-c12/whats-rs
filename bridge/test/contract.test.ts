/**
 * What Dak relies on from Baileys. A new Baileys version that passes these and
 * live.ts can ship without touching the app.
 */
import assert from 'node:assert/strict';
import { mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, beforeEach, test } from 'node:test';
import makeWASocket, { proto, useSqliteAuthState } from 'baileys';
import type { WASocket } from 'baileys';
import { waLogger } from '../src/log.ts';
import { Store } from '../src/store.ts';
import { WhatsApp } from '../src/wa.ts';

const PN = '919800000001@s.whatsapp.net';
const LID = '12345678901234@lid';
const GROUP = '120363000000000001@g.us';
let dir: string, store: Store, sock: WASocket, auth: Awaited<ReturnType<typeof useSqliteAuthState>>, live: any[], wa: WhatsApp;

beforeEach(async () => {
  dir = mkdtempSync(join(tmpdir(), 'dak-'));
  store = new Store(join(dir, 'bridge.db'));
  live = [];
  auth = await useSqliteAuthState({ dbPath: join(dir, 'session.db'), driver: 'node:sqlite' });
  sock = makeWASocket({ auth: auth.state, autoConnect: false, logger: waLogger });
  wa = new WhatsApp(dir, store, e => live.push(e), () => {});
  wa.attach(sock, auth.saveCreds);
});
afterEach(async () => {
  await sock.destroy();
  auth.close();
  store.close();
  rmSync(dir, { recursive: true, force: true });
});

const out = () => store.pending(0).map(({ seq, ...e }) => e as any);
const msg = (id: string, message: proto.IMessage, extra: object = {}) => ({ key: { remoteJid: PN, id, fromMe: false }, message, messageTimestamp: 1_700_000_000, pushName: 'Meera', ...extra });
const receive = (m: any, type: 'notify' | 'append' = 'notify') => sock.ev.emit('messages.upsert', { messages: [m], type });

test('the socket offers every function the bridge calls', () => {
  for (const f of ['connect', 'destroy', 'getStatus', 'logout', 'sendMessage', 'readMessages', 'chatModify', 'sendPresenceUpdate', 'requestPairingCode', 'groupFetchAllParticipating', 'updateMediaMessage'] as const)
    assert.equal(typeof sock[f], 'function', f);
  assert.equal(sock.getStatus(), 'idle');
});

test('Baileys itself listens to the server confirmations we wait for', () => {
  assert.equal((sock.ws as unknown as NodeJS.EventEmitter).listenerCount('CB:ack,class:message'), 2);
});

test('a live text message', () => {
  receive(msg('A1', { conversation: 'कल मिलते हैं 🙌' }));
  assert.deepEqual(out(), [{ event: 'messages', origin: 'live', messages: [{ id: 'A1', chat: PN, sender: PN, senderName: 'Meera', fromMe: false, ts: 1_700_000_000, kind: 'text', text: 'कल मिलते हैं 🙌', status: 3 }] }]);
});

test('messages received while offline are marked as such', () => {
  receive(msg('A2', { conversation: 'hi' }), 'append');
  assert.equal(out()[0].origin, 'offline');
});

test('wrapped messages, media and quotes', () => {
  receive(msg('B1', { ephemeralMessage: { message: { imageMessage: { caption: 'view', mimetype: 'image/jpeg', width: 4, height: 3, fileLength: 99 } } } }));
  receive(msg('B2', { extendedTextMessage: { text: 'nice', contextInfo: { stanzaId: 'B1', participant: PN, quotedMessage: { imageMessage: {} } } } }));
  const [a, b] = out().map(e => e.messages[0]);
  assert.deepEqual([a.kind, a.text, a.media], ['image', 'view', { mime: 'image/jpeg', size: 99, width: 4, height: 3 }]);
  assert.deepEqual(b.quote, { id: 'B1', text: 'Photo', sender: PN });
});

test('housekeeping messages are not shown, unknown ones are', () => {
  receive(msg('C1', { protocolMessage: { type: 0 } }));
  receive(msg('C2', { reactionMessage: { text: '👍' } }));
  receive(msg('C3', { senderKeyDistributionMessage: {} }));
  assert.equal(out().length, 0);
  receive(msg('C4', { orderMessage: { orderId: '1' } }));
  assert.equal(out()[0].messages[0].kind, 'unsupported');
});

test('status posts and channels emit under their own jids while other broadcasts stay out', () => {
  receive(msg('D1', { conversation: 'x' }, { key: { remoteJid: 'status@broadcast', id: 'D1', participant: PN } }));
  receive(msg('D2', { conversation: 'x' }, { key: { remoteJid: '1@newsletter', id: 'D2' } }));
  receive(msg('D3', { conversation: 'x' }, { key: { remoteJid: '123@broadcast', id: 'D3' } }));
  const events = out();
  assert.equal(events.length, 2);
  assert.equal(events[0].event, 'messages');
  assert.equal(events[0].messages[0].chat, 'status@broadcast');
  assert.equal(events[0].messages[0].sender, PN);
  assert.equal(events[1].event, 'messages');
  assert.equal(events[1].messages[0].chat, '1@newsletter');
});

test('edits, deletes, ticks and reactions', () => {
  const key = { remoteJid: PN, id: 'E1', fromMe: true };
  sock.ev.emit('messages.update', [
    { key, update: { status: 3 } },
    { key, update: { message: { editedMessage: { message: { conversation: 'fixed' } } } } },
    { key, update: { message: null } },
  ]);
  sock.ev.emit('message-receipt.update', [{ key: { remoteJid: GROUP, id: 'E2', fromMe: true }, receipt: { userJid: PN, readTimestamp: 5 } }]);
  sock.ev.emit('messages.reaction', [{ key, reaction: { key: { remoteJid: PN, fromMe: false, id: 'x' }, text: '❤️' } }]);
  assert.deepEqual(out(), [
    { event: 'edit', chat: PN, id: 'E1', text: 'fixed', mentions: [] },
    { event: 'delete', chat: PN, id: 'E1' },
    { event: 'status', updates: [{ chat: PN, id: 'E1', status: 3 }] },
    { event: 'receipts', updates: [{ chat: GROUP, id: 'E2', person: PN, read: 5 }] },
    { event: 'reaction', chat: PN, id: 'E1', sender: PN, emoji: '❤️' },
  ]);
});

test('receipts say who, and a voice message keeps its loudness', () => {
  const key = { remoteJid: PN, id: 'R1', fromMe: true };
  sock.ev.emit('message-receipt.update', [
    { key, receipt: { userJid: PN, receiptTimestamp: 7 } },
    { key: { ...key, fromMe: false }, receipt: { userJid: PN, readTimestamp: 8 } },
  ]);
  assert.deepEqual(out(), [
    { event: 'receipts', updates: [{ chat: PN, id: 'R1', person: PN, delivered: 7 }] },
    { event: 'status', updates: [{ chat: PN, id: 'R1', status: 3 }] },
  ]);
  receive(msg('R2', { audioMessage: { ptt: true, seconds: 3, waveform: new Uint8Array([0, 50, 100]) } }));
  assert.deepEqual(out().find(e => e.event === 'messages').messages[0].media, { seconds: 3, waveform: 'ADJk' });
  const old = msg('R3', { conversation: 'x' }, { key: { remoteJid: GROUP, id: 'R3', fromMe: true }, userReceipt: [{ userJid: PN, receiptTimestamp: 4, readTimestamp: 5 }] });
  sock.ev.emit('messaging-history.set', { chats: [], contacts: [], messages: [old], isLatest: false });
  assert.deepEqual(out().findLast(e => e.event === 'receipts'), { event: 'receipts', updates: [{ chat: GROUP, id: 'R3', person: PN, delivered: 4, read: 5 }] });
});

test('a private id is merged into the phone number once known', () => {
  receive(msg('F1', { conversation: 'one' }, { key: { remoteJid: LID, id: 'F1' } }));
  receive(msg('F2', { conversation: 'two' }, { key: { remoteJid: LID, remoteJidAlt: PN, id: 'F2' } }));
  const e = out();
  assert.equal(e[0].messages[0].chat, LID);
  assert.deepEqual(e[1], { event: 'merge', from: LID, to: PN });
  assert.equal(e[2].messages[0].chat, PN);
  assert.ok(store.getRaw(PN, 'F1'), 'the earlier original moved too');
});

test('history gives chats, names and old messages', () => {
  sock.ev.emit('messaging-history.set', {
    chats: [{ id: PN, unreadCount: 3, conversationTimestamp: 1_700_000_000, pinned: 1, muteEndTime: -1, archived: false }],
    contacts: [{ id: PN, name: 'Meera Kulkarni' }],
    messages: [msg('G1', { conversation: 'old' })] as any, isLatest: true, progress: 40,
  });
  const e = out();
  assert.deepEqual(e.map(x => x.event), ['contacts', 'chats', 'messages']);
  assert.deepEqual(e[1].chats[0], { id: PN, ts: 1_700_000_000, unread: 3, pinned: true, mutedUntil: Number.MAX_SAFE_INTEGER, archived: false });
  assert.equal(e[2].origin, 'history');
  assert.deepEqual(live, [{ event: 'history', progress: 40 }]);
});

test('chat updates pass on "read" but not running counts', () => {
  sock.ev.emit('chats.update', [{ id: PN, unreadCount: 1 }]);
  assert.equal(out().length, 0);
  sock.ev.emit('chats.update', [{ id: PN, unreadCount: 0 }]);
  assert.deepEqual(out()[0].chats, [{ id: PN, unread: 0 }]);
});

test('originals survive storage, for replies, downloads and retries', () => {
  receive(msg('H1', { imageMessage: { mediaKey: new Uint8Array([1, 2, 3]), directPath: '/x' } }));
  const m = proto.WebMessageInfo.decode(store.getRaw(PN, 'H1')!);
  assert.deepEqual([...m.message!.imageMessage!.mediaKey!], [1, 2, 3]);
});

test('unconfirmed events are kept, confirmed ones are dropped', () => {
  receive(msg('I1', { conversation: '1' }));
  receive(msg('I2', { conversation: '2' }));
  const [first] = store.pending(0);
  store.ack(first!.seq);
  assert.deepEqual(store.pending(0).map((e: any) => e.messages[0].id), ['I2']);
});

test('sending while offline fails clearly', async () => {
  await assert.rejects(wa.send({ chat: PN, id: 'X', text: 'hi' }), /offline/);
});
