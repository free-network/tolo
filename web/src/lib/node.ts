// The in-page libp2p-rtc node (@libp2p-rtc/web), loaded from libp2p-rtc's site: the same
// origin as ours, so its wasm and proof-of-work worker load as they're meant to.

import { decode, encode, type Msg } from './proto';

const SDK = 'https://free-network.github.io/libp2p-rtc/web/dist/index.js';

/** The parts of @libp2p-rtc/web we use (web/README.md in libp2p-rtc). */
export interface RtcChannel extends EventTarget {
  readonly peer: string;
  closed: boolean;
  write(data: Uint8Array): Promise<void>;
  close(): void;
  reset(): void;
}

export interface RtcNode extends EventTarget {
  peerId: string;
  hint: string;
  register(protocol: string, onChannel: (channel: RtcChannel) => void): Promise<void>;
  open(peer: string, protocol: string, options?: { hint?: string }): Promise<RtcChannel>;
}

/** `?sdk=` loads another build of the SDK, `?bootstrap=` (repeatable) other relays: for tests. */
export async function startNode(): Promise<RtcNode> {
  const params = new URLSearchParams(location.search);
  const { RtcNode } = await import(/* @vite-ignore */ params.get('sdk') || SDK);
  const bootstrap = params.getAll('bootstrap');
  return RtcNode.start({ bootstrap: bootstrap.length ? bootstrap : undefined, storage: 'tolo', regular: { tor: false } });
}

/** A channel's messages, read one at a time. */
export class Inbox {
  private queue: (Msg | null | Error)[] = [];
  private wake?: () => void;

  constructor(readonly channel: RtcChannel) {
    channel.addEventListener('message', (e) => {
      try {
        this.push(decode((e as CustomEvent<Uint8Array>).detail));
      } catch (err) {
        this.push(err as Error);
      }
    });
    channel.addEventListener('eof', () => this.push(null));
    channel.addEventListener('closed', (e) => {
      const error = (e as CustomEvent<{ message: string } | null>).detail;
      this.push(error ? new Error(`the channel closed: ${error.message}`) : null);
    });
  }

  private push(item: Msg | null | Error) {
    this.queue.push(item);
    this.wake?.();
  }

  /** The next message; `null` once the peer is done. */
  async next(): Promise<Msg | null> {
    while (!this.queue.length) await new Promise<void>((r) => (this.wake = r));
    const item = this.queue.shift()!;
    if (item instanceof Error) throw item;
    return item;
  }

  send(msg: Msg): Promise<void> {
    return this.channel.write(encode(msg));
  }
}
