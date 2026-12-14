// Sharing from the page: hash the files, register /tolo/1, serve downloads until the invite runs
// out (DESIGN.md, *Browser*, *Invite lifetime*).

import { Inbox, type RtcChannel, type RtcNode } from './node';
import { Admission, CHUNK, VERSION, protocolFor, formatInvite, hashBlob, sameBytes, type FileEntry, type Msg } from './proto';

export interface Picked {
  /** `/`-separated, relative: the file's name, or its path under a picked folder. */
  path: string;
  file: File;
}

export interface Share {
  files: { file: File; entry: FileEntry }[];
  dirs: string[];
}

export async function scan(picked: Picked[], dirs: string[], onHashed: (path: string) => void): Promise<Share> {
  const files = [];
  const seen = new Set<string>();
  for (const { path, file } of picked.sort((a, b) => (a.path < b.path ? -1 : 1))) {
    if (seen.has(path)) throw new Error(`picked twice: ${path}`);
    seen.add(path);
    files.push({ file, entry: { path, size: file.size, hash: await hashBlob(file), exec: false } });
    onHashed(path);
  }
  return { files, dirs };
}

/** Folders and files dropped on the page, empty folders included. */
export async function fromDrop(items: DataTransferItemList): Promise<{ picked: Picked[]; dirs: string[] }> {
  const picked: Picked[] = [];
  const dirs: string[] = [];
  const walk = async (entry: FileSystemEntry, path: string): Promise<void> => {
    if (entry.isFile) {
      const file = await new Promise<File>((ok, fail) => (entry as FileSystemFileEntry).file(ok, fail));
      picked.push({ path, file });
    } else if (entry.isDirectory) {
      const reader = (entry as FileSystemDirectoryEntry).createReader();
      const children: FileSystemEntry[] = [];
      for (;;) {
        const batch = await new Promise<FileSystemEntry[]>((ok, fail) => reader.readEntries(ok, fail));
        if (!batch.length) break;
        children.push(...batch);
      }
      if (!children.length) dirs.push(path);
      for (const child of children) await walk(child, `${path}/${child.name}`);
    }
  };
  const entries = [...items].map((i) => i.webkitGetAsEntry()).filter((e): e is FileSystemEntry => !!e);
  for (const entry of entries) await walk(entry, entry.name);
  return { picked, dirs };
}

export class Sharing extends EventTarget {
  readonly id = crypto.getRandomValues(new Uint8Array(8));
  readonly token = crypto.getRandomValues(new Uint8Array(16));
  readonly admission: Admission;

  constructor(
    readonly node: RtcNode,
    readonly share: Share,
    downloads: number,
    expiresMs: number
  ) {
    super();
    this.admission = new Admission(downloads, Date.now() + expiresMs);
  }

  invite(long: boolean): string {
    return formatInvite({ peer: this.node.peerId, id: this.id, token: this.token, hint: long ? this.node.hint : undefined });
  }

  async start() {
    await this.node.register(protocolFor(this.id), (channel) => this.serve(channel));
  }

  private log(text: string) {
    this.dispatchEvent(new CustomEvent('log', { detail: text }));
  }

  private async serve(channel: RtcChannel) {
    const inbox = new Inbox(channel);
    let admitted = false;
    let completed = false;
    try {
      completed = await this.session(inbox, () => (admitted = true));
      if (completed) this.log(`${channel.peer} finished`);
    } catch (e) {
      const refusal = (e as { refusal?: Msg }).refusal;
      if (refusal) await inbox.send(refusal).catch(() => {});
      this.log(`${channel.peer}: ${(e as Error).message}`);
    }
    channel.close();
    if (admitted) {
      this.admission.left(channel.peer, completed);
      this.dispatchEvent(new Event('change'));
    }
  }

  private async session(inbox: Inbox, admitted: () => void): Promise<boolean> {
    const refuse = (code: string, message: string) => Object.assign(new Error(`refused: ${message} (${code})`), { refusal: { t: 'error', code, message } as Msg });
    const hello = await inbox.next();
    if (!hello) return false;
    if (hello.t !== 'hello') throw refuse('bad_request', 'expected hello');
    if (hello.v !== VERSION) throw refuse('bad_request', `unsupported version ${hello.v}`);
    if (!sameBytes(hello.token, this.token)) throw refuse('bad_token', 'wrong invite token');
    const no = this.admission.admit(inbox.channel.peer);
    if (no?.t === 'error') throw refuse(no.code, no.message);
    admitted();
    this.dispatchEvent(new Event('change'));
    this.log(`${inbox.channel.peer} connected`);
    await inbox.send({ t: 'manifest', files: this.share.files.map((f) => f.entry), dirs: this.share.dirs });
    for (;;) {
      const msg = await inbox.next();
      if (!msg) return false;
      if (msg.t === 'done') return true;
      if (msg.t !== 'get') throw refuse('bad_request', 'expected get or done');
      const source = this.share.files[msg.file];
      if (!source) throw refuse('bad_request', `no file ${msg.file}`);
      if (msg.offset > source.entry.size) throw refuse('bad_request', 'offset past the end of the file');
      for (let offset = msg.offset; offset < source.entry.size; offset += CHUNK) {
        let bytes: Uint8Array;
        try {
          bytes = new Uint8Array(await source.file.slice(offset, Math.min(offset + CHUNK, source.entry.size)).arrayBuffer());
        } catch {
          throw refuse('changed', `${source.entry.path} can't be read any more`);
        }
        await inbox.send({ t: 'data', file: msg.file, offset, bytes });
      }
    }
  }
}
