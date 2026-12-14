// Browser ↔ CLI, both directions, through the loopback relay (e2e/setup.ts).
import { expect, test, type Page } from '@playwright/test';
import { spawn, spawnSync, type ChildProcess } from 'node:child_process';
import { mkdirSync, mkdtempSync, readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { encode, formatInvite, parseInvite, protocolFor } from '../src/lib/proto';

const tolo = process.env.TOLO!;
const page = (invite = '') => `./?bootstrap=${encodeURIComponent(process.env.RELAY_WS!)}${invite && `#${invite}`}`;
const noise = (n: number) => Buffer.from(Array.from({ length: n }, (_, i) => (i * 2654435761) >>> 13 & 0xff));

const senders: ChildProcess[] = [];
test.afterEach(() => senders.splice(0).forEach((c) => c.kill()));

test('the wire format and protocol ids match the CLI (src/proto.rs)', async () => {
  expect(protocolFor(new Uint8Array([0, 1, 2, 3, 0xfc, 0xfd, 0xfe, 0xff]))).toBe('/tolo/1/00010203fcfdfeff');
  const invite = { peer: '12D3KooWLu2o', id: new Uint8Array(8).fill(3), token: new Uint8Array(16).fill(7) };
  expect(parseInvite(`https://x/#${formatInvite(invite)}`)).toEqual({ ...invite, hint: undefined });
  expect(() => parseInvite('tolo1.12D3KooWLu2o.' + 'B'.repeat(22))).toThrow(/id/);
  expect([...encode({ t: 'done' })]).toEqual([0xa1, 0x61, 0x74, 0x64, 0x64, 0x6f, 0x6e, 0x65]);
});

/** `tolo send` on the CLI's node; resolves to its invite. */
function cliSend(paths: string[], args: string[] = []) {
  const child = spawn(tolo, ['--node', process.env.CLI_NODE!, 'send', ...paths, ...args], { stdio: ['ignore', 'pipe', 'inherit'] });
  const invite = new Promise<string>((ok, fail) => {
    child.stdout.once('data', (d: Buffer) => ok(d.toString().split('\n')[0].trim()));
    child.once('exit', (code) => fail(new Error(`tolo send exited: ${code}`)));
  });
  senders.push(child);
  const exited = new Promise<number | null>((ok) => child.once('exit', ok));
  return { invite, exited, child };
}

function tree() {
  const dir = mkdtempSync(join(process.env.E2E_DIR!, 'src-'));
  const root = join(dir, 'photos');
  mkdirSync(join(root, 'sub'), { recursive: true });
  mkdirSync(join(root, 'empty-dir'));
  writeFileSync(join(root, 'sub', 'small.txt'), 'hello');
  writeFileSync(join(root, 'empty.txt'), '');
  writeFileSync(join(root, 'big.bin'), noise(3_000_000));
  return root;
}

async function ready(p: Page) {
  await expect(p.locator('#status')).toHaveText('ready');
  // Reachable once the hint (`rtc1.` + a base64url peer record) names a circuit through the relay.
  await expect
    .poll(async () => Buffer.from((await p.evaluate(() => (window as any).tolo.node.hint as string)).slice(5), 'base64url').toString('latin1'))
    .toContain('p2p-circuit');
}

test('the CLI sends, the browser saves into a folder', async ({ page: p }) => {
  // The folder picker, answered with the origin-private file system: no native dialog in tests.
  await p.addInitScript(() => ((window as any).showDirectoryPicker = () => navigator.storage.getDirectory()));
  const root = tree();
  const send = cliSend([root]);
  await p.goto(page(await send.invite));
  await expect(p.locator('#receive-card')).toHaveClass(/focus/);
  await expect(p.locator('#status')).toHaveText('ready');
  await p.click('#receive');
  await expect(p.locator('#recv-status')).toHaveText(/^Done/, { timeout: 120_000 });
  expect(await send.exited).toBe(0);
  await expect(p.locator('#recv-files .path')).toHaveText(['photos/big.bin', 'photos/empty.txt', 'photos/sub/small.txt']);
  await expect(p.locator('#recv-files .info')).toHaveText([/✓$/, /✓$/, /✓$/]);

  const read = (path: string) =>
    p.evaluate(async (path) => {
      let dir = await navigator.storage.getDirectory();
      const parts = path.split('/');
      for (const part of parts.slice(0, -1)) dir = await dir.getDirectoryHandle(part);
      const file = await (await dir.getFileHandle(parts.at(-1)!)).getFile();
      return [...new Uint8Array(await file.arrayBuffer())];
    }, path);
  expect(Buffer.from(await read('photos/big.bin')).equals(readFileSync(join(root, 'big.bin')))).toBe(true);
  expect(Buffer.from(await read('photos/sub/small.txt')).toString()).toBe('hello');
  expect(await read('photos/empty.txt')).toEqual([]);
  const entries = await p.evaluate(async () => {
    const dir = await (await navigator.storage.getDirectory()).getDirectoryHandle('photos');
    const names = [];
    for await (const name of (dir as any).keys()) names.push(name);
    return names.sort();
  });
  expect(entries).toEqual(['big.bin', 'empty-dir', 'empty.txt', 'sub']);
});

test('the CLI sends, a browser without folder access saves downloads', async ({ page: p }) => {
  await p.addInitScript(() => {
    delete (window as any).showDirectoryPicker;
    delete (Window.prototype as any).showDirectoryPicker;
  });
  const dir = mkdtempSync(join(process.env.E2E_DIR!, 'one-'));
  writeFileSync(join(dir, 'a.bin'), noise(1_000_000));
  writeFileSync(join(dir, 'b.txt'), 'bee');
  const send = cliSend([join(dir, 'a.bin'), join(dir, 'b.txt')], ['--long']);
  await p.goto(page(await send.invite));
  await expect(p.locator('#save-note')).toContainText('download');
  await expect(p.locator('#status')).toHaveText('ready');
  const downloads: Record<string, Buffer> = {};
  p.on('download', async (d) => {
    const path = join(dir, `got-${d.suggestedFilename()}`);
    await d.saveAs(path);
    downloads[d.suggestedFilename()] = readFileSync(path);
  });
  await p.click('#receive');
  await expect(p.locator('#recv-status')).toHaveText(/^Done/, { timeout: 120_000 });
  await expect.poll(() => Object.keys(downloads).sort()).toEqual(['a.bin', 'b.txt']);
  expect(downloads['a.bin'].equals(readFileSync(join(dir, 'a.bin')))).toBe(true);
  expect(downloads['b.txt'].toString()).toBe('bee');
  expect(await send.exited).toBe(0);
});

for (const long of [false, true]) {
  test(`the browser sends, the CLI receives (${long ? 'long' : 'short'} invite)`, async ({ page: p }) => {
    await p.goto(page());
    await ready(p);
    const big = noise(2_000_000);
    await p.setInputFiles('#files', [
      { name: 'big.bin', mimeType: 'application/octet-stream', buffer: big },
      { name: 'note.txt', mimeType: 'text/plain', buffer: Buffer.from('from the browser') },
    ]);
    await expect(p.locator('#picked')).toContainText('2 files');
    await expect(p.locator('#picked-list .path')).toHaveText(['big.bin', 'note.txt']);
    await expect(p.locator('#picked-list .info')).toHaveText(['1.9 MiB', '16 B']);
    await p.click('#share');
    await expect(p.locator('#send-result')).toBeVisible();
    if (long) await p.check('#long');
    const invite = await p.inputValue('#invite');
    expect(invite.includes('.rtc1.')).toBe(long);

    const out = mkdtempSync(join(process.env.E2E_DIR!, 'cli-out-'));
    const recv = spawnSync(tolo, ['--node', process.env.CLI_NODE!, 'recv', invite, '-o', out], { encoding: 'utf8', timeout: 120_000 });
    expect(recv.status, recv.stderr).toBe(0);
    expect(readFileSync(join(out, 'big.bin')).equals(big)).toBe(true);
    expect(readFileSync(join(out, 'note.txt'), 'utf8')).toBe('from the browser');
    await expect(p.locator('#send-status')).toContainText('All receivers are done');
  });
}
