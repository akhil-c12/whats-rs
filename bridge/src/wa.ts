/**
 * The only stateful code that touches Baileys. Everything it learns leaves as
 * contract events; everything the app wants arrives as contract methods.
 */
import { createHash, randomBytes } from 'node:crypto';
import { mkdirSync, readFileSync, rmSync } from 'node:fs';
import { basename, extname, join } from 'node:path';
import { createWriteStream } from 'node:fs';
import { mkdir, readFile, readdir, rename, rm, stat, writeFile } from 'node:fs/promises';
import { pipeline } from 'node:stream/promises';
import makeWASocket, {
  CALL_AUDIO_PREFIX, CALL_VIDEO_PREFIX,
  Browsers, DisconnectReason, areJidsSameUser, defaultReconnectPolicy, downloadMediaMessage, isJidBroadcast, isJidGroup, isJidNewsletter,
  isLidUser, isPnUser, jidNormalizedUser, normalizeMessageContent, proto, S_WHATSAPP_NET, useSqliteAuthState,
  getBinaryNodeChild, makeCacheableSignalKeyStore, USyncQuery, USyncUser, type BinaryNode,
} from 'baileys';
import type { AnyMessageContent, Chat as WAChat, Contact as WAContact, GroupMetadata, ReconnectContext, WAMessage, WAMessageKey, WASocket } from 'baileys';
import { CallCenter, voipManager } from './calls.ts';
import { gifToMp4, waveform } from './media.ts';
import { album, body, forwarded, mentions, message, muteSeconds, num, preview, status } from './convert.ts';
import { log, waLogger } from './log.ts';
import type { Receipt, Chat, Contact, DurableEvent, LiveEvent, Link, Message, Methods } from './protocol.ts';
import { reactionAuthor, reactionPairs, reactionText } from './reactions.ts';
import type { ReactionKey } from './reactions.ts';
import { Store } from './store.ts';

type Auth = Awaited<ReturnType<typeof useSqliteAuthState>>;
type P<M extends keyof Methods> = Methods[M]['params'];
type R<M extends keyof Methods> = Promise<Methods[M]['result']>;

const MIME: Record<string, string> = {
  '.jpg': 'image/jpeg', '.jpeg': 'image/jpeg', '.png': 'image/png', '.webp': 'image/webp', '.mp4': 'video/mp4', '.pdf': 'application/pdf',
  '.txt': 'text/plain', '.csv': 'text/csv', '.zip': 'application/zip', '.mp3': 'audio/mpeg', '.ogg': 'audio/ogg',
  '.docx': 'application/vnd.openxmlformats-officedocument.wordprocessingml.document',
  '.xlsx': 'application/vnd.openxmlformats-officedocument.spreadsheetml.sheet',
  '.pptx': 'application/vnd.openxmlformats-officedocument.presentationml.presentation',
};
const EXT: Record<string, string> = Object.fromEntries(Object.entries(MIME).map(([e, m]) => [m, e]));
/** A non-blank name without surrounding whitespace, or undefined. */
const cleanName = (value?: string | null): string | undefined => {
  const name = typeof value === 'string' ? value.trim() : '';
  // WhatsApp sends "+91∙∙∙∙∙∙∙∙18" where a name is unknown. It must never replace a real one.
  return name && !/^\+?[\d\s()-]*[∙•·⋅]{3,}/.test(name) ? name : undefined;
};
/** Transient closes worth retrying even before the account is paired. */
const RETRYABLE = new Set<number | undefined>([
  DisconnectReason.connectionClosed, DisconnectReason.connectionLost, DisconnectReason.timedOut,
  DisconnectReason.badSession, DisconnectReason.unavailableService,
]);

/**
 * With `autoConnect: false`, Baileys' 7.3.0 default policy stops every close while
 * unpaired so QR attempts cannot loop forever. Keep its rules for linked sockets
 * (515 immediately, fatal/local stop, transient codes back off), and allow a
 * bounded backoff for transient drops while pairing. Never retry 401/403/411/440.
 */
export function reconnectDelay(c: ReconnectContext): number | false {
  if (!c.isLoggedIn && c.attempt < 20 && RETRYABLE.has(c.statusCode)) {
    // `defaultReconnectPolicy` still returns false for local closes and 0 for 515.
    return defaultReconnectPolicy({ ...c, isLoggedIn: true });
  }
  return defaultReconnectPolicy(c);
}

export class WhatsApp {
  #dir: string;
  #store: Store;
  #emit: (e: LiveEvent) => void;
  #flush: () => void;
  #auth?: Auth;
  #sock?: WASocket;
  #opening?: Promise<void>;
  #forgetting?: Promise<void>;
  #closing = false;
  #closeTask?: Promise<void>;
  #me?: string;
  #groups = new Map<string, GroupMetadata>();
  /** Last reaction state emitted per chat/message/sender, so buffered copies and own-send echoes do not repeat events. */
  #reactions = new Map<string, string>();
  #photoCache?: { entries: Record<string, PhotoCacheEntry> };
  #photoGen = 0;
  #photoInflight = new Map<string, Promise<{ path: string | null }>>();
  #photoActive = 0;
  #photoWaiters: ((granted: boolean) => void)[] = [];
  #business = new Map<string, string>();
  /** When each chat's presence was last requested, so periodic refreshes re-subscribe. */
  #watchedAt = new Map<string, number>();
  /**
   * Raw presence per chat, keeping real presence (<presence type=available/unavailable>)
   * apart from chatstate (<composing/paused/recording>). Baileys' presence.update
   * collapses paused into "available", which made a delayed pause flip an offline
   * contact back to online.
   */
  #presence = new Map<string, { people: Map<string, { online: boolean; lastSeen?: number; at: number }>; typing: Map<string, { recording: boolean; at: number }> }>();
  #activityTimer = setInterval(() => this.#agePresence(), 1000).unref();
  #presenceSent = new Map<string, string>();
  #calls?: CallCenter;
  #photoAborts = new Set<AbortController>();
  #photoLock: Promise<void> = Promise.resolve();

  #expiryTimer: NodeJS.Timeout;
  constructor(dir: string, store: Store, emit: (e: LiveEvent) => void, flush: () => void) {
    this.#dir = dir;
    this.#store = store;
    this.#emit = emit;
    this.#flush = flush;
    this.#expire();
    this.#expiryTimer = setInterval(() => this.#expire(), 5000).unref();
  }

  #expire() {
    try {
      if (this.#store.expire(Math.floor(Date.now()/1000), this.id)) this.#flush();
    } catch (e) { log('warn', 'expiring messages', e); }
  }

  // --- identity -------------------------------------------------------------

  /** One id per person: the phone-number id when known, else WhatsApp's private one. */
  id = (jid: string): string => {
    const n = jidNormalizedUser(jid);
    return isLidUser(n) ? (this.#store.alias(n) ?? n) : n;
  };

  #learn(lid?: string | null, pn?: string | null) {
    if (!lid || !pn) return;
    let [l, p] = [jidNormalizedUser(lid), jidNormalizedUser(pn)];
    if (isLidUser(p)) [l, p] = [p, l];
    if (!isLidUser(l) || !isPnUser(p) || !p) return;
    if (this.#store.putAlias(l, p)) {
      this.#store.push({ event: 'merge', from: l, to: p });
      this.#rekeyReactions(l, p);
    }
  }

  #rekeyReactions(from: string, to: string) {
    if (!this.#reactions.size) return;
    const next = new Map<string, string>();
    for (const [key, emoji] of this.#reactions) {
      const [chat, id, sender] = key.split('\0');
      next.set(`${chat === from ? to : chat}\0${id}\0${sender === from ? to : sender}`, emoji);
    }
    this.#reactions = next;
  }

  /** Canonical id of the logged-in account, for own messages, echoes and local reaction receipts. */
  #ownId(sock: WASocket | undefined = this.#sock): string | undefined {
    const user = sock?.user;
    const auth = (sock as { authState?: { creds?: { me?: { id?: string; lid?: string } } } } | undefined)?.authState?.creds?.me;
    const id = user?.id ?? this.#me ?? auth?.id;
    const lid = user?.lid ?? auth?.lid;
    if (id && lid) this.#learn(lid, id);
    return id ? this.id(id) : undefined;
  }

  #rememberReaction(chat: string, id: string, sender: string, emoji: string) {
    const key = `${chat}\0${id}\0${sender}`;
    if (this.#reactions.get(key) === emoji) return;
    if (!this.#reactions.has(key) && this.#reactions.size >= 20_000) {
      const oldest = this.#reactions.keys().next();
      if (!oldest.done) this.#reactions.delete(oldest.value);
    }
    this.#reactions.set(key, emoji);
    this.#store.push({ event: 'reaction', chat, id, sender, emoji });
  }

  #isMe(jid: string | null | undefined, sock: WASocket): boolean {
    if (!jid) return false;
    const user = sock.user;
    const auth = (sock as { authState?: { creds?: { me?: { id?: string; lid?: string } } } } | undefined)?.authState?.creds?.me;
    const ids = [user?.id, user?.lid, this.#me, auth?.id, auth?.lid];
    return ids.some(me => !!me && areJidsSameUser(jid, me));
  }

  /**
   * History messages did not go through Baileys' cleanMessage, so a reaction
   * message's target key is still from the sender's perspective.
   */
  #historyTarget(inner: ReactionKey | null | undefined, outer: WAMessageKey, sock: WASocket): ReactionKey {
    const target: ReactionKey = { ...(inner ?? {}) };
    if (!outer.fromMe) {
      const who = target.participant || target.remoteJid;
      target.fromMe = target.fromMe ? false : this.#isMe(who, sock);
      target.remoteJid = outer.remoteJid;
      target.participant = target.participant || outer.participant;
    }
    return target;
  }

  #recordReaction(target: ReactionKey | null | undefined, senderKey: ReactionKey | null | undefined, text: string | null | undefined, sock: WASocket) {
    const jid = target?.remoteJid;
    if (!target?.id || !jid || isJidBroadcast(jid) || isJidNewsletter(jid)) return;
    // Learn aliases carried by either key before resolving chat or sender, so a
    // reaction never lands under a LID that its own event is about to merge.
    for (const [a, b] of reactionPairs(target, senderKey)) this.#learn(a, b);
    const chat = this.#chatOf(target as WAMessageKey);
    if (!chat) return;
    const author = senderKey?.fromMe ? this.#ownId(sock) ?? reactionAuthor(senderKey) : reactionAuthor(senderKey);
    const sender = author ? this.id(author) : undefined;
    if (!sender) return;
    this.#rememberReaction(chat, target.id, sender, reactionText(text));
  }

  /** Reactions attached to messages (event-buffer absorption, history sync, group history imports). */
  #embeddedReactions(messages: WAMessage[], sock: WASocket, includeReactionMessages: boolean) {
    for (const m of messages) {
      if (!m.key) continue;
      for (const reaction of m.reactions ?? []) {
        this.#recordReaction(m.key, reaction.key, reaction.text, sock);
      }
      if (!includeReactionMessages) continue;
      const reactionMessage = normalizeMessageContent(m.message)?.reactionMessage;
      if (reactionMessage) {
        const target = this.#historyTarget(reactionMessage.key, m.key, sock);
        this.#recordReaction(target, m.key, reactionMessage.text, sock);
      }
    }
  }

  #chatOf(key: WAMessageKey): string | undefined {
    const jid = key.remoteJid;
    if (!jid) return undefined;
    if (jid === 'status@broadcast') {
      this.#learn(key.participant, key.participantAlt);
      return 'status@broadcast';
    }
    if (isJidBroadcast(jid)) return undefined;
    if (isJidNewsletter(jid)) return jid;
    if (!isJidGroup(jid)) this.#learn(jid, key.remoteJidAlt);
    this.#learn(key.participant, key.participantAlt);
    return this.id(jid);
  }

  // --- storing --------------------------------------------------------------

  /** Runs `work` and commits every event it pushes as one unit, then sends them. */
  #commit(work: () => void) {
    this.#store.transaction(work);
    this.#flush();
  }

  #take(messages: WAMessage[]): Message[] {
    const out: Message[] = [];
    for (const m of messages) {
      const chat = this.#chatOf(m.key);
      const dto = chat && message(m, chat, this.id, this.#sock?.user?.id);
      const pin = normalizeMessageContent(m.message)?.pinInChatMessage;
      if (chat && pin?.key?.id) this.#store.push({ event: 'mark', chat, id: pin.key.id, pinned: pin.type === proto.Message.PinInChatMessage.Type.PIN_FOR_ALL });
      const business = chat && chat !== 'status@broadcast' && !isJidNewsletter(chat) && !m.key.fromMe && !isJidGroup(chat) ? cleanName(m.verifiedBizName) : undefined;
      if (chat && business && this.#business.get(chat) !== business) {
        this.#business.set(chat, business);
        this.#store.push({ event: 'chats', chats: [{ id: chat, name: business }] });
      }
      if (!chat || !dto) continue;
      // "Waiting" is only for what the app queued; it would send anything else again.
      if (dto.fromMe && dto.status === 1 && !this.#queued.has(dto.id)) dto.status = 2;
      const ttl = body(m.message)?.context?.expiration;
      if (ttl && ttl > 0 && dto.ts > 0) {
        this.#store.scheduleExpiry(chat, dto.id, dto.ts + ttl);
        if (dto.ts + ttl <= Date.now()/1000) continue;
      }
      if (m.message) this.#store.putRaw(chat, dto.id, dto.ts, proto.WebMessageInfo.encode(proto.WebMessageInfo.fromObject(m)).finish());
      out.push(dto);
      const seen = this.#receipts(chat, m);
      if (seen.length) this.#store.push({ event: 'receipts', updates: seen });
    }
    return out;
  }

  /** Who got and read one of our messages, as WhatsApp's history tells it. */
  #receipts(chat: string, m: { key?: proto.IMessageKey | null; userReceipt?: proto.IUserReceipt[] | null }): Receipt[] {
    const id = m.key?.id;
    if (!m.key?.fromMe || !id || !m.userReceipt?.length) return [];
    return m.userReceipt.flatMap(r => this.#receipt(chat, id, r) ?? []);
  }

  #receipt(chat: string, id: string, r: Partial<proto.IUserReceipt>): Receipt | undefined {
    const person = r.userJid && this.id(jidNormalizedUser(r.userJid));
    const [delivered, read, played] = [r.receiptTimestamp, r.readTimestamp, r.playedTimestamp].map(t => num(t as never));
    if (!person || person === this.#ownId() || !(delivered || read || played)) return undefined;
    return { chat, id, person, ...(delivered ? { delivered } : {}), ...(read ? { read } : {}), ...(played ? { played } : {}) };
  }

  #raw(chat: string, id: string): WAMessage | undefined {
    const bytes = this.#store.getRaw(chat, id);
    return bytes && (proto.WebMessageInfo.decode(bytes) as WAMessage);
  }

  #chats(chats: Partial<WAChat>[], full: boolean) {
    const out: Chat[] = [];
    for (const c of chats) {
      if (!c.id || isJidBroadcast(c.id)) continue;
      if (!isJidGroup(c.id) && !isJidNewsletter(c.id)) {
        const isLid = isLidUser(c.id);
        this.#learn(isLid ? c.id : c.lidJid ?? c.id, c.pnJid ?? (isLid ? undefined : c.id));
      }
      const chat: Chat = { id: this.id(c.id) };
      const name = cleanName(c.name) ?? cleanName(c.displayName);
      if (name) chat.name = name;
      const ts = num(c.conversationTimestamp as never);
      if (ts) chat.ts = ts;
      // Later updates carry increments, which the app counts itself. Only "read" and full lists are absolute.
      if (c.unreadCount === -1) chat.unread = -1;
      else if (full && c.unreadCount != null) chat.unread = Math.max(0, c.unreadCount);
      else if (c.unreadCount === 0) chat.unread = 0;
      if (c.pinned !== undefined) chat.pinned = !!c.pinned;
      if (c.muteEndTime !== undefined) chat.mutedUntil = muteSeconds(c.muteEndTime as never);
      if (c.archived != null) chat.archived = c.archived;
      if (c.ephemeralExpiration !== undefined && this.#store.setExpiry(chat.id, c.ephemeralExpiration ?? 0)) chat.disappearing = c.ephemeralExpiration ?? 0;
      if (full || Object.keys(chat).length > 1) out.push(chat);
    }
    if (out.length) this.#store.push({ event: 'chats', chats: out });
  }

  #contacts(contacts: Partial<WAContact>[]) {
    const out: Contact[] = [];
    const available: Chat[] = [];
    for (const c of contacts) {
      if (!c.id || isJidGroup(c.id)) continue;
      const isLid = isLidUser(c.id);
      this.#learn(isLid ? c.id : c.lid ?? c.id, c.phoneNumber ?? (isLid ? undefined : c.id));
      const id = this.id(c.id);
      // Contact.name is the saved name and notify is the peer's push name.
      // verifiedName belongs to a business profile, so it is never a saved name.
      const name = cleanName(c.name);
      const notify = cleanName(c.notify);
      const verified = cleanName(c.verifiedName);
      if (name || notify) out.push({ id, ...(name ? { name } : {}), ...(notify ? { notify } : {}) });
      // Only fill the chat's available/business name when no saved name exists.
      if (verified && !name && !isJidBroadcast(c.id) && !isJidNewsletter(c.id)) {
        available.push({ id, name: verified });
      }
    }
    if (out.length) this.#store.push({ event: 'contacts', contacts: out });
    if (available.length) this.#store.push({ event: 'chats', chats: available });
  }

  #groupNames(groups: Partial<GroupMetadata>[]) {
    const chats = groups.flatMap((g): Chat[] => {
      const name = g.id ? cleanName(g.subject) : undefined;
      const changed = !!g.id && 'ephemeralDuration' in g && this.#store.setExpiry(g.id, g.ephemeralDuration ?? 0);
      const community = g.isCommunity ? true : undefined;
      const parent = g.linkedParent || undefined;
      return name || changed || community || parent
        ? [{ id: g.id!, ...(name ? { name } : {}), ...(changed ? { disappearing: g.ephemeralDuration ?? 0 } : {}), ...(community ? { community } : {}), ...(parent ? { parent } : {}) }]
        : [];
    });
    if (chats.length) this.#store.push({ event: 'chats', chats });
  }

  #members(g: GroupMetadata) {
    if (!g.participants?.length) return;
    const people = [...new Set(g.participants.map(p => this.id(p.phoneNumber || p.id)))].sort();
    if (this.#store.setMembers(g.id, createHash('sha1').update(people.join()).digest('base64'))) this.#store.push({ event: 'members', chat: g.id, people });
  }

  // --- connection -----------------------------------------------------------

  async connect(): R<'connect'> {
    if (this.#closing) throw new Error('offline');
    if (!this.#sock) await this.#open();
    if (this.#closing) throw new Error('offline');
    const sock = this.#sock;
    if (!sock) return null;
    const s = sock.getStatus();
    if (s === 'idle' || s === 'closed') this.#start();
    return null;
  }

  #start() {
    // Failures also arrive as connection.update, where they are reported.
    this.#sock?.connect().catch(e => log('info', 'connect attempt ended', e));
  }

  async #open() {
    if (this.#opening) return this.#opening;
    const opening = this.#doOpen().finally(() => { if (this.#opening === opening) this.#opening = undefined; });
    this.#opening = opening;
    return opening;
  }

  async #doOpen() {
    // A connect can follow an unlink while the previous session is still being deleted.
    await this.#forgetting;
    if (this.#sock) return;
    mkdirSync(this.#dir, { recursive: true });
    this.#auth ??= await useSqliteAuthState({ dbPath: join(this.#dir, 'session.db'), driver: 'node:sqlite' });
    const auth = this.#auth;
    const sock = makeWASocket({
      auth: { creds: auth.state.creds, keys: makeCacheableSignalKeyStore(auth.state.keys, waLogger) },
      autoConnect: false,
      reconnect: reconnectDelay,
      logger: waLogger,
      browser: Browsers.appropriate('Desktop'),
      markOnlineOnConnect: false,
      syncFullHistory: false,
      recentMessageCache: undefined,
      cachedGroupMetadata: async jid => this.#groups.get(jid),
      getMessage: async key => (key.remoteJid && key.id ? (this.#raw(this.id(key.remoteJid), key.id)?.message ?? undefined) : undefined),
    });
    this.attach(sock, auth.saveCreds);
  }

  /** Separate from `#open` so tests can drive a socket that never connects. */
  attach(sock: WASocket, saveCreds: () => Promise<void>) {
    const oldCalls = this.#calls;
    this.#calls = undefined;
    if (oldCalls) void oldCalls.destroy().catch(e => log('warn', 'closing old calls', e));
    this.#unconfirmable();
    this.#sock = sock;
    if (sock.user?.id) this.#me = sock.user.id;
    // A real Baileys socket can carry calls. Minimal stand-ins in tests may not.
    const capable = sock as unknown as { setCallStanzaHandler?: unknown; signalRepository?: { lidMapping?: unknown }; ws?: unknown };
    if (typeof capable.setCallStanzaHandler === 'function' && capable.signalRepository?.lidMapping && capable.ws) {
      try {
        this.#calls = new CallCenter(voipManager(sock), { emit: this.#emit, id: jid => this.id(jid) });
      } catch (e) {
        log('warn', 'preparing calls', e);
      }
    }
    const on: WASocket['ev']['on'] = (name, handler) =>
      sock.ev.on(name, arg => {
        if (this.#sock !== sock) return;
        try { handler(arg) } catch (e) { log('error', `handling ${String(name)}`, e) }
      });

    on('creds.update', () => { saveCreds().catch(e => log('error', 'saving session', e)) });

    on('connection.update', u => {
      if (u.qr) this.#emit({ event: 'connection', state: 'pairing', qr: u.qr });
      else if (u.connection === 'connecting') this.#emit({ event: 'connection', state: 'connecting' });
      else if (u.connection === 'open') {
        if (sock.user) {
          this.#learn(sock.user.lid, sock.user.id);
          this.#me = sock.user.id;
        }
        // Presence subscriptions do not survive a reconnect; the app asks again on open.
        this.#watchedAt.clear();
        this.#presence.clear();
        this.#presenceSent.clear();
        this.#announce(sock);
        this.#refreshNames(sock).catch(e => log('warn', 'refreshing names', e));
        this.#loadGroups(sock).catch(e => log('warn', 'loading groups', e));
        sock.fetchBlocklist().catch(e => log('warn', 'loading blocked contacts', e));
        this.#backfill().catch(e => log('warn', 'reading stored messages', e));
      } else if (u.connection === 'close') {
        this.#unconfirmable();
        this.#presence.clear();
        this.#presenceSent.clear();
        this.#watchedAt.clear();
        const err = u.lastDisconnect?.error as (Error & { output?: { statusCode?: number } }) | undefined;
        const code = err?.output?.statusCode;
        if (code === DisconnectReason.restartRequired) return;
        if (code === DisconnectReason.loggedOut) void this.#forget().catch(e => log('error', 'forgetting session', e));
        else this.#emit({ event: 'connection', state: code === DisconnectReason.connectionReplaced ? 'replaced' : 'offline', detail: err?.message ?? '' });
      }
    });

    on('messaging-history.set', h => {
      this.#commit(() => {
        for (const m of h.lidPnMappings ?? []) this.#learn(m.lid, m.pn);
        this.#contacts(h.contacts);
        this.#chats(h.chats, true);
        for (let i = 0; i < h.messages.length; i += 200) {
          const messages = this.#take(h.messages.slice(i, i + 200));
          if (messages.length) this.#store.push({ event: 'messages', messages, origin: 'history' });
        }
        this.#embeddedReactions(h.messages, sock, true);
      });
      if (h.progress != null) this.#emit({ event: 'history', progress: h.progress });
    });

    on('lid-mapping.update', m => this.#commit(() => this.#learn(m.lid, m.pn)));
    on('chats.upsert', c => this.#commit(() => this.#chats(c, true)));
    on('chats.update', c => this.#commit(() => this.#chats(c as Partial<WAChat>[], false)));
    on('chats.delete', ids => this.#commit(() => ids.forEach(c => this.#store.push({ event: 'chatGone', chat: this.id(c) }))));
    on('blocklist.set', b => this.#commit(() => this.#store.push({ event: 'blocklist', chats: b.blocklist.map(this.id) })));
    on('blocklist.update', b => this.#commit(() => this.#store.push({ event: 'chats', chats: b.blocklist.map(c => ({ id: this.id(c), blocked: b.type === 'add' })) })));
    on('contacts.upsert', c => this.#commit(() => this.#contacts(c)));
    on('contacts.update', contacts => {
      this.#commit(() => this.#contacts(contacts));
      for (const c of contacts) {
        if (c.id && c.imgUrl !== undefined) this.#pictureChanged(this.id(c.id), c.imgUrl === 'removed' || c.imgUrl === null);
      }
    });
    on('groups.upsert', g => this.#commit(() => { g.forEach(x => this.#groups.set(x.id, x)); this.#groupNames(g) }));
    on('groups.update', g => this.#commit(() => { g.forEach(x => x.id && this.#groups.delete(x.id)); this.#groupNames(g) }));
    on('group-participants.update', g => { this.#groups.delete(g.id) });

    on('messages.upsert', u => this.#commit(() => {
      const messages = this.#take(u.messages);
      for (const m of messages) {
        if (!m.fromMe && this.#presence.get(m.chat)?.typing.delete(m.sender || m.chat)) {
          this.#publishPresence(m.chat, true);
        }
      }
      if (messages.length) this.#store.push({ event: 'messages', messages, origin: u.type === 'notify' ? 'live' : 'offline' });
      this.#embeddedReactions(u.messages, sock, true);
    }));

    on('messages.update', list => this.#commit(() => {
      const updates: { chat: string; id: string; status: 0 | 1 | 2 | 3 | 4 }[] = [];
      for (const { key, update } of list) {
        const chat = this.#chatOf(key);
        if (!chat || !key.id) continue;
        // A receipt proves the server has it, even if its confirmation got lost.
        if (key.fromMe && (update.status ?? 0) >= 2) this.#settle(key.id);
        if (update.status != null) updates.push({ chat, id: key.id, status: status(update.status) });
        if (update.starred != null) this.#store.push({ event: 'mark', chat, id: key.id, starred: update.starred });
        const edited = normalizeMessageContent(update.message)?.editedMessage?.message ?? update.message?.editedMessage?.message;
        if (edited) {
          const b = body(edited);
          this.#store.push({ event: 'edit', chat, id: key.id, text: b?.text ?? '', mentions: mentions(b?.context, this.id) ?? [] });
        }
        else if (update.message) {
          // A message that could not be read at first and has now arrived.
          const old = this.#raw(chat, key.id);
          const messages = this.#take([{ ...old, ...update, key } as WAMessage]);
          if (messages.length) this.#store.push({ event: 'messages', messages, origin: 'offline' });
        } else if (update.message === null) this.#store.push({ event: 'delete', chat, id: key.id });
      }
      if (updates.length) this.#store.push({ event: 'status', updates });
    }));

    on('message-receipt.update', list => this.#commit(() => {
      const receipts: Receipt[] = [];
      const updates = list.flatMap(({ key, receipt }) => {
        const chat = this.#chatOf(key);
        if (!chat || !key.id || !key.fromMe) return [];
        this.#settle(key.id);
        const seen = this.#receipt(chat, key.id, receipt);
        if (seen) receipts.push(seen);
        // A group's ticks wait for everyone, which the app counts from the receipts.
        if (isJidGroup(chat)) return [];
        return [{ chat, id: key.id, status: (num(receipt.readTimestamp as never) || num(receipt.playedTimestamp as never) ? 4 : 3) as 3 | 4 }];
      });
      if (receipts.length) this.#store.push({ event: 'receipts', updates: receipts });
      if (updates.length) this.#store.push({ event: 'status', updates });
    }));

    on('messages.delete', d => {
      if ('all' in d) return;
      this.#commit(() => d.keys.forEach(k => {
        const chat = this.#chatOf(k);
        if (chat && k.id) this.#store.push({ event: 'delete', chat, id: k.id });
      }));
    });

    on('messages.reaction', list => this.#commit(() => {
      for (const { key, reaction } of list) this.#recordReaction(key, reaction.key, reaction.text, sock);
    }));

    // Presence and chatstate stanzas separately, like WhatsApp Web: a paused
    // chatstate only ends typing and never changes online/last-seen by itself.
    const rawWs = (sock as unknown as { ws?: { on?: (event: string, fn: (node: BinaryNode) => void) => void } }).ws;
    if (rawWs && typeof rawWs.on === 'function') {
      rawWs.on('CB:ack,class:message', ({ attrs }) => {
        if (this.#sock !== sock) return;
        this.#settle(attrs?.id, attrs?.error ? new Error(`WhatsApp refused the message (${attrs.error})`) : undefined);
      });
      for (const [event, chatstate] of [['CB:presence', false], ['CB:chatstate', true]] as const) {
        rawWs.on(event, node => {
          if (this.#sock !== sock) return;
          try {
            this.#presenceNode(chatstate, node, sock);
          } catch (e) {
            log('error', `handling ${event}`, e);
          }
        });
      }
    }
  }

  #presenceNode(chatstate: boolean, node: BinaryNode, sock: WASocket) {
    const jid = node.attrs?.from;
    if (!jid || isJidBroadcast(jid) || isJidNewsletter(jid)) return;
    const participant = node.attrs?.participant || jid;
    // Our own presence is never a status of the other person (notably in groups).
    if (this.#isMe(participant, sock)) return;
    const chat = this.id(jid);
    // In a direct chat there is one person, so key them by the chat id: before
    // a LID/phone alias is known, the participant form could otherwise leave a
    // second, stale entry under the other id next to the real one.
    const who = isJidGroup(jid) ? this.id(participant) : chat;
    let state = this.#presence.get(chat);
    if (!state) {
      state = { people: new Map(), typing: new Map() };
      this.#presence.set(chat, state);
    }
    if (chatstate) {
      const child = Array.isArray(node.content) ? node.content[0] : undefined;
      const type = child?.tag;
      if (type === 'composing' || type === 'recording') {
        state.typing.delete(who);
        state.typing.set(who, { recording: type === 'recording' || child?.attrs?.media === 'audio', at: Date.now() });
      }
      else if (type === 'paused') state.typing.delete(who);
      else return;
    } else {
      const type = node.attrs?.type ?? 'available';
      if (type !== 'available' && type !== 'unavailable') return;
      const online = type === 'available';
      const last = Number(node.attrs?.last);
      const lastSeen = !online && Number.isSafeInteger(last) && last > 0 && last <= Date.now()/1000 + 300 ? last : undefined;
      state.people.set(who, { online, lastSeen, at: Date.now() });
      // Going offline ends that participant's typing state too.
      if (!online) state.typing.delete(who);
    }
    this.#publishPresence(chat, chatstate && state.typing.has(who), node.attrs?.last === 'deny');
  }

  #agePresence() {
    const now = Date.now();
    for (const [chat, state] of this.#presence) {
      let changed = false;
      for (const [who, value] of state.typing) if (now - value.at >= 12000) {
        state.typing.delete(who);
        changed = true;
      }
      for (const [who, value] of state.people) if (now - value.at >= (value.online ? 90000 : 300000)) {
        state.people.delete(who);
        changed = true;
      }
      if (changed) this.#publishPresence(chat, true, !state.people.size);
      if (!state.people.size && !state.typing.size) {
        this.#presence.delete(chat);
        this.#presenceSent.delete(chat);
      }
    }
    for (const [chat, at] of this.#watchedAt) if (now - at > 300000) this.#watchedAt.delete(chat);
  }

  #publishPresence(chat: string, force = false, hidden = false) {
    const state = this.#presence.get(chat)!;
    const people = [...state.people.values()];
    const online = people.some(p => p.online);
    const typing = state.typing.size > 0;
    const lastSeen = online ? 0 : Math.max(0, ...people.map(p => p.lastSeen ?? 0));
    const active = [...state.typing.entries()].at(-1);
    const participant = isJidGroup(chat) ? active?.[0] : undefined;
    const recording = active?.[1].recording;
    const signature = `${online}:${typing}:${lastSeen}:${participant}:${recording}`;
    if (!force && !hidden && this.#presenceSent.get(chat) === signature) return;
    this.#presenceSent.set(chat, signature);
    this.#emit({ event: 'presence', chat, online, typing, ...(lastSeen || hidden ? { lastSeen } : {}),
      ...(recording ? { recording: true } : {}), ...(participant ? { participant } : {}) });
  }

  #announce(sock: WASocket) {
    const me = sock.user;
    const user = me?.id ? { id: this.id(me.id), ...(me.name ? { name: me.name } : {}), ...(me.username ? { username: me.username } : {}) } : undefined;
    this.#emit({ event: 'connection', state: 'open', ...(user ? { user } : {}) });
  }

  /**
   * Once per account: reads the saved address book again. Older versions let
   * the masked numbers in WhatsApp's history (+91······18) replace it.
   */
  async #refreshNames(sock: WASocket) {
    const current = () => this.#sock === sock && sock.getStatus() === 'open';
    if (!sock.user?.username) {
      const { username } = await sock.getUsername();
      if (username && current()) this.#announce(sock);
    }
    if (!current() || this.#store.isDone('names')) return;
    const names = new Map<string, string>();
    for (const { chat, body } of this.#store.directRaw()) {
      const m = proto.WebMessageInfo.decode(body);
      const name = m.key?.fromMe ? undefined : cleanName(m.verifiedBizName);
      if (name) names.set(chat, name);
    }
    if (names.size) this.#commit(() => this.#store.push({ event: 'chats', chats: [...names].map(([id, name]) => ({ id, name })) }));
    // Forgetting the version makes WhatsApp send the whole list, not only changes.
    await sock.authState.keys.set({ 'app-state-sync-version': { critical_unblock_low: null } });
    await sock.resyncAppState(['critical_unblock_low'], false);
    const { critical_unblock_low: got } = await sock.authState.keys.get('app-state-sync-version', ['critical_unblock_low']);
    if (got) this.#store.setDone('names');
  }

  /** Once per account: what older versions left out of messages they stored. */
  async #backfill() {
    if (this.#store.isDone('context6')) return;
    const newest = new Map<string, { ts: number; seconds: number }>();
    for (let at = { chat: '', id: '' }; ;) {
      const page = this.#store.rawAfter(at.chat, at.id, 300);
      if (this.#closing) return;
      if (!page.length) break;
      const messages: { chat: string; id: string; count: number }[] = [];
      const hidden: { chat: string; id: string }[] = [];
      const albums: { chat: string; id: string; album?: string }[] = [];
      const previews: { chat: string; id: string; thumb?: string; link?: Link }[] = [];
      const mentioned: { chat: string; id: string; mentions: NonNullable<Message['mentions']> }[] = [];
      const waveforms: { chat: string; id: string; waveform: string }[] = [];
      const receipts: Receipt[] = [];
      for (const { chat, id, ts, body: bytes } of page) {
        const stored = proto.WebMessageInfo.decode(bytes);
        const content = stored.message;
        receipts.push(...this.#receipts(chat, stored));
        const b = body(content);
        if (!b) continue;
        if (b.media?.waveform) waveforms.push({ chat, id, waveform: b.media.waveform });
        const ttl = b.context?.expiration;
        if (ttl && ttl > 0 && ts > 0) this.#store.scheduleExpiry(chat, id, ts + ttl);
        if (b.kind === 'viewOnce') hidden.push({ chat, id });
        const seen = preview(content);
        if (seen.thumb || seen.link) previews.push({ chat, id, ...seen });
        const parent = album(content);
        if (parent) albums.push({ chat, id, album: parent });
        else if (b.kind === 'album') albums.push({ chat, id });
        const count = forwarded(b.context);
        if (count) messages.push({ chat, id, count });
        const people = mentions(b.context, this.id);
        if (people) mentioned.push({ chat, id, mentions: people });
        if (ts >= (newest.get(chat)?.ts ?? 0)) newest.set(chat, { ts, seconds: b.context?.expiration ?? 0 });
      }
      if (receipts.length) this.#commit(() => this.#store.push({ event: 'receipts', updates: receipts }));
      if (messages.length || hidden.length || albums.length || previews.length || mentioned.length || waveforms.length) {
        this.#commit(() => this.#store.push({ event: 'forwarded', messages, viewOnce: hidden, albums, previews, mentions: mentioned, waveforms }));
      }
      at = page[page.length - 1]!;
      await new Promise(r => setImmediate(r));
    }
    this.#commit(() => {
      // Groups say so themselves, see #groupNames.
      const chats = [...newest].filter(([id, { seconds }]) => !isJidGroup(id) && this.#store.setExpiry(id, seconds)).map(([id, { seconds }]) => ({ id, disappearing: seconds }));
      if (chats.length) this.#store.push({ event: 'chats', chats });
      this.#store.setDone('context6');
    });
  }

  async #loadGroups(sock: WASocket) {
    const groups = Object.values(await sock.groupFetchAllParticipating());
    if (this.#sock !== sock || sock.getStatus() !== 'open') return;
    this.#commit(() => {
      this.#groups.clear();
      for (const g of groups) this.#groups.set(g.id, g);
      this.#groupNames(groups);
      groups.forEach(g => this.#members(g));
    });
  }

  /** The phone unlinked this device (or the user logged out): the session is useless, so start clean and offer a new code. */
  #forget(): Promise<void> {
    if (this.#forgetting) return this.#forgetting;
    const [sock, auth, calls] = [this.#sock, this.#auth, this.#calls];
    this.#sock = undefined;
    this.#presence.clear();
    this.#presenceSent.clear();
    this.#watchedAt.clear();
    this.#auth = undefined;
    this.#calls = undefined;
    this.#me = undefined;
    this.#groups.clear();
    this.#reactions.clear();
    this.#business.clear();
    this.#invalidating.clear();
    this.#timer = 0;
    const photos = this.#resetProfilePhotos();
    const done = (async () => {
      await calls?.destroy().catch(e => log('warn', 'closing calls', e));
      await sock?.destroy().catch(e => log('warn', 'destroying session socket', e));
      try { auth?.close(); } catch (e) { log('warn', 'closing session store', e); }
      try { this.#store.wipe(); } catch (e) { log('error', 'wiping store', e); }
      await photos;
      for (const suffix of ['', '-wal', '-shm']) {
        try { rmSync(join(this.#dir, `session.db${suffix}`), { force: true }); }
        catch (e) { log('warn', `removing session.db${suffix}`, e); }
      }
      this.#emit({ event: 'connection', state: 'unlinked' });
    })();
    const pending = done.finally(() => { if (this.#forgetting === pending) this.#forgetting = undefined; });
    this.#forgetting = pending;
    return pending;
  }

  #live(): WASocket {
    const s = this.#sock;
    if (!s || s.getStatus() !== 'open') throw new Error('offline');
    return s;
  }

  // --- actions --------------------------------------------------------------

  async pair({ phone }: P<'pair'>): R<'pair'> {
    if (!this.#sock) throw new Error('offline');
    return { code: await this.#sock.requestPairingCode(phone.replace(/\D/g, '')) };
  }

  /** How long messages last in chats we start. */
  #timer = 0;

  #lasting(chat: string, fresh = false): { ephemeralExpiration?: number } {
    if (fresh && this.#timer && !isJidGroup(chat) && this.#store.setExpiry(chat, this.#timer)) {
      this.#store.push({ event: 'chats', chats: [{ id: chat, disappearing: this.#timer }] });
    }
    const seconds = this.#store.expiry(chat);
    return seconds ? { ephemeralExpiration: seconds } : {};
  }

  /** Messages the app queued. It marks them sent itself, once `send` answers. */
  #queued = new Set<string>();
  /** On their way, but not yet confirmed by WhatsApp's server. */
  #unconfirmed = new Map<string, (failure?: Error) => void>();
  /** How long the server may take to confirm. The app then sends again with the same id. */
  confirmWithin = 30_000;

  /** Answers once the server has the message, not merely when it left this computer. */
  async #deliver(chat: string, id: string, content: AnyMessageContent, options: object = {}, fresh = false) {
    const sock = this.#live();
    this.#queued.add(id);
    // Listening starts first: the confirmation can arrive before the write returns.
    const confirmed = new Promise<Error | undefined>(resolve => this.#unconfirmed.set(id, resolve));
    let timer: NodeJS.Timeout | undefined;
    try {
      const written = await this.#write(sock, chat, id, content, options, fresh);
      timer = setTimeout(() => this.#settle(id, new Error('timed out waiting for WhatsApp to confirm')), this.confirmWithin);
      const failure = await confirmed;
      if (failure) {
        log('warn', 'a message was not confirmed', failure);
        throw failure;
      }
      return written;
    } finally {
      clearTimeout(timer);
      this.#unconfirmed.delete(id);
    }
  }

  #settle(id: string | null | undefined, failure?: Error) {
    if (id) this.#unconfirmed.get(id)?.(failure);
  }

  #unconfirmable() {
    for (const id of [...this.#unconfirmed.keys()]) this.#settle(id, new Error('Connection closed before WhatsApp confirmed'));
  }

  async #write(sock: WASocket, chat: string, id: string, content: AnyMessageContent, options: object, fresh: boolean) {
    const lasting = this.#lasting(chat, fresh);
    const sent = await sock.sendMessage(chat, content, { messageId: id, ...lasting, ...options });
    if (!sent) throw new Error('not sent');
    if (lasting.ephemeralExpiration) {
      this.#store.scheduleExpiry(chat, id, (num(sent.messageTimestamp as never) || Math.floor(Date.now()/1000)) + lasting.ephemeralExpiration);
    }
    if (sent.message && sent.key?.id === id) {
      this.#store.putRaw(chat, id, num(sent.messageTimestamp as never), proto.WebMessageInfo.encode(proto.WebMessageInfo.fromObject(sent)).finish());
    }
    return { ts: num(sent.messageTimestamp as never) };
  }

  async #targets(chat: string, text: string, ids?: string[]) {
    if (!ids?.length) return {};
    if (!isJidGroup(chat)) throw new Error('mentions require a group');
    const group = this.#groups.get(chat) ?? await this.#live().groupMetadata(chat);
    this.#members(group);
    const members = new Set(group.participants.flatMap(p => [this.id(p.id), this.id(p.phoneNumber || p.id)]));
    const selected = [...new Set(ids)];
    for (const id of selected) {
      const user = id.split('@')[0];
      if (!members.has(id) || !/^\d+$/.test(user) || !new RegExp(`@${user}(?!\\d)`).test(text)) {
        throw new Error('invalid group mention');
      }
    }
    return { mentions: selected };
  }

  async edit({ chat, id, text, mentions: ids }: P<'edit'>): R<'edit'> {
    const original = this.#known(chat, id);
    if (!original.key.fromMe || body(original.message)?.kind !== 'text' || !text.trim()) throw new Error('cannot edit this message');
    const targets = await this.#targets(chat, text, ids);
    const sent = await this.#live().sendMessage(chat, { text, edit: original.key, ...targets });
    if (!sent) throw new Error('edit rejected');
    this.#commit(() => this.#store.push({ event: 'edit', chat, id, text,
      mentions: (targets.mentions ?? []).map(id => ({ id, user: id.split('@')[0]! })) }));
    return null;
  }

  async send({ chat, id, text, quote, at, fresh, mentions: ids }: P<'send'>): R<'send'> {
    const quoted = quote ? this.#raw(chat, quote) : undefined;
    const targets = ids?.length ? await this.#targets(chat, text, ids) : {};
    return this.#deliver(chat, id, { text, ...targets }, { ...(quoted ? { quoted } : {}), ...(at ? { scheduledTimestamp: at } : {}) }, fresh);
  }

  async sendFile({ chat, id, path, caption, fresh, voice }: P<'sendFile'>): R<'sendFile'> {
    const mimetype = MIME[extname(path).toLowerCase()] ?? 'application/octet-stream';
    const file = { url: path };
    if (voice) {
      const wave = await waveform(path).catch(() => undefined);
      const note = { audio: file, mimetype: 'audio/ogg; codecs=opus', ptt: true, ...(wave ? { waveform: wave } : {}) };
      return this.#deliver(chat, id, note, {}, fresh);
    }
    if (extname(path).toLowerCase() === '.webp') {
      return this.#deliver(chat, id, { sticker: file }, {}, fresh);
    }
    if (extname(path).toLowerCase() === '.gif') {
      const { mkdtemp } = await import('node:fs/promises');
      const { tmpdir } = await import('node:os');
      const dir = await mkdtemp(join(tmpdir(), 'whats-rs-gif-'));
      const output = join(dir, 'animation.mp4');
      try {
        await gifToMp4(path, output);
        return await this.#deliver(chat, id, { video: { url: output }, gifPlayback: true, mimetype: 'video/mp4', caption }, {}, fresh);
      } finally {
        await rm(dir, { recursive: true, force: true }).catch(() => {});
      }
    }
    const extra = caption ? { caption } : {};
    const content: AnyMessageContent = /^image\/(jpeg|png)$/.test(mimetype) ? { image: file, mimetype, ...extra }
      : mimetype === 'video/mp4' ? { video: file, mimetype, ...extra }
      : { document: file, mimetype, fileName: basename(path), ...extra };
    return this.#deliver(chat, id, content, {}, fresh);
  }

  async react({ chat, id, emoji }: P<'react'>): R<'react'> {
    const m = this.#raw(chat, id);
    if (!m) throw new Error('message not found');
    const sock = this.#live();
    const sent = await sock.sendMessage(chat, { react: { text: emoji, key: m.key } });
    if (!sent) throw new Error('not sent');
    // Baileys' own-event echo is asynchronous and optional; commit our receipt
    // before returning so the app sees the reaction even if no echo arrives.
    this.#commit(() => {
      const sender = this.#ownId(sock);
      if (!sender) {
        log('warn', 'reaction sent without a signed-in user; no local receipt');
        return;
      }
      this.#rememberReaction(this.id(chat), id, sender, reactionText(emoji));
    });
    return null;
  }

  #known(chat: string, id: string): WAMessage {
    const m = this.#raw(chat, id);
    if (!m) throw new Error('message not found');
    return m;
  }

  async forward({ chat, id, to }: P<'forward'>): R<'forward'> {
    if (!await this.#live().sendMessage(to, { forward: this.#known(chat, id) }, this.#lasting(to))) throw new Error('not sent');
    return null;
  }

  async star({ chat, id, starred }: P<'star'>): R<'star'> {
    const { key } = this.#known(chat, id);
    await this.#live().chatModify({ star: { messages: [{ id, fromMe: !!key.fromMe }], star: starred } }, chat);
    this.#commit(() => this.#store.push({ event: 'mark', chat, id, starred }));
    return null;
  }

  async pin({ chat, id, pinned }: P<'pin'>): R<'pin'> {
    const { key } = this.#known(chat, id);
    const type = pinned ? proto.PinInChat.Type.PIN_FOR_ALL : proto.PinInChat.Type.UNPIN_FOR_ALL;
    if (!await this.#live().sendMessage(chat, { pin: key, type, ...(pinned ? { time: 2592000 as const } : {}) })) throw new Error('not sent');
    this.#commit(() => this.#store.push({ event: 'mark', chat, id, pinned }));
    return null;
  }

  async remove({ chat, id, everyone }: P<'remove'>): R<'remove'> {
    const { key, messageTimestamp } = this.#known(chat, id);
    if (everyone) {
      if (!await this.#live().sendMessage(chat, { delete: key })) throw new Error('not sent');
      this.#commit(() => this.#store.push({ event: 'delete', chat, id }));
    } else {
      await this.#live().chatModify({ deleteForMe: { deleteMedia: false, key, timestamp: num(messageTimestamp as never) } }, chat);
      this.#commit(() => this.#store.push({ event: 'mark', chat, id, gone: true }));
    }
    return null;
  }

  async read({ chat, ids }: P<'read'>): R<'read'> {
    const keys = ids.flatMap(id => this.#raw(chat, id)?.key ?? []);
    if (keys.length) await this.#live().readMessages(keys);
    return null;
  }

  async typing({ chat, active }: P<'typing'>): R<'typing'> {
    await this.#live().sendPresenceUpdate(active ? 'composing' : 'paused', chat);
    return null;
  }

  async presence({ online }: P<'presence'>): R<'presence'> {
    await this.#live().sendPresenceUpdate(online ? 'available' : 'unavailable');
    return null;
  }

  async watch({ chats }: P<'watch'>): R<'watch'> {
    const s = this.#live();
    const now = Date.now();
    const fresh: string[] = [];
    for (const chat of chats) {
      if (!chat || typeof chat !== 'string' || this.#isMe(chat, s) || fresh.includes(chat)) continue;
      // Explicit requests are refreshes, not only first subscriptions: a phone
      // that goes offline without a usable update is corrected by re-subscribing.
      // A short guard drops the duplicate ask when opening a chat right after connecting.
      if (now - (this.#watchedAt.get(chat) ?? 0) < 1_500) continue;
      this.#watchedAt.set(chat, now);
      // Let the fresh snapshot through even when the state is unchanged, so a
      // re-subscribe after reconnect or chat open restores the header.
      this.#presenceSent.delete(chat);
      fresh.push(chat);
      if (fresh.length >= 80) break;
    }
    await Promise.all(fresh.map(async chat => {
      try {
        await s.presenceSubscribe(chat);
      } catch (e) {
        this.#watchedAt.delete(chat);
        log('warn', 'presence subscribe failed', e);
      }
    }));
    return null;
  }

  async modify({ chat, pinned, archived, mutedUntil, markRead }: P<'modify'>): R<'modify'> {
    const s = this.#live();
    if (markRead !== undefined) {
      const lastMessages = this.#newest(chat);
      if (!lastMessages.length) throw new Error('no messages to mark');
      await s.chatModify({ markRead, lastMessages }, chat);
    }
    if (pinned !== undefined) await s.chatModify({ pin: pinned }, chat);
    if (mutedUntil !== undefined) await s.chatModify({ mute: !mutedUntil ? null : mutedUntil >= Number.MAX_SAFE_INTEGER ? -1 : mutedUntil * 1000 }, chat);
    if (archived !== undefined) {
      const lastMessages = this.#newest(chat);
      if (!lastMessages.length) throw new Error('no messages to archive');
      await s.chatModify({ archive: archived, lastMessages }, chat);
    }
    return null;
  }

  /** Tells WhatsApp up to where a change to a whole chat goes. */
  #newest(chat: string): Pick<WAMessage, 'key' | 'messageTimestamp'>[] {
    for (const bytes of this.#store.lastRaw(chat)) {
      const { key, messageTimestamp, participant } = proto.WebMessageInfo.decode(bytes) as WAMessage;
      if (!key?.id || !messageTimestamp || Number(messageTimestamp) <= 0) continue;
      // Synced history names a group message's sender beside the key, where WhatsApp does not look.
      if (isJidGroup(chat) && !key.fromMe && !key.participant) {
        if (!participant) continue;
        key.participant = participant;
      }
      return [{ key, messageTimestamp }];
    }
    return [];
  }

  async disappearing({ chat, seconds }: P<'disappearing'>): R<'disappearing'> {
    await this.#live().sendMessage(chat, { disappearingMessagesInChat: seconds });
    this.#commit(() => {
      this.#store.setExpiry(chat, seconds);
      this.#store.push({ event: 'chats', chats: [{ id: chat, disappearing: seconds }] });
    });
    return null;
  }

  async block({ chat, blocked }: P<'block'>): R<'block'> {
    await this.#live().updateBlockStatus(chat, blocked ? 'block' : 'unblock');
    this.#commit(() => this.#store.push({ event: 'chats', chats: [{ id: chat, blocked }] }));
    return null;
  }

  async clear({ chat }: P<'clear'>): R<'clear'> {
    const s = this.#live();
    const lastMessages = this.#newest(chat);
    if (lastMessages.length) await s.chatModify({ clear: true, lastMessages }, chat);
    this.#commit(() => { this.#store.dropRaw(chat); this.#store.push({ event: 'chatCleared', chat }) });
    return null;
  }

  async deleteChat({ chat }: P<'deleteChat'>): R<'deleteChat'> {
    const s = this.#live();
    const lastMessages = this.#newest(chat);
    if (lastMessages.length) await s.chatModify({ delete: true, lastMessages }, chat);
    this.#commit(() => { this.#store.dropRaw(chat); this.#store.push({ event: 'chatGone', chat }) });
    return null;
  }

  async leave({ chat }: P<'leave'>): R<'leave'> {
    await this.#live().groupLeave(chat);
    return null;
  }

  async callLink({ video }: P<'callLink'>): R<'callLink'> {
    const token = await this.#live().createCallLink(video ? 'video' : 'audio');
    if (!token) throw new Error('WhatsApp did not return a link');
    return { url: `${video ? CALL_VIDEO_PREFIX : CALL_AUDIO_PREFIX}${token}` };
  }

  #calling(): CallCenter {
    this.#live();
    const calls = this.#calls;
    if (!calls) throw new Error('Calls are not available on this connection.');
    return calls;
  }

  async call({ chat, video }: P<'call'>): R<'call'> {
    return this.#calling().place({ chat, video });
  }

  async joinCall({ link, video }: P<'joinCall'>): R<'joinCall'> {
    return this.#calling().joinLink({ link, video });
  }

  async answer({ id, video }: P<'answer'>): R<'answer'> {
    return this.#calling().answer({ id, video });
  }

  async decline({ id }: P<'decline'>): R<'decline'> {
    return this.#calling().decline({ id });
  }

  async hangup({ id }: P<'hangup'>): R<'hangup'> {
    return this.#calling().hangup({ id });
  }

  async callMute({ id, muted }: P<'callMute'>): R<'callMute'> {
    return this.#calling().mute({ id, muted });
  }

  async callVideo({ id, on }: P<'callVideo'>): R<'callVideo'> {
    return this.#calling().video({ id, on });
  }

  /**
   * Our About. WhatsApp now keeps it as a "text status", which can have an emoji and can
   * run out; accounts that never changed theirs since still have the older kind.
   */
  async #about(s: WASocket, me: string): Promise<string> {
    const ask = async <T>(name: string, parser: (node: BinaryNode) => T): Promise<T | undefined> => {
      const q = new USyncQuery().withUser(new USyncUser().withId(me));
      q.protocols.push({ name, parser, getQueryElement: () => ({ tag: name, attrs: {} }), getUserElement: () => null });
      const answer = await s.executeUSyncQuery(q).catch(e => log('warn', `reading ${name}`, e));
      return (answer?.list[0] as Record<string, T> | undefined)?.[name];
    };
    const now = await ask('text_status', node => {
      const { text = '', ephemeral_duration_sec: lasts, last_update_time: since } = node.attrs;
      const emoji = getBinaryNodeChild(node, 'emoji')?.attrs.content ?? '';
      const over = Number(lasts) > 0 && Number(since) > 0 && (Number(since) + Number(lasts)) * 1000 < Date.now();
      return { shape: Object.keys(node.attrs), text: over ? '' : [emoji, text].filter(Boolean).join(' ') };
    });
    // Some keep theirs empty with a character that cannot be seen.
    const blank = !!now?.text && !/[^\p{C}\p{Z}\u115f\u1160\u2800\u3164\uffa0]/u.test(now.text);
    const old = now?.text ? '' : await ask('status', node => node.content?.toString() ?? '');
    // Only the shape: what it says is private.
    log('info', `about: new kind ${now ? `[${now.shape}] ${now.text.length}${blank ? ' blank' : ''}` : 'none'}, old kind ${old?.length ?? 'none'}`);
    return blank ? '' : now?.text || old || '';
  }

  async account(): R<'account'> {
    const s = this.#live();
    const me = jidNormalizedUser(s.user!.id);
    // Each is worth showing without the others.
    const or = async <T>(what: Promise<T>, instead: T) => what.catch(e => { log('warn', 'reading account', e); return instead; });
    const [privacy, about, timer, handle] = await Promise.all([
      s.fetchPrivacySettings(true),
      or(this.#about(s, me), ''),
      or(s.fetchDisappearingDuration(me), undefined),
      // Baileys keeps it up to date from then on, and WhatsApp limits how often it can be asked.
      s.user?.username !== undefined ? s.user.username : or(s.getUsername().then(u => u.username), null),
    ]);
    const seconds = (timer?.[0] as { disappearing_mode?: { duration?: unknown } } | undefined)?.disappearing_mode?.duration;
    if (timer) this.#timer = Number(seconds) || 0;
    return {
      name: s.user?.name ?? '', username: handle ?? null, about, timer: this.#timer,
      privacy: Object.fromEntries(Object.entries(privacy).filter((e): e is [string, string] => typeof e[1] === 'string')),
    };
  }

  async setPrivacy({ name, value }: P<'setPrivacy'>): R<'setPrivacy'> {
    const s = this.#live();
    const set: Record<string, (value: never) => Promise<void>> = {
      last: s.updateLastSeenPrivacy, online: s.updateOnlinePrivacy, profile: s.updateProfilePicturePrivacy, status: s.updateStatusPrivacy,
      readreceipts: s.updateReadReceiptsPrivacy, groupadd: s.updateGroupsAddPrivacy, calladd: s.updateCallPrivacy, messages: s.updateMessagesPrivacy,
    };
    if (!Object.hasOwn(set, name)) throw new Error('unknown privacy setting');
    await set[name]!(value as never);
    return null;
  }

  async setTimer({ seconds }: P<'setTimer'>): R<'setTimer'> {
    await this.#live().updateDefaultDisappearingMode(seconds);
    this.#timer = seconds;
    return null;
  }

  async setProfile({ name, about, username }: P<'setProfile'>): R<'setProfile'> {
    const s = this.#live();
    if (name !== undefined) await s.updateProfileName(name);
    if (about !== undefined) await s.updateProfileStatus(about);
    if (username !== undefined) await (username ? s.setUsername(username) : s.removeUsername());
    return null;
  }

  async setPhoto({ path }: P<'setPhoto'>): R<'setPhoto'> {
    const s = this.#live();
    if (path === null) await s.removeProfilePicture(jidNormalizedUser(s.user!.id));
    // Baileys' own function needs an image library; Dak has already made the picture.
    else await s.query({ tag: 'iq', attrs: { to: S_WHATSAPP_NET, type: 'set', xmlns: 'w:profile:picture' }, content: [{ tag: 'picture', attrs: { type: 'image' }, content: readFileSync(path) }] });
    return null;
  }

  async createGroup({ name, people }: P<'createGroup'>): R<'createGroup'> {
    const g = await this.#live().groupCreate(name, people);
    this.#commit(() => { this.#groups.set(g.id, g); this.#groupNames([g]); this.#members(g); });
    return { chat: g.id };
  }

  async joinChannel({ link }: P<'joinChannel'>): R<'joinChannel'> {
    const s = this.#live();
    const raw = link.trim();
    const code = raw.match(/whatsapp\.com\/channel\/([A-Za-z0-9_-]+)/)?.[1] ?? raw;
    if (!code) throw new Error('Enter a WhatsApp channel link or invite code.');
    const meta = await s.newsletterMetadata('invite', code);
    if (!meta?.id) throw new Error('Channel not found.');
    await s.newsletterFollow(meta.id);
    const msgs = await s.newsletterFetchMessages(meta.id, 20, undefined as never, undefined as never).catch(() => []);
    this.#commit(() => {
      this.#store.push({ event: 'chats', chats: [{ id: meta.id, ...(cleanName(meta.name) ? { name: cleanName(meta.name) } : {}), ts: Math.floor(Date.now() / 1000) }] });
      if (msgs?.length) {
        const dto = this.#take(msgs);
        if (dto.length) this.#store.push({ event: 'messages', messages: dto, origin: 'history' });
      }
    });
    return { chat: meta.id };
  }

  async download({ chat, id, dir }: P<'download'>): R<'download'> {
    const m = this.#raw(chat, id);
    const info = m && body(m.message)?.media;
    if (!m || !info) throw new Error('file not found');
    mkdirSync(dir, { recursive: true });
    // The sender picks the file name, so keep only its extension, and only a plain one.
    const wanted = extname(info.name ?? '').toLowerCase();
    const ext = /^\.[a-z0-9]{1,8}$/.test(wanted) ? wanted : (EXT[(info.mime ?? '').split(';')[0]!.trim()] ?? '.bin');
    const path = join(dir, `${id.replace(/[^A-Za-z0-9]/g, '')}${ext}`);
    const sock = this.#live();
    const stream = await downloadMediaMessage(m, 'stream', {}, { logger: waLogger, reuploadRequest: sock.updateMediaMessage });
    await pipeline(stream, createWriteStream(`${path}.part`));
    await rename(`${path}.part`, path);
    return { path };
  }

  async fullPhoto({ chat }: P<'fullPhoto'>): R<'fullPhoto'> {
    if (typeof chat !== 'string' || !PHOTO_JID.test(chat)) throw new Error('invalid chat');
    const gen = this.#photoGen;
    let url: string | undefined;
    try {
      url = await this.#live().profilePictureUrl(jidNormalizedUser(chat), 'image', PHOTO_QUERY_MS);
    } catch (e) {
      if (isPhotoDenied(e)) return { path: null };
      throw e;
    }
    if (!url) return { path: null };
    const { bytes, ext } = await this.#fetchProfilePhoto(photoUrl(url), Date.now() + PHOTO_TOTAL_MS, gen);
    if (gen !== this.#photoGen) return { path: null };
    // Only the one being looked at is kept.
    const dir = this.#photoDir();
    return this.#photoLocked(async () => {
      if (gen !== this.#photoGen) return { path: null };
      await mkdir(dir, { recursive: true, mode: 0o700 });
      for (const old of await readdir(dir)) if (old.startsWith('full-')) await rm(join(dir, old), { force: true });
      if (gen !== this.#photoGen) return { path: null };
      const path = join(dir, `full-${randomBytes(8).toString('hex')}${ext}`);
      await writeFile(path, bytes, { mode: 0o600 });
      if (gen !== this.#photoGen) {
        await rm(path, { force: true }).catch(() => {});
        return { path: null };
      }
      return { path };
    });
  }

  // Serialize invalidation with disk writes. A lookup started before the
  // notification may finish, but cannot overwrite the subsequent refresh.
  #invalidating = new Map<string, Promise<void>>();
  #pictureChanged(chat: string, removed: boolean) {
    if (!PHOTO_JID.test(chat)) return;
    const key = photoKey(chat);
    const gen = this.#photoGen;
    const previous = this.#invalidating.get(key) ?? this.#photoInflight.get(key);
    const task = (async () => {
      await previous?.catch(() => {});
      if (gen !== this.#photoGen) return;
      if (removed) return this.#rememberMissingPhoto(key, gen);
      await this.#photoLocked(async () => {
        const current = await this.#ensurePhotoCacheLocked();
        if (gen !== this.#photoGen) return;
        const old = current.entries[key];
        if (!old) return;
        const entries = { ...current.entries };
        delete entries[key];
        this.#photoCache = { entries };
        await this.#persistPhotoEntriesLocked(entries, gen);
        if (old.file) await this.#removePhotoFiles([old.file], gen);
      });
    })().catch(e => log('warn', 'invalidating contact picture', e));
    this.#invalidating.set(key, task);
    this.#emit({ event: 'photoChanged', chat, removed });
    void task.finally(() => { if (this.#invalidating.get(key) === task) this.#invalidating.delete(key); });
  }

  async profilePhoto({ chat }: P<'profilePhoto'>): R<'profilePhoto'> {
    if (typeof chat !== 'string' || !PHOTO_JID.test(chat)) throw new Error('invalid chat');
    const jid = jidNormalizedUser(chat);
    const key = photoKey(this.id(jid));
    while (this.#invalidating.has(key)) await this.#invalidating.get(key);
    for (let attempt = 0; attempt < 2; attempt++) {
      const gen = this.#photoGen;
      const entries = await this.#photoEntries();
      if (gen !== this.#photoGen) continue;
      const entry = entries[key];
      const now = Date.now();
      if (entry && entry.expires > now) {
        if (entry.missing) return { path: null };
        const path = this.#photoPath(entry.file!);
        const exists = await isPhotoFile(path);
        if (gen !== this.#photoGen) continue;
        if (exists) return { path };
      }
      let stale: string | undefined;
      if (entry && !entry.missing && entry.file) {
        const path = this.#photoPath(entry.file);
        if (await isPhotoFile(path)) stale = path;
        if (gen !== this.#photoGen) continue;
      }
      const sock = this.#sock && this.#sock.getStatus() === 'open' ? this.#sock : undefined;
      if (!sock) {
        if (stale) return { path: stale };
        if (entry?.missing) return { path: null };
        throw new Error('offline');
      }
      const pending = this.#photoInflight.get(key);
      if (this.#invalidating.has(key)) return this.profilePhoto({chat});
      if (pending) return pending;
      const task = this.#refreshProfilePhoto(key, chat, sock, gen, stale);
      this.#photoInflight.set(key, task);
      try { return await task; } finally { if (this.#photoInflight.get(key) === task) this.#photoInflight.delete(key); }
    }
    throw new Error('offline');
  }

  async #refreshProfilePhoto(key: string, chat: string, sock: WASocket, gen: number, stale?: string): Promise<{ path: string | null }> {
    const deadline = Date.now() + PHOTO_TOTAL_MS;
    const scope = new AbortController();
    this.#photoAborts.add(scope);
    let held = false;
    try {
      held = await this.#acquirePhotoSlot(deadline);
      if (!held) throw new Error('profile photo timed out');
      if (gen !== this.#photoGen) return { path: null };
      const remaining = deadline - Date.now();
      if (remaining <= 0) throw new Error('profile photo timed out');
      const lookupMs = Math.max(1, Math.min(PHOTO_QUERY_MS, remaining));
      let url: string | undefined | null;
      try {
        const lookup = Promise.resolve().then(() => sock.profilePictureUrl(chat, 'preview', lookupMs));
        url = await withTimeout(abortable(lookup, scope.signal), lookupMs + 100);
      } catch (e) {
        if (isPhotoDenied(e)) {
          if (gen === this.#photoGen) await this.#rememberMissingPhoto(key, gen).catch(() => {});
          return { path: null };
        }
        if (gen !== this.#photoGen) return { path: null };
        if (this.#photoSocketLost(sock) && stale) return { path: stale };
        if (e instanceof Error && e.message.includes('profile photo')) throw e;
        throw new Error('profile photo unavailable');
      }
      if (gen !== this.#photoGen) return { path: null };
      if (url == null) {
        await this.#rememberMissingPhoto(key, gen).catch(() => {});
        return { path: null };
      }
      const target = photoUrl(url);
      const fetched = await this.#fetchProfilePhoto(target, deadline, gen);
      if (gen !== this.#photoGen) return { path: null };
      const saved = await this.#savePhoto(key, gen, fetched.bytes, fetched.ext);
      if (!saved) return { path: null };
      return { path: saved };
    } catch (e) {
      if (gen !== this.#photoGen) return { path: null };
      if (e instanceof Error && e.message.includes('profile photo')) throw e;
      if (this.#photoSocketLost(sock) && stale) return { path: stale };
      throw new Error('profile photo unavailable');
    } finally {
      this.#photoAborts.delete(scope);
      if (held) this.#releasePhotoSlot();
    }
  }

  async #fetchProfilePhoto(url: string, deadline: number, gen: number): Promise<{ bytes: Buffer; ext: string }> {
    const remaining = deadline - Date.now();
    if (remaining <= 0) throw new Error('profile photo timed out');
    const wait = Math.max(1, Math.min(PHOTO_FETCH_MS, remaining));
    const controller = new AbortController();
    this.#photoAborts.add(controller);
    const work = (async () => {
      const res = await fetch(url, {
        method: 'GET',
        redirect: 'manual',
        signal: controller.signal,
        headers: { accept: 'image/jpeg,image/png,image/webp' },
      });
      if (res.type === 'opaqueredirect' || res.redirected || (res.status >= 300 && res.status < 400)) throw new Error('profile photo redirect rejected');
      if (res.status !== 200) throw new Error('profile photo request failed');
      const mime = (photoHeader(res.headers, 'content-type') ?? '').split(';', 1)[0]!.trim().toLowerCase();
      const ext = PHOTO_TYPES[mime];
      if (!ext) throw new Error('unexpected profile photo content type');
      const length = photoHeader(res.headers, 'content-length');
      if (length != null) {
        const trimmed = length.trim();
        if (!/^\d+$/.test(trimmed)) throw new Error('invalid profile photo size');
        if (Number(trimmed) > PHOTO_MAX_BYTES) throw new Error('profile photo exceeds size limit');
      }
      const bytes = await readPhotoBody(res, PHOTO_MAX_BYTES);
      if (gen !== this.#photoGen) throw new Error('profile photo reset');
      return { bytes, ext };
    })();
    try {
      return await withTimeout(work, wait, () => controller.abort());
    } catch (e) {
      controller.abort();
      work.catch(() => {});
      if (gen !== this.#photoGen) throw new Error('profile photo reset');
      if (e instanceof Error && e.message.includes('profile photo')) throw e;
      if (controller.signal.aborted) throw new Error('profile photo timed out');
      throw new Error('profile photo download failed');
    } finally {
      this.#photoAborts.delete(controller);
    }
  }

  #photoDir(): string { return join(this.#dir, PHOTO_DIR); }

  #photoPath(file: string): string {
    if (!PHOTO_FILE.test(file)) throw new Error('profile photo path rejected');
    return join(this.#photoDir(), file);
  }

  #photoLocked<T>(work: () => Promise<T> | T): Promise<T> {
    const run = this.#photoLock.then(work, work);
    this.#photoLock = run.then(() => {}, () => {});
    return run;
  }

  async #ensurePhotoCacheLocked(): Promise<{ entries: Record<string, PhotoCacheEntry> }> {
    if (!this.#photoCache) {
      const entries = await readPhotoIndex(this.#photoDir());
      if (!this.#photoCache) this.#photoCache = { entries };
    }
    return this.#photoCache;
  }

  async #photoEntries(): Promise<Record<string, PhotoCacheEntry>> {
    if (this.#photoCache) return this.#photoCache.entries;
    return this.#photoLocked(async () => (await this.#ensurePhotoCacheLocked()).entries);
  }

  async #persistPhotoEntriesLocked(entries: Record<string, PhotoCacheEntry>, gen: number): Promise<boolean> {
    if (gen !== this.#photoGen) return false;
    const dir = this.#photoDir();
    const tmp = join(dir, `.index-${randomBytes(8).toString('hex')}.tmp`);
    try {
      await mkdir(dir, { recursive: true, mode: 0o700 });
      await writeFile(tmp, JSON.stringify({ v: 1, entries }), { encoding: 'utf8', flag: 'wx', mode: 0o600 });
      await rename(tmp, join(dir, 'index.json'));
      if (gen !== this.#photoGen) return false;
      this.#photoCache = { entries };
      return true;
    } catch {
      await rm(tmp, { force: true }).catch(() => {});
      log('warn', 'saving profile photo cache');
      return false;
    }
  }

  async #removePhotoFiles(files: Iterable<string>, gen: number): Promise<void> {
    for (const file of new Set(files)) {
      if (!PHOTO_FILE.test(file) || gen !== this.#photoGen) continue;
      await rm(this.#photoPath(file), { force: true }).catch(() => {});
    }
  }

  async #rememberMissingPhoto(key: string, gen: number): Promise<void> {
    await this.#photoLocked(async () => {
      if (gen !== this.#photoGen) return;
      const current = await this.#ensurePhotoCacheLocked();
      if (gen !== this.#photoGen) return;
      const old = current.entries[key];
      const now = Date.now();
      const next = { ...current.entries, [key]: { missing: true as const, expires: now + PHOTO_MISSING_TTL_MS } };
      const pruned = prunePhotoEntries(next, now);
      if (!(await this.#persistPhotoEntriesLocked(pruned.entries, gen))) return;
      const gone: string[] = [];
      if (old && !old.missing && old.file) gone.push(old.file);
      for (const removed of pruned.removed) {
        const entry = current.entries[removed];
        if (entry && !entry.missing && entry.file) gone.push(entry.file);
      }
      await this.#removePhotoFiles(gone, gen);
    });
  }

  async #savePhoto(key: string, gen: number, bytes: Buffer, ext: string): Promise<string | null> {
    return this.#photoLocked(async () => {
      if (gen !== this.#photoGen) return null;
      const current = await this.#ensurePhotoCacheLocked();
      if (gen !== this.#photoGen) return null;
      const dir = this.#photoDir();
      const file = `${randomBytes(16).toString('hex')}${ext}`;
      if (!PHOTO_FILE.test(file)) return null;
      const final = this.#photoPath(file);
      const tmp = join(dir, `.photo-${randomBytes(8).toString('hex')}.tmp`);
      try {
        await mkdir(dir, { recursive: true, mode: 0o700 });
        await writeFile(tmp, bytes, { flag: 'wx', mode: 0o600 });
        if (gen !== this.#photoGen) {
          await rm(tmp, { force: true }).catch(() => {});
          return null;
        }
        await rename(tmp, final);
      } catch {
        await rm(tmp, { force: true }).catch(() => {});
        log('warn', 'saving profile photo');
        return null;
      }
      if (gen !== this.#photoGen) {
        await rm(final, { force: true }).catch(() => {});
        return null;
      }
      const old = current.entries[key];
      const now = Date.now();
      const merged = { ...current.entries, [key]: { missing: false, file, expires: now + PHOTO_TTL_MS } };
      const pruned = prunePhotoEntries(merged, now);
      if (!(await this.#persistPhotoEntriesLocked(pruned.entries, gen))) {
        if (gen === this.#photoGen) await rm(final, { force: true }).catch(() => {});
        return null;
      }
      const gone: string[] = [];
      if (old && !old.missing && old.file && old.file !== file) gone.push(old.file);
      for (const removed of pruned.removed) {
        const entry = current.entries[removed];
        if (entry && !entry.missing && entry.file && entry.file !== file) gone.push(entry.file);
      }
      await this.#removePhotoFiles(gone, gen);
      return gen === this.#photoGen ? final : null;
    });
  }

  async #acquirePhotoSlot(deadline: number): Promise<boolean> {
    if (this.#photoActive < PHOTO_MAX_CONCURRENT) {
      this.#photoActive++;
      return true;
    }
    const remaining = deadline - Date.now();
    if (remaining <= 0) return false;
    return new Promise<boolean>(resolve => {
      let settled = false;
      let timer!: ReturnType<typeof setTimeout>;
      const settle = (granted: boolean) => {
        if (settled) return;
        settled = true;
        clearTimeout(timer);
        resolve(granted);
      };
      timer = setTimeout(() => {
        const i = this.#photoWaiters.indexOf(settle);
        if (i >= 0) this.#photoWaiters.splice(i, 1);
        settle(false);
      }, remaining);
      this.#photoWaiters.push(settle);
    });
  }

  #releasePhotoSlot() {
    const next = this.#photoWaiters.shift();
    if (next) next(true);
    else this.#photoActive = Math.max(0, this.#photoActive - 1);
  }

  #photoSocketLost(sock: WASocket): boolean {
    return this.#sock !== sock || sock.getStatus() !== 'open';
  }

  #resetProfilePhotos(): Promise<void> {
    this.#photoGen++;
    for (const controller of [...this.#photoAborts]) controller.abort();
    this.#photoAborts.clear();
    this.#photoInflight.clear();
    this.#photoCache = { entries: {} };
    const waiters = this.#photoWaiters.splice(0);
    for (const settle of waiters) settle(false);
    return this.#photoLocked(async () => {
      try { await rm(this.#photoDir(), { recursive: true, force: true }); }
      catch { log('warn', 'clearing profile photos'); }
    });
  }

  async logout(): R<'logout'> {
    if (this.#opening) await this.#opening.catch(e => log('warn', 'opening session', e));
    const sock = this.#sock;
    if (sock?.getStatus() === 'open') await sock.logout().catch(e => log('warn', 'logout', e));
    if (this.#sock || this.#forgetting) await this.#forget().catch(e => log('error', 'forgetting session', e));
    return null;
  }

  async close() {
    if (this.#closeTask) return this.#closeTask;
    this.#closing = true;
    clearInterval(this.#activityTimer);
    clearInterval(this.#expiryTimer);
    this.#closeTask = (async () => {
      await this.#opening?.catch(e => log('warn', 'opening session', e));
      await this.#forgetting?.catch(e => log('warn', 'forgetting session', e));
      const [sock, auth, calls] = [this.#sock, this.#auth, this.#calls];
      this.#unconfirmable();
      this.#sock = undefined;
      this.#auth = undefined;
      this.#calls = undefined;
      this.#me = undefined;
      this.#groups.clear();
      await calls?.destroy().catch(e => log('warn', 'closing calls', e));
      await sock?.destroy().catch(e => log('warn', 'destroying socket', e));
      await auth?.saveCreds().catch(e => log('error', 'saving session at shutdown', e));
      try { auth?.close(); } catch (e) { log('warn', 'closing session store', e); }
    })();
    return this.#closeTask;
  }
}

type PhotoCacheEntry = { missing: boolean; file?: string; expires: number };

const PHOTO_DIR = 'profile-photos';
const PHOTO_TTL_MS = 5 * 60 * 1000;
const PHOTO_MISSING_TTL_MS = 5 * 60 * 1000;
const PHOTO_TOTAL_MS = 8_000;
const PHOTO_QUERY_MS = 5_000;
const PHOTO_FETCH_MS = 5_000;
const PHOTO_MAX_BYTES = 2 * 1024 * 1024;
const PHOTO_MAX_CONCURRENT = 4;
const PHOTO_MAX_ENTRIES = 2048;
const PHOTO_HOST = 'pps.whatsapp.net';
const PHOTO_TYPES: Record<string, string> = {
  'image/jpeg': '.jpg', 'image/jpg': '.jpg', 'image/png': '.png', 'image/webp': '.webp',
};
const PHOTO_FILE = /^[a-f0-9]{32}\.(?:jpg|png|webp)$/;
const PHOTO_KEY = /^[a-f0-9]{64}$/;
const PHOTO_JID = /^[A-Za-z0-9][A-Za-z0-9._:+-]{0,63}@(?:s\.whatsapp\.net|lid|g\.us)$/;

function photoKey(chat: string): string {
  return createHash('sha256').update(chat).digest('hex');
}

function isPhotoRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

function readPhotoEntry(value: unknown): PhotoCacheEntry | undefined {
  if (!isPhotoRecord(value)) return undefined;
  const expires = value.expires;
  if (typeof expires !== 'number' || !Number.isFinite(expires) || expires <= 0) return undefined;
  if (value.missing === true) return { missing: true, expires };
  if (typeof value.file === 'string' && PHOTO_FILE.test(value.file)) return { missing: false, file: value.file, expires };
  return undefined;
}

async function readPhotoIndex(dir: string): Promise<Record<string, PhotoCacheEntry>> {
  let parsed: unknown;
  try { parsed = JSON.parse(await readFile(join(dir, 'index.json'), 'utf8')); }
  catch { return {}; }
  if (!isPhotoRecord(parsed) || parsed.v !== 1 || !isPhotoRecord(parsed.entries)) return {};
  const entries: Record<string, PhotoCacheEntry> = {};
  for (const [key, value] of Object.entries(parsed.entries)) {
    if (!PHOTO_KEY.test(key)) continue;
    const entry = readPhotoEntry(value);
    if (entry) entries[key] = entry;
  }
  return entries;
}

function prunePhotoEntries(entries: Record<string, PhotoCacheEntry>, now: number): { entries: Record<string, PhotoCacheEntry>; removed: string[] } {
  const kept: Record<string, PhotoCacheEntry> = {};
  const removed: string[] = [];
  for (const [key, entry] of Object.entries(entries)) {
    if (entry.expires <= now) removed.push(key);
    else kept[key] = entry;
  }
  const keys = Object.keys(kept);
  if (keys.length >= PHOTO_MAX_ENTRIES) {
    keys.sort((a, b) => kept[a]!.expires - kept[b]!.expires);
    while (keys.length >= PHOTO_MAX_ENTRIES) {
      const key = keys.shift()!;
      removed.push(key);
      delete kept[key];
    }
  }
  return { entries: kept, removed };
}

async function isPhotoFile(path: string): Promise<boolean> {
  try {
    const info = await stat(path);
    return info.isFile() && info.size > 0;
  } catch { return false; }
}

function photoUrl(raw: unknown): string {
  if (typeof raw !== 'string' || raw.length === 0 || raw.length > 8192 || /[\s\\\u0000-\u001f\u007f]/.test(raw)) {
    throw new Error('unexpected profile photo URL');
  }
  let url: URL;
  try { url = new URL(raw); }
  catch { throw new Error('unexpected profile photo URL'); }
  if (url.protocol !== 'https:' || url.hostname !== PHOTO_HOST || url.port !== '' || url.username !== '' || url.password !== '') {
    throw new Error('unexpected profile photo URL');
  }
  return url.toString();
}

function isPhotoDenied(error: unknown): boolean {
  const looksDenied = (message: string) => /item[-_ ]?not[-_ ]?found|not[-_ ]?found|not[-_ ]?authori[sz]ed|unauthori[sz]ed|forbidden|denied|no profile|profile picture.*(?:missing|unavailable)/.test(message.toLowerCase());
  if (typeof error === 'string') return looksDenied(error);
  if (typeof error !== 'object' || error === null) return false;
  const e = error as {
    message?: unknown; data?: unknown; code?: unknown; statusCode?: unknown;
    output?: { statusCode?: unknown; payload?: { code?: unknown } };
  };
  for (const code of [e.data, e.code, e.statusCode, e.output?.statusCode, e.output?.payload?.code]) {
    if (code === 401 || code === 403 || code === 404 || code === '401' || code === '403' || code === '404') return true;
  }
  return typeof e.message === 'string' && looksDenied(e.message);
}

function withTimeout<T>(promise: Promise<T>, ms: number, onTimeout?: () => void): Promise<T> {
  let timer: ReturnType<typeof setTimeout> | undefined;
  const limit = new Promise<never>((_, reject) => {
    timer = setTimeout(() => {
      try { onTimeout?.(); } catch {}
      reject(new Error('profile photo timed out'));
    }, Math.max(1, ms));
  });
  return Promise.race([promise, limit]).finally(() => { if (timer) clearTimeout(timer); });
}

function abortable<T>(promise: Promise<T>, signal: AbortSignal): Promise<T> {
  if (signal.aborted) return Promise.reject(new Error('profile photo reset'));
  return new Promise<T>((resolve, reject) => {
    const onAbort = () => reject(new Error('profile photo reset'));
    signal.addEventListener('abort', onAbort, { once: true });
    promise.then(
      value => { signal.removeEventListener('abort', onAbort); resolve(value); },
      error => { signal.removeEventListener('abort', onAbort); reject(error); },
    );
  });
}

function photoHeader(headers: unknown, name: string): string | null {
  if (headers && typeof (headers as { get?: unknown }).get === 'function') {
    return (headers as { get: (n: string) => string | null }).get(name);
  }
  if (headers && typeof headers === 'object') {
    const record = headers as Record<string, unknown>;
    const key = Object.keys(record).find(k => k.toLowerCase() === name);
    const value = key ? record[key] : undefined;
    if (typeof value === 'string') return value;
    if (Array.isArray(value) && typeof value[0] === 'string') return value[0];
  }
  return null;
}

async function readPhotoBody(res: Response, max: number): Promise<Buffer> {
  const body = res.body as (ReadableStream<Uint8Array> & AsyncIterable<Uint8Array>) | null | undefined;
  const chunks: Buffer[] = [];
  let total = 0;
  const add = (chunk: Uint8Array) => {
    total += chunk.byteLength;
    if (total > max) throw new Error('profile photo exceeds size limit');
    chunks.push(Buffer.from(chunk.buffer, chunk.byteOffset, chunk.byteLength));
  };
  if (body && typeof body.getReader === 'function') {
    const reader = body.getReader();
    try {
      for (;;) {
        const { done, value } = await reader.read();
        if (done) break;
        if (value) add(value);
      }
    } catch (e) {
      try { await reader.cancel(); } catch {}
      if (e instanceof Error && e.message.includes('profile photo')) throw e;
      throw new Error('profile photo download failed');
    }
  } else if (body && typeof body[Symbol.asyncIterator] === 'function') {
    for await (const chunk of body) {
      if (!(chunk instanceof Uint8Array)) throw new Error('profile photo download failed');
      add(chunk);
    }
  } else if (typeof res.arrayBuffer === 'function') {
    const data = await res.arrayBuffer();
    if (data.byteLength > max) throw new Error('profile photo exceeds size limit');
    add(new Uint8Array(data));
  } else {
    throw new Error('profile photo download failed');
  }
  if (!total) throw new Error('profile photo empty');
  return Buffer.concat(chunks, total);
}
