import './style.css';
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { getCurrentWebview } from '@tauri-apps/api/webview';
import { open } from '@tauri-apps/plugin-dialog';

const $ = (id) => document.getElementById(id);
const items = new Map();
const logs = [];
let conversionPaths = [];
let running = false;
let stopping = false;
let busy = false;

function writeLog(message) {
  const stamp = new Date().toLocaleTimeString('zh-CN', { hour12: false });
  logs.unshift(`[${stamp}] ${message}`);
  if (logs.length > 200) logs.pop();
  $('latest-log').textContent = logs[0];
  $('log-count').textContent = String(logs.length);
  $('log-list').replaceChildren(...logs.map((line) => {
    const div = document.createElement('div');
    div.textContent = line;
    return div;
  }));
}

function formatSize(bytes) {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / 1024 / 1024).toFixed(1)} MB`;
}

function updateControls() {
  const selected = [...items.values()].filter((item) => item.selected).length;
  const pending = [...items.values()].filter((item) => item.status === 'pending').length;
  $('item-count').textContent = `未处理 ${pending}/${items.size} 项`;
  $('remove-selected').disabled = running || busy || selected === 0;
  $('clear').disabled = running || busy || items.size === 0;
  $('add-files').disabled = running || busy;
  $('add-folder').disabled = running || busy;
  $('write-lyrics').disabled = running || busy;
  $('delete-ncm').disabled = running || busy;
  $('delete-lrc').disabled = running || busy;
  $('convert').disabled = busy || (!running && pending === 0) || stopping;
  $('convert').classList.toggle('stop', running);
  $('convert-label').textContent = running ? (stopping ? '正在停止…' : '停止转换') : '开始转换';
  $('convert-icon').textContent = running ? '■' : '▶';
  $('state-label').textContent = running ? (stopping ? '正在停止' : '转换中') : '就绪';
  $('state-dot').style.background = running ? '#3478ef' : '#17b98a';
  const all = items.size > 0 && selected === items.size;
  $('select-all').checked = all;
  $('select-all').indeterminate = selected > 0 && !all;
  $('select-all').disabled = running || busy || items.size === 0;
  $('empty').hidden = items.size > 0;
}

function updateProgress() {
  const values = conversionPaths.map((path) => items.get(path)).filter(Boolean);
  const completed = values.filter((item) => ['done', 'failed', 'cancelled'].includes(item.status)).length;
  const percent = values.length ? Math.round(completed / values.length * 100) : 0;
  $('progress-label').textContent = `${percent}%`;
  $('progress-fill').style.width = `${percent}%`;
}

function renderList() {
  document.querySelectorAll('.file-row').forEach((row) => row.remove());
  const fragment = document.createDocumentFragment();
  for (const item of items.values()) {
    const row = document.createElement('div');
    row.className = 'file-row';
    row.dataset.path = item.path;
    const check = document.createElement('input');
    check.type = 'checkbox';
    check.checked = item.selected;
    check.disabled = running;
    check.setAttribute('aria-label', `选中 ${item.name}`);
    check.addEventListener('change', () => { item.selected = check.checked; updateControls(); });
    const icon = document.createElement('span');
    icon.className = 'music-icon';
    icon.textContent = '♫';
    const main = document.createElement('div');
    main.className = 'file-main';
    const name = document.createElement('div');
    name.className = 'file-name';
    name.textContent = item.name;
    name.title = item.name;
    const path = document.createElement('div');
    path.className = 'file-path';
    path.textContent = item.path;
    path.title = item.path;
    main.append(name, path);
    const size = document.createElement('span');
    size.className = 'file-size';
    size.textContent = formatSize(item.size);
    const status = document.createElement('span');
    status.className = `status ${item.status}`;
    status.textContent = ({ pending: '未处理', running: '转换中', done: '已完成', failed: '失败', cancelled: '已停止' })[item.status];
    row.append(check, icon, main, size, status);
    fragment.append(row);
  }
  $('file-list').append(fragment);
  updateControls();
  updateProgress();
}

async function addPaths(paths) {
  if (running || busy || !paths?.length) return;
  busy = true;
  updateControls();
  try {
    const result = await invoke('scan_paths', { paths });
    let added = 0;
    for (const entry of result.files) {
      if (!items.has(entry.path)) {
        items.set(entry.path, { ...entry, status: 'pending', selected: false });
        added++;
      }
    }
    if (added) conversionPaths = [];
    renderList();
    writeLog(`已添加 ${added} 个 NCM 文件`);
    for (const warning of result.warnings) writeLog(warning);
  } catch (error) {
    writeLog(`添加失败：${error}`);
  } finally {
    busy = false;
    updateControls();
  }
}

async function chooseFiles() {
  try {
    const paths = await open({ multiple: true, filters: [{ name: 'NCM 文件', extensions: ['ncm'] }] });
    await addPaths(Array.isArray(paths) ? paths : paths ? [paths] : []);
  } catch (error) { writeLog(`选择文件失败：${error}`); }
}

async function chooseFolder() {
  try {
    const paths = await open({ directory: true, multiple: true });
    await addPaths(Array.isArray(paths) ? paths : paths ? [paths] : []);
  } catch (error) { writeLog(`选择文件夹失败：${error}`); }
}

async function toggleConversion() {
  if (running) {
    if (stopping) return;
    try {
      await invoke('stop_conversion');
      stopping = true;
      writeLog('已请求停止；正在处理的文件会完成');
      updateControls();
    } catch (error) { writeLog(`停止失败：${error}`); }
    return;
  }
  const paths = [...items].filter(([, item]) => item.status === 'pending').map(([path]) => path);
  if (!paths.length) return;
  conversionPaths = paths;
  running = true;
  stopping = false;
  renderList();
  try {
    await invoke('start_conversion', {
      paths,
      writeLyrics: $('write-lyrics').checked,
      deleteNcm: $('delete-ncm').checked,
      deleteLrc: $('delete-lrc').checked,
    });
  } catch (error) {
    running = false;
    writeLog(`无法开始转换：${error}`);
    renderList();
  }
}

function handleConversion(event) {
  const data = event.payload;
  if (data.kind === 'finished') {
    running = false;
    stopping = false;
    if (data.cancelled) {
      for (const path of conversionPaths) {
        const item = items.get(path);
        if (item?.status === 'pending') item.status = 'cancelled';
      }
    }
    writeLog(data.message);
    renderList();
    return;
  }
  const item = items.get(data.path);
  if (item) {
    item.status = data.kind;
    const row = [...document.querySelectorAll('.file-row')].find((el) => el.dataset.path === data.path);
    if (row) {
      const status = row.querySelector('.status');
      status.className = `status ${data.kind}`;
      status.textContent = ({ pending: '未处理', running: '转换中', done: '已完成', failed: '失败', cancelled: '已停止' })[data.kind];
    }
  }
  if (data.message) writeLog(data.message);
  updateControls();
  updateProgress();
}

$('add-files').addEventListener('click', chooseFiles);
$('add-folder').addEventListener('click', chooseFolder);
$('remove-selected').addEventListener('click', () => {
  for (const [path, item] of items) if (item.selected) items.delete(path);
  renderList();
});
$('clear').addEventListener('click', () => { items.clear(); renderList(); writeLog('已清空列表'); });
$('select-all').addEventListener('change', (event) => {
  for (const item of items.values()) item.selected = event.target.checked;
  renderList();
});
$('convert').addEventListener('click', toggleConversion);
$('log-toggle').addEventListener('click', () => {
  const expanded = $('log-toggle').getAttribute('aria-expanded') !== 'true';
  $('log-toggle').setAttribute('aria-expanded', String(expanded));
  $('log-list').hidden = !expanded;
});

await listen('conversion-event', handleConversion);
await getCurrentWebview().onDragDropEvent((event) => {
  const { type, paths } = event.payload;
  $('drop-overlay').hidden = type !== 'enter' && type !== 'over';
  if (type === 'drop') addPaths(paths);
});
updateControls();
