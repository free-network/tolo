// The page: starts the in-page node, wires the send and receive forms.

import { startNode, type RtcNode } from './lib/node';
import { LINK_BASE } from './lib/proto';
import { DownloadTarget, FolderTarget, receive, type FileProgress, type Target } from './lib/recv';
import { Sharing, fromDrop, scan, type Picked } from './lib/send';

const $ = <T extends HTMLElement>(id: string) => document.getElementById(id) as T;
const status = $('status');
const log = (list: string, text: string) => $(list).append(Object.assign(document.createElement('li'), { textContent: text }));
const size = (n: number) => (n < 1024 ? `${n} B` : n < 1024 ** 2 ? `${(n / 1024).toFixed(1)} KiB` : n < 1024 ** 3 ? `${(n / 1024 ** 2).toFixed(1)} MiB` : `${(n / 1024 ** 3).toFixed(2)} GiB`);

/** A row of a file list: the path, and its size or state. */
function fileRow(path: string, info: string) {
  const li = document.createElement('li');
  li.append(Object.assign(document.createElement('span'), { className: 'path', textContent: path, title: path }));
  li.append(Object.assign(document.createElement('span'), { className: 'info', textContent: info }));
  return li;
}

let picked: Picked[] = [];
let dirs: string[] = [];
let sharing: Sharing | undefined;
const debug = { node: undefined as RtcNode | undefined, sharing: () => sharing, received: false };
Object.assign(window, { tolo: debug });

const nodeReady = startNode().then(
  (node) => {
    debug.node = node;
    status.textContent = 'ready';
    status.dataset.state = 'ready';
    return node;
  },
  (e) => {
    status.textContent = `node failed: ${(e as Error).message}`;
    status.dataset.state = 'error';
    throw e;
  }
);

// --- send ---------------------------------------------------------------------------------

function showPicked() {
  const total = picked.reduce((n, p) => n + p.file.size, 0);
  $('picked').textContent = picked.length || dirs.length ? `${picked.length} files, ${size(total)}${dirs.length ? `, ${dirs.length} empty folders` : ''}` : 'Nothing picked yet.';
  $<HTMLButtonElement>('share').disabled = !picked.length && !dirs.length;
  $('picked-list').replaceChildren(
    ...[...picked].sort((a, b) => (a.path < b.path ? -1 : 1)).map((p) => fileRow(p.path, size(p.file.size))),
    ...dirs.map((d) => fileRow(`${d}/`, 'empty folder'))
  );
}

function pick(files: FileList | null) {
  if (!files) return;
  for (const file of files) picked.push({ path: file.webkitRelativePath || file.name, file });
  showPicked();
}

$<HTMLInputElement>('files').addEventListener('change', (e) => pick((e.target as HTMLInputElement).files));
$<HTMLInputElement>('folder').addEventListener('change', (e) => pick((e.target as HTMLInputElement).files));
const drop = $('drop');
drop.addEventListener('dragover', (e) => {
  e.preventDefault();
  drop.classList.add('over');
});
drop.addEventListener('dragleave', () => drop.classList.remove('over'));
drop.addEventListener('drop', async (e) => {
  e.preventDefault();
  drop.classList.remove('over');
  const dropped = await fromDrop(e.dataTransfer!.items);
  picked.push(...dropped.picked);
  dirs.push(...dropped.dirs);
  showPicked();
});

$('share').addEventListener('click', async () => {
  const button = $<HTMLButtonElement>('share');
  button.disabled = true;
  try {
    const node = await nodeReady;
    let hashed = 0;
    const share = await scan(picked, dirs, () => (button.textContent = `Hashing… ${++hashed}/${picked.length}`));
    const downloads = Math.max(1, Number($<HTMLInputElement>('downloads').value) || 1);
    sharing = new Sharing(node, share, downloads, Number($<HTMLSelectElement>('expires').value) * 1000);
    sharing.addEventListener('log', (e) => log('send-log', (e as CustomEvent<string>).detail));
    const update = () => {
      const a = sharing!.admission;
      const ended = a.finished();
      $('send-status').textContent = ended
        ? a.completed.size >= a.limit
          ? 'All receivers are done. The invite has ended.'
          : 'The invite has expired.'
        : `${a.completed.size} of ${a.limit} receivers done. Keep this tab open.`;
    };
    sharing.addEventListener('change', update);
    setInterval(update, 5000);
    await sharing.start();
    const showInvite = () => ($<HTMLInputElement>('invite').value = LINK_BASE + sharing!.invite($<HTMLInputElement>('long').checked));
    $('long').addEventListener('change', showInvite);
    showInvite();
    update();
    $('send-form').hidden = true;
    $('send-result').hidden = false;
  } catch (e) {
    log('send-log', `error: ${(e as Error).message}`);
    button.disabled = false;
  } finally {
    button.textContent = 'Create invite';
  }
});

$('copy').addEventListener('click', async () => {
  await navigator.clipboard.writeText($<HTMLInputElement>('invite').value);
  $('copy').textContent = 'Copied';
  setTimeout(() => ($('copy').textContent = 'Copy'), 1500);
});

// --- receive ------------------------------------------------------------------------------

const inviteInput = $<HTMLInputElement>('invite-input');
if (location.hash.startsWith('#tolo1.')) {
  inviteInput.value = location.hash.slice(1);
  history.replaceState(null, '', location.pathname + location.search); // keep the token out of history
  $('receive-card').classList.add('focus');
}
const canPickFolder = 'showDirectoryPicker' in window;
$('save-note').textContent = canPickFolder
  ? 'You pick a folder; an interrupted download resumes where it stopped.'
  : 'This browser saves each file as a download, held in memory until it is complete. Use a Chromium browser or the CLI for large files.';

$('receive').addEventListener('click', async () => {
  const button = $<HTMLButtonElement>('receive');
  button.disabled = true;
  const progress = $<HTMLProgressElement>('progress');
  try {
    let target: Target = new DownloadTarget();
    if (canPickFolder) {
      const pickFolder = (window as unknown as { showDirectoryPicker(o: object): Promise<FileSystemDirectoryHandle> }).showDirectoryPicker;
      target = new FolderTarget(await pickFolder.call(window, { mode: 'readwrite', id: 'tolo' }));
    }
    $('recv-status').textContent = 'Connecting…';
    const list = $('recv-files');
    list.replaceChildren();
    const info = (f: FileProgress) =>
      f.state === 'there' ? 'already there' : f.state === 'done' ? `${size(f.size)} ✓` : f.state === 'waiting' ? size(f.size) : `${Math.floor((f.got * 100) / (f.size || 1))}%`;
    const node = await nodeReady;
    await receive(node, inviteInput.value, target, {
      onProgress: (p) => {
        if (list.children.length !== p.files.length) {
          list.replaceChildren(
            ...p.files.map((f) => {
              const row = fileRow(f.path, info(f));
              row.dataset.state = f.state;
              return row;
            })
          );
        } else if (p.changed !== undefined) {
          const row = list.children[p.changed] as HTMLElement;
          row.dataset.state = p.files[p.changed].state;
          row.querySelector('.info')!.textContent = info(p.files[p.changed]);
        }
        progress.hidden = false;
        progress.max = p.total || 1;
        progress.value = p.done;
        $('recv-status').textContent = p.file ? `${p.file} — ${size(p.done)} of ${size(p.total)}` : `Done: ${size(p.total)}.`;
      },
      onLooking: () => ($('recv-status').textContent = "Can't reach the sender yet; trying again…"),
      overwrite: (paths) => confirm(`These exist and differ from what's being sent. Overwrite them?\n\n${paths.join('\n')}`),
    });
    debug.received = true;
  } catch (e) {
    $('recv-status').textContent = `Error: ${(e as Error).message}`;
  } finally {
    button.disabled = false;
  }
});
