// Global setup: builds the CLI, starts a relay (the DHT everyone bootstraps from; browsers reach it
// on /ws) and one rtc-node for the CLI side, all on loopback with fresh identities. Its addresses
// go to the tests in the environment. Needs `rtc-node` on PATH, or RTC_NODE.
//
// Shelling out on purpose: cargo and the binaries are what's built and tested.
import { spawn, spawnSync, type ChildProcess } from 'node:child_process';
import { existsSync, mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { createServer } from 'node:net';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';

const ROOT = resolve(import.meta.dirname, '..', '..');
const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));

async function until<T>(what: string, check: () => Promise<T | undefined> | T | undefined, ms = 60_000): Promise<T> {
  const deadline = Date.now() + ms;
  while (Date.now() < deadline) {
    try {
      const value = await check();
      if (value) return value;
    } catch {
      // not yet
    }
    await sleep(200);
  }
  throw new Error(`timed out waiting for ${what}`);
}

const freePort = () =>
  new Promise<number>((ok) => {
    const server = createServer().listen(0, '127.0.0.1', () => {
      const { port } = server.address() as { port: number };
      server.close(() => ok(port));
    });
  });

export default async function setup() {
  if (spawnSync('cargo', ['build', '--bin', 'tolo'], { cwd: ROOT, stdio: 'inherit' }).status !== 0) throw new Error('cargo build failed');
  process.env.TOLO = join(ROOT, 'target', 'debug', process.platform === 'win32' ? 'tolo.exe' : 'tolo');

  const dir = mkdtempSync(join(tmpdir(), 'tolo-web-e2e-'));
  const bin = process.env.RTC_NODE || 'rtc-node';
  const children: ChildProcess[] = [];
  const start = async (name: string, args: string[]) => {
    const ws = `127.0.0.1:${await freePort()}`;
    const child = spawn(bin, [
      '--state-dir', join(dir, name), '--ws-listen', ws, '--dns', 'false', '--upnp', 'false', '--mdns', 'false',
      '--nodetrust', 'false', '--auto-update', 'false', '--crash-reports', 'false', '--report', 'false', '--probe', 'false',
      ...args,
    ], { stdio: ['ignore', 'ignore', 'inherit'], env: { ...process.env, RUST_LOG: process.env.RUST_LOG || 'warn' } });
    children.push(child);
    await until(`${name}'s node`, async () => (await fetch(`http://${ws}/admin`)).ok);
    return `ws://${ws}`;
  };

  const [tcp, wsPort] = [await freePort(), await freePort()];
  const listen = [`/ip4/127.0.0.1/tcp/${tcp}`, `/ip4/127.0.0.1/tcp/${wsPort}/ws`];
  await start('relay', ['--is-relay', '--auto-relay', 'false', ...listen.flatMap((a) => ['--listen', a, '--external-addr', a])]);
  const addrs = join(dir, 'relay', 'addrs');
  const relayAddrs = await until('the relay addresses', () => (existsSync(addrs) ? readFileSync(addrs, 'utf8').split('\n').filter(Boolean) : undefined));
  const relayTcp = relayAddrs.find((a) => a.includes(`/tcp/${tcp}/p2p/`));
  const relayWs = relayAddrs.find((a) => a.includes(`/tcp/${wsPort}/ws/p2p/`));
  if (!relayTcp || !relayWs) throw new Error(`relay addresses: ${relayAddrs.join(', ')}`);
  process.env.RELAY_WS = relayWs;
  process.env.CLI_NODE = await start('cli', ['--listen', '/ip4/127.0.0.1/tcp/0', '--bootstrap', relayTcp, '--reservations', '1']);
  process.env.E2E_DIR = dir;

  return async () => {
    for (const child of children) child.kill();
    await sleep(500);
    rmSync(dir, { recursive: true, force: true });
  };
}
