// Receiving in the page (DESIGN.md, *Browser*): into a folder the user picks, with part files and
// resume, where the File System Access API exists; otherwise in memory, saved as downloads.

import { Inbox, type RtcNode } from './node';
import { PART, VERSION, protocolFor, hashBlob, parseInvite, safePath, sameBytes, type FileEntry, type Msg } from './proto';

/** Where the files go. */
export interface Target {
  existing(parts: string[], entry: FileEntry): Promise<'same' | 'differs' | 'absent'>;
  mkdir(parts: string[]): Promise<void>;
  open(parts: string[], entry: FileEntry): Promise<Sink>;
}

export interface Sink {
  /** Where to resume: bytes already there. */
  offset: number;
  write(bytes: Uint8Array): Promise<void>;
  /** Checks the hash; on a match, puts the file in place. */
  finish(): Promise<boolean>;
}

async function dirOf(root: FileSystemDirectoryHandle, parts: string[], create: boolean) {
  let dir = root;
  for (const part of parts) dir = await dir.getDirectoryHandle(part, { create });
  return dir;
}

export class FolderTarget implements Target {
  constructor(readonly root: FileSystemDirectoryHandle) {}

  async existing(parts: string[], entry: FileEntry) {
    try {
      const dir = await dirOf(this.root, parts.slice(0, -1), false);
      const file = await (await dir.getFileHandle(parts.at(-1)!)).getFile();
      return file.size === entry.size && sameBytes(await hashBlob(file), entry.hash) ? 'same' : 'differs';
    } catch (e) {
      if ((e as DOMException).name === 'NotFoundError') return 'absent';
      if ((e as DOMException).name === 'TypeMismatchError') return 'differs'; // a folder in the way
      throw e;
    }
  }

  async mkdir(parts: string[]) {
    await dirOf(this.root, parts, true);
  }

  async open(parts: string[], entry: FileEntry): Promise<Sink> {
    const dir = await dirOf(this.root, parts.slice(0, -1), true);
    const name = parts.at(-1)!;
    const part = await dir.getFileHandle(name + PART, { create: true });
    let offset = (await part.getFile()).size;
    if (offset > entry.size) offset = 0;
    const writable = await part.createWritable({ keepExistingData: offset > 0 });
    await writable.truncate(offset);
    await writable.seek(offset);
    return {
      offset,
      write: (bytes) => writable.write(bytes as Uint8Array<ArrayBuffer>),
      finish: async () => {
        await writable.close();
        if (!sameBytes(await hashBlob(await part.getFile()), entry.hash)) {
          await dir.removeEntry(name + PART);
          return false;
        }
        await dir.removeEntry(name).catch(() => {});
        const movable = part as FileSystemFileHandle & { move?: (name: string) => Promise<void> };
        if (movable.move) {
          await movable.move(name);
        } else {
          const out = await (await dir.getFileHandle(name, { create: true })).createWritable();
          await out.write(await part.getFile());
          await out.close();
          await dir.removeEntry(name + PART);
        }
        return true;
      },
    };
  }
}

/** Without the File System Access API: each file in memory, then saved as a download. Folders
 * can't be made, so the path goes into the name. */
export class DownloadTarget implements Target {
  async existing() {
    return 'absent' as const;
  }

  async mkdir() {}

  async open(parts: string[], entry: FileEntry): Promise<Sink> {
    const chunks: Uint8Array<ArrayBuffer>[] = [];
    return {
      offset: 0,
      write: async (bytes) => void chunks.push(bytes as Uint8Array<ArrayBuffer>),
      finish: async () => {
        const blob = new Blob(chunks);
        if (!sameBytes(await hashBlob(blob), entry.hash)) return false;
        const a = Object.assign(document.createElement('a'), { href: URL.createObjectURL(blob), download: parts.join('_') });
        a.click();
        setTimeout(() => URL.revokeObjectURL(a.href), 60_000);
        return true;
      },
    };
  }
}

export interface FileProgress {
  path: string;
  size: number;
  /** Bytes we have. */
  got: number;
  state: 'waiting' | 'receiving' | 'done' | 'there';
}

export interface Progress {
  total: number;
  done: number;
  file?: string;
  files: FileProgress[];
  /** The file whose row changed, if one did. */
  changed?: number;
}

/** The SDK fails every `open` with `open_failed`; libp2p-rtc's message says which error it was
 * (its `Error`'s Display, src/lib.rs). */
function errorCode(err: Error & { code?: string }): string | undefined {
  if (/^no addresses found for /.test(err.message)) return 'not_found';
  if (/^the peer doesn't speak /.test(err.message)) return 'unsupported_protocol';
  if (/^dial(ling)? /i.test(err.message)) return 'dial_failed';
  return err.code;
}

/** How long to keep looking for a sender nobody knows yet. */
const FIND_FOR_MS = 60_000;

/** A sender is found through records that take a few seconds to spread after its node starts,
 * and its first ones may lack the relay circuits it gets later, so `not_found` and `dial_failed`
 * are retried for a while. */
async function open(node: RtcNode, peer: string, protocol: string, hint: string | undefined, onLooking: () => void) {
  const started = Date.now();
  for (;;) {
    try {
      return await node.open(peer, protocol, { hint });
    } catch (e) {
      const err = e as Error;
      const code = errorCode(err);
      if ((code === 'not_found' || code === 'dial_failed') && Date.now() - started < FIND_FOR_MS) {
        onLooking();
        await new Promise((r) => setTimeout(r, 3000));
        continue;
      }
      if (code === 'not_found' || code === 'dial_failed') {
        throw new Error(`can't reach the sender: is their tolo still running? A long invite connects faster. (${err.message})`);
      }
      if (code === 'unsupported_protocol') throw new Error("the sender isn't sharing this invite (any more)");
      throw e;
    }
  }
}

export async function receive(
  node: RtcNode,
  text: string,
  target: Target,
  { onProgress, overwrite, onLooking }: { onProgress: (p: Progress) => void; overwrite: (paths: string[]) => boolean; onLooking: () => void }
) {
  const invite = parseInvite(text);
  const channel = await open(node, invite.peer, await protocolFor(invite.token), invite.hint, onLooking);
  const inbox = new Inbox(channel);
  const next = async (): Promise<Msg> => {
    const msg = await inbox.next();
    if (!msg) throw new Error('the sender closed the channel');
    if (msg.t === 'error') throw new Error(`the sender refused: ${msg.message} (${msg.code})`);
    return msg;
  };
  try {
    await inbox.send({ t: 'hello', v: VERSION, token: invite.token });
    const manifest = await next();
    if (manifest.t !== 'manifest') throw new Error(`expected a manifest, got ${manifest.t}`);
    const files = manifest.files.map((entry) => ({ entry, parts: safePath(entry.path) }));
    const dirs = manifest.dirs.map(safePath);
    for (const { entry } of files) if (entry.hash.length !== 32) throw new Error(`malformed manifest: hash of ${entry.path}`);

    const progress: Progress = {
      total: files.reduce((n, f) => n + f.entry.size, 0),
      done: 0,
      files: files.map(({ entry }) => ({ path: entry.path, size: entry.size, got: 0, state: 'waiting' })),
    };
    const todo: number[] = [];
    const conflicts: string[] = [];
    for (const [i, { entry, parts }] of files.entries()) {
      const state = await target.existing(parts, entry);
      if (state === 'same') {
        progress.done += entry.size;
        Object.assign(progress.files[i], { got: entry.size, state: 'there' });
      } else {
        if (state === 'differs') conflicts.push(entry.path);
        todo.push(i);
      }
    }
    onProgress(progress);
    if (conflicts.length && !overwrite(conflicts)) throw new Error(`not overwriting ${conflicts.join(', ')}`);
    for (const parts of dirs) await target.mkdir(parts);

    for (const index of todo) {
      const { entry, parts } = files[index];
      const row = progress.files[index];
      progress.file = entry.path;
      progress.changed = index;
      row.state = 'receiving';
      let ok = false;
      for (let attempt = 0; attempt < 2 && !ok; attempt++) {
        const sink = await target.open(parts, entry);
        let offset = sink.offset;
        progress.done += offset;
        row.got = offset;
        onProgress(progress);
        if (offset < entry.size) await inbox.send({ t: 'get', file: index, offset });
        while (offset < entry.size) {
          const msg = await next();
          if (msg.t !== 'data' || msg.file !== index || msg.offset !== offset || !msg.bytes.length || offset + msg.bytes.length > entry.size) {
            throw new Error(`unexpected message from the sender: ${msg.t}`);
          }
          await sink.write(msg.bytes);
          offset += msg.bytes.length;
          progress.done += msg.bytes.length;
          row.got = offset;
          onProgress(progress);
        }
        ok = await sink.finish();
        if (!ok) progress.done -= entry.size;
      }
      if (ok) {
        row.state = 'done';
        onProgress(progress);
      }
      if (!ok) throw new Error(`${entry.path} doesn't match its hash after fetching it twice`);
    }
    await inbox.send({ t: 'done' });
    progress.file = undefined;
    progress.changed = undefined;
    onProgress(progress);
    channel.close();
    // Until the sender closes too: `done` must reach it first.
    while (await inbox.next().catch(() => null));
  } catch (e) {
    channel.reset();
    throw e;
  }
}
