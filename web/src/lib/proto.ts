// The /tolo/1 protocol and invite codes, as the CLI has them (DESIGN.md). Keep the two in step.

import { Encoder } from 'cbor-x';
import { createBLAKE3 } from 'hash-wasm';

export const VERSION = 1;

/** The invite's own protocol, `/tolo/1/<id in hex>`, so one tab can share several invites at
 * once. The id is random, unrelated to the token: every peer connected to the sender sees it. */
export const protocolFor = (id: Uint8Array) => `/tolo/1/${[...id].map((b) => b.toString(16).padStart(2, '0')).join('')}`;
/** 256 KiB keeps libp2p-rtc's 4 MiB channel window full. */
export const CHUNK = 256 * 1024;
export const LINK_BASE = 'https://free-network.github.io/tolo/#';

export interface FileEntry {
  path: string;
  size: number;
  hash: Uint8Array;
  exec: boolean;
}

export type Msg =
  | { t: 'hello'; v: number; token: Uint8Array }
  | { t: 'manifest'; files: FileEntry[]; dirs: string[] }
  | { t: 'get'; file: number; offset: number }
  | { t: 'data'; file: number; offset: number; bytes: Uint8Array }
  | { t: 'done' }
  | { t: 'error'; code: string; message: string };

// Plain CBOR maps and byte strings, as the CLI's ciborium writes them: no records, no tags.
// `int64AsNumber` (offsets past 4 GiB) is missing from cbor-x's typings.
const cbor = new Encoder({ useRecords: false, tagUint8Array: false, mapsAsObjects: true, variableMapSize: true, ...{ int64AsNumber: true } });

export const encode = (msg: Msg): Uint8Array => cbor.encode(msg);

export function decode(bytes: Uint8Array): Msg {
  const msg = cbor.decode(bytes);
  if (!msg || typeof msg.t !== 'string') throw new Error('malformed /tolo/1 message');
  return msg as Msg;
}

// --- invites -------------------------------------------------------------------------------

export interface Invite {
  peer: string;
  id: Uint8Array;
  token: Uint8Array;
  hint?: string;
}

const BASE58 = /^[1-9A-HJ-NP-Za-km-z]+$/;

export function b64url(bytes: Uint8Array): string {
  return btoa(String.fromCharCode(...bytes)).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
}

export function unb64url(text: string): Uint8Array | undefined {
  if (!/^[A-Za-z0-9_-]*$/.test(text)) return undefined;
  try {
    return Uint8Array.from(atob(text.replace(/-/g, '+').replace(/_/g, '/')), (c) => c.charCodeAt(0));
  } catch {
    return undefined;
  }
}

export function formatInvite({ peer, id, token, hint }: Invite): string {
  return `tolo1.${peer}.${b64url(id)}.${b64url(token)}${hint ? `.${hint}` : ''}`;
}

/** Accepts the bare code or a link with the code as its fragment. */
export function parseInvite(text: string): Invite {
  text = text.trim();
  const code = text.includes('#') ? text.slice(text.lastIndexOf('#') + 1) : text;
  const [prefix, peer, id, token, ...rest] = code.split('.');
  if (prefix !== 'tolo1') throw new Error('not a tolo invite (it starts with `tolo1.`)');
  if (!peer || !BASE58.test(peer)) throw new Error("the invite's peer id is malformed");
  const idBytes = id === undefined ? undefined : unb64url(id);
  if (!idBytes || idBytes.length !== 8) throw new Error("the invite's id is malformed");
  const bytes = token === undefined ? undefined : unb64url(token);
  if (!bytes || bytes.length !== 16) throw new Error("the invite's token is malformed");
  const hint = rest.length ? rest.join('.') : undefined;
  if (hint !== undefined && !hint.startsWith('rtc1.')) throw new Error("the invite's hint is malformed");
  return { peer, id: idBytes, token: bytes, hint };
}

// --- receiving -----------------------------------------------------------------------------

export const PART = '.tolo-part';

/** Checks a path from the sender: relative, `/`-separated, creatable on every OS. Returns its
 * segments. */
export function safePath(path: string): string[] {
  const parts = path.split('/');
  for (const part of parts) {
    const bad = (why: string) => new Error(`the sender sent an unsafe path ${JSON.stringify(path)}: ${why}`);
    if (part === '' || part === '.' || part === '..') throw bad('empty, `.` or `..` segment');
    // eslint-disable-next-line no-control-regex
    if (/[\x00-\x1f\x7f\\:<>"|?*]/.test(part)) throw bad("a character Windows can't use");
    if (/[. ]$/.test(part)) throw bad('ends in a dot or space');
    const stem = part.split('.')[0].toUpperCase();
    if (['CON', 'PRN', 'AUX', 'NUL'].includes(stem) || /^(COM|LPT)[0-9]$/.test(stem)) throw bad('a name Windows reserves');
    if (part.endsWith(PART)) throw bad("tolo's own part-file suffix");
  }
  return parts;
}

export async function hashBlob(blob: Blob): Promise<Uint8Array> {
  const hasher = await createBLAKE3();
  hasher.init();
  for (let at = 0; at < blob.size; at += 4 * 1024 * 1024) {
    hasher.update(new Uint8Array(await blob.slice(at, at + 4 * 1024 * 1024).arrayBuffer()));
  }
  return hasher.digest('binary');
}

export const sameBytes = (a: Uint8Array, b: Uint8Array) => a.length === b.length && a.every((x, i) => x === b[i]);

// --- invite lifetime -----------------------------------------------------------------------

/** A receiver in progress without an open channel for this long loses its place. */
export const IDLE_MS = 10 * 60 * 1000;

/** Who may download: at most `limit` receivers, completed or in progress. A receiver that
 * completed may download again without taking another place. */
export class Admission {
  completed = new Set<string>();
  /** In progress: open channels, and since when none is open. */
  active = new Map<string, { open: number; since: number }>();

  constructor(
    readonly limit: number,
    readonly deadline: number
  ) {}

  admit(peer: string, now = Date.now()): Msg | undefined {
    if (now >= this.deadline) return { t: 'error', code: 'expired', message: 'this invite has expired' };
    for (const [p, a] of this.active) if (a.open === 0 && now - a.since >= IDLE_MS) this.active.delete(p);
    const active = this.active.get(peer);
    if (active) {
      active.open++;
      return undefined;
    }
    if (!this.completed.has(peer) && this.completed.size + this.active.size >= this.limit) {
      return { t: 'error', code: 'used_up', message: 'this invite has no downloads left' };
    }
    this.active.set(peer, { open: 1, since: now });
    return undefined;
  }

  left(peer: string, completed: boolean, now = Date.now()) {
    if (completed) {
      this.active.delete(peer);
      this.completed.add(peer);
    } else {
      const active = this.active.get(peer);
      if (active) {
        active.open--;
        active.since = now;
      }
    }
  }

  finished(now = Date.now()): boolean {
    const open = [...this.active.values()].some((a) => a.open > 0);
    return !open && (this.completed.size >= this.limit || now >= this.deadline);
  }
}
