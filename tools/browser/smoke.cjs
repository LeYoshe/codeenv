const assert = require('node:assert/strict');
const fs = require('node:fs/promises');
const os = require('node:os');
const path = require('node:path');
const net = require('node:net');
const http = require('node:http');
const { spawn, execFileSync } = require('node:child_process');
const { chromium } = require('playwright');
const binary = process.env.CODEENV_BINARY || path.resolve(__dirname, '../../target/debug/codeenv');
const version = execFileSync(binary, ['--version'], { encoding: 'utf8' }).trim().split(' ').at(-1);
const protocol = Number(require('node:fs').readFileSync(path.resolve(__dirname, '../../src/ptyd.rs'), 'utf8').match(/pub const PROTOCOL: u32 = (\d+)/)[1]);
const quiet = require('./quiet.cjs');
const sleep = ms => new Promise(r => setTimeout(r, ms));
const children = [];
let browser, mock;
const sockets = new Set();
let root;
function start(args) {
  const child = spawn(binary, args, { stdio: ['ignore', 'pipe', 'pipe'] });
  child.log = '';
  child.stdout.on('data', b => child.log += b);
  child.stderr.on('data', b => child.log += b);
  children.push(child);
  return child;
}
async function stop(child) {
  if (child.exitCode !== null) return;
  child.kill('SIGTERM');
  await new Promise(resolve => child.once('exit', resolve));
}
async function ready(url, child) {
  for (let i = 0; i < 80; i++) {
    try { if ((await fetch(url + '/api/me')).ok) return; } catch {}
    if (child.exitCode !== null) throw new Error(child.log);
    await sleep(100);
  }
  throw new Error('Server not ready: ' + child.log);
}
function frame(kind, bytes) {
  const body = Buffer.from(bytes);
  const out = Buffer.alloc(body.length + 5);
  out.writeUInt32BE(body.length + 1);
  out[4] = kind;
  body.copy(out, 5);
  return out;
}
const json = obj => frame(1, JSON.stringify(obj));
(async () => {
  root = await fs.mkdtemp(path.join(os.tmpdir(), 'ce-review-'));
  const data = path.join(root, 'data');
  const files = path.join(root, 'files');
  await fs.mkdir(data); await fs.mkdir(files);
  await fs.writeFile(path.join(files, 'note.txt'), 'hello original\n');
  await fs.writeFile(path.join(files, 'slow.txt'), 'slow\n');
  await fs.writeFile(path.join(files, 'denied.txt'), 'denied\n');
  await fs.mkdir(path.join(files, 'folder'));
  await fs.writeFile(path.join(files, 'folder', 'child.txt'), 'child\n');
  const probe = net.createServer();
  await new Promise(r => probe.listen(0, '127.0.0.1', r));
  const port = probe.address().port;
  await new Promise(r => probe.close(r));
  const url = `http://127.0.0.1:${port}`;
  const config = path.join(root, 'config.toml');
  await fs.writeFile(config, `listen = "127.0.0.1:${port}"\nroot = ${JSON.stringify(files)}\ndata_dir = ${JSON.stringify(data)}\nshell = "/bin/bash"\n[auth]\nmode = "insecure"\nuser = "test@example.com"\n`);

  // A fake daemon deliberately splits a frame while keyboard input arrives.
  let keyboardFrames = 0;
  mock = net.createServer(socket => {
    sockets.add(socket); socket.on('close', () => sockets.delete(socket));
    let pending = Buffer.alloc(0);
    socket.on('data', chunk => {
      pending = Buffer.concat([pending, chunk]);
      while (pending.length >= 4 && pending.length >= pending.readUInt32BE() + 4) {
        const length = pending.readUInt32BE();
        const kind = pending[4];
        const payload = pending.subarray(5, length + 4);
        pending = pending.subarray(length + 4);
        if (kind === 2) { keyboardFrames++; continue; }
        const req = JSON.parse(payload);
        if (req.op === 'hello') socket.end(json({ ok: true, protocol, version }));
        if (req.op === 'list') socket.end(json({ ok: true, terminals: [{ id: 'test', owner: 'test@example.com', title: 'test', created: 0, cwd: files, command: 'bash', clients: 0, activity: 0, pid: 0 }] }));
        if (req.op === 'attach') {
          socket.write(json({ ok: true }));
          const out = frame(2, 'fragmented-output');
          socket.write(out.subarray(0, 2));
          setTimeout(() => { if (!socket.destroyed) socket.write(out.subarray(2)); }, 200);
        }
      }
    });
    socket.on('error', () => {});
  });
  await new Promise(r => mock.listen(path.join(data, 'ptyd.sock'), r));
  let server = start(['-c', config]);
  await ready(url, server);
  browser = await chromium.launch({ executablePath: process.env.CHROME_PATH, headless: true });
  const page = await quiet(browser);
  const errors = [];
  page.on('pageerror', e => errors.push(e.message));
  await page.goto(url);
  const output = await page.evaluate(async () => new Promise((resolve, reject) => {
    const ws = mux.channel('terminal', { id: 'test', cols: 80, rows: 24 });
    const deadline = setTimeout(() => reject(new Error('fragmented frame lost')), 5000);
    let timer;
    ws.onopen = () => { timer = setInterval(() => ws.send(new Uint8Array([97])), 10); };
    ws.onmessage = e => { clearInterval(timer); clearTimeout(deadline); ws.close(); resolve(new TextDecoder().decode(e.data)); };
  }));
  assert.equal(output, 'fragmented-output'); assert(keyboardFrames > 0);
  console.log('PASS terminal output remains intact during concurrent keyboard input');
  await page.close();
  await stop(server);
  for (const socket of sockets) socket.destroy();
  await new Promise(r => mock.close(r)); mock = null;

  const daemon = start(['ptyd', '--socket', path.join(data, 'ptyd.sock'), '--scrollback', '100']);
  for (let i = 0; i < 50; i++) {
    if (daemon.log.includes('listening on')) break;
    if (daemon.exitCode !== null) throw new Error(daemon.log);
    await sleep(100);
  }
  server = start(['-c', config]); await ready(url, server);
  const ui = await quiet(browser);
  ui.on('pageerror', e => errors.push(e.message));
  await ui.goto(url);
  assert.equal(await ui.locator('html').getAttribute('lang'), 'en');
  assert.equal(await ui.locator('#tab-new').getAttribute('title'), 'New session (Alt+Shift+T)');
  assert.equal(await ui.locator('#home-commands h2').textContent(), 'Commands');
  const missingTerminal = await ui.evaluate(async () => {
    const response = await fetch('/api/terminals/missing', { method: 'DELETE' });
    return { status: response.status, body: await response.json() };
  });
  assert.equal(missingTerminal.status, 404);
  assert.equal(missingTerminal.body.error, 'terminal not found');
  console.log('PASS English page language, labels, and API errors');
  await ui.route('**/api/me', async route => {
    const response = await route.fetch();
    await route.fulfill({ response, json: { ...await response.json(), name: 'production-development-machine-with-a-long-name' } });
  });
  await ui.setViewportSize({ width: 320, height: 700 });
  await ui.reload();
  await ui.locator('#toggle-sidebar').click();
  await ui.locator('#host-name', { hasText: 'production-development' }).waitFor();
  const headerFits = await ui.evaluate(() => {
    const name = document.querySelector('#host-name').getBoundingClientRect();
    const search = document.querySelector('#open-palette').getBoundingClientRect();
    return name.width > 0 && name.left >= 0 && search.right <= innerWidth && name.right <= search.left;
  });
  assert(headerFits, 'machine name must leave the controls of the sidebar header visible');
  await ui.unroute('**/api/me');
  await ui.setViewportSize({ width: 1280, height: 720 });
  await ui.reload();
  console.log('PASS long machine names fit beside mobile header controls');

  const touch = await quiet(browser, { hasTouch: true, viewport: { width: 390, height: 740 } });
  touch.on('pageerror', e => errors.push(e.message));
  await touch.route('**/api/me', async route => {
    const response = await route.fetch();
    await route.fulfill({ response, json: { ...await response.json(), port_host_template: 'p-{port}.example.test' } });
  });
  await touch.route('**/api/ports', route => route.fulfill({ json: [{ port: 8080, process: 'test' }] }));
  await touch.goto(url);
  await touch.locator('#toggle-sidebar').tap();
  const filesToggle = touch.locator('#panel-files .panel-toggle');
  await filesToggle.tap();
  assert.ok(await touch.locator('#panel-files .panel-body').isHidden(), 'collapsing Files hides the tree');
  await filesToggle.tap();
  await touch.locator('#ports-refresh').tap();
  await touch.locator('#port-list .port-num', { hasText: ':8080' }).waitFor();
  assert.ok(await touch.locator('#port-list [title="Copy link"]').first().isVisible(), 'port actions remain available on touch screens');
  await touch.locator('.node.file .name', { hasText: /^note.txt$/ }).tap();
  await touch.locator('.cm-content').fill('touch edit');
  for (const selector of ['.es-save', '.es-revert']) {
    const box = await touch.locator(selector).boundingBox();
    assert.ok(box.height >= 38 && box.x + box.width <= 390, selector + ' fits the touch viewport');
  }
  touch.once('dialog', dialog => dialog.accept());
  await touch.locator('.es-revert').tap();
  await touch.locator('.cm-line', { hasText: 'hello original' }).waitFor();
  await touch.locator('.tab.active').evaluate(tab => {
    const dataTransfer = new DataTransfer();
    dataTransfer.setData('text/x-codeenv-tab', 'closed-tab');
    tab.dispatchEvent(new DragEvent('drop', { dataTransfer, bubbles: true }));
  });
  await touch.locator('.tab.active .t-menu').tap();
  await touch.locator('#ctxmenu').waitFor();
  await touch.close();
  console.log('PASS touch sidebar, port actions and tab menu');

  await ui.locator('.node.file .name', { hasText: /^note.txt$/ }).click();
  await ui.locator('.cm-content').fill('hello edited\n');
  await ui.getByRole('button', { name: /^Save/ }).click();
  await ui.getByText('Saved', { exact: true }).waitFor();
  assert.equal(await fs.readFile(path.join(files, 'note.txt'), 'utf8'), 'hello edited\n');
  console.log('PASS browser editor saves files');

  const wheel = await ui.locator('#tabs').evaluate(tabs => {
    const tab = tabs.querySelector('.tab');
    const copies = Array.from({ length: 16 }, () => tab.cloneNode(true));
    tabs.append(...copies);
    tabs.scrollLeft = 0;
    const scroll = options => tabs.dispatchEvent(new WheelEvent('wheel', { cancelable: true, deltaY: 1, ...options }));
    const zoomAllowed = scroll({ ctrlKey: true });
    const afterZoom = tabs.scrollLeft;
    scroll({ deltaMode: WheelEvent.DOM_DELTA_LINE });
    const afterLine = tabs.scrollLeft;
    scroll({ deltaMode: WheelEvent.DOM_DELTA_PAGE });
    const afterPage = tabs.scrollLeft;
    copies.forEach(copy => copy.remove());
    return { zoomAllowed, afterZoom, afterLine, afterPage };
  });
  assert.ok(wheel.zoomAllowed && wheel.afterZoom === 0, 'Ctrl+wheel remains available for zoom');
  assert.ok(wheel.afterLine > 1 && wheel.afterPage > wheel.afterLine + 1, 'wheel units scroll the tab strip');

  const revert = ui.getByRole('button', { name: 'Revert', exact: true });
  assert.equal(await revert.count(), 0);
  // Use the editor's select-all command so the trailing blank line is replaced too.
  await ui.locator('.cm-content').press('ControlOrMeta+a');
  await ui.keyboard.insertText('keep this draft');
  ui.once('dialog', dialog => dialog.dismiss());
  await revert.click();
  assert.equal(await ui.locator('.cm-content').innerText(), 'keep this draft');
  await ui.route('**/api/fs/file?path=*note.txt', route => route.fulfill({
    status: 500, json: { error: 'Revert unavailable' },
  }), { times: 1 });
  ui.once('dialog', dialog => dialog.accept());
  await revert.click();
  await ui.getByText('Revert unavailable', { exact: true }).first().waitFor({ timeout: 3000 });
  assert.equal(await ui.locator('.cm-content').count(), 1, 'a failed revert keeps the editor open');
  assert.equal(await ui.locator('.cm-content').innerText(), 'keep this draft');
  ui.once('dialog', dialog => dialog.accept());
  await revert.click();
  await ui.locator('.cm-line', { hasText: 'hello edited' }).waitFor();
  assert.equal(await revert.count(), 0);
  await ui.locator('.cm-content').press('End');
  await ui.keyboard.type('x');
  await revert.waitFor();
  await ui.keyboard.press('Control+z');
  await revert.waitFor({ state: 'detached', timeout: 3000 });

  await ui.locator('.cm-content').fill('before reload');
  const pendingRead = new Promise(resolve => ui.route('**/api/fs/file?path=*note.txt', resolve, { times: 1 }));
  ui.once('dialog', dialog => dialog.accept());
  await revert.click();
  const read = await pendingRead;
  await ui.locator('.cm-content').fill('typed while reloading');
  const duringReload = await ui.locator('.cm-content').innerText();
  assert.ok(duringReload.includes('typed while reloading'));
  await read.continue();
  await ui.getByText('Reload cancelled: file edited').waitFor();
  assert.equal(await ui.locator('.cm-content').innerText(), duringReload);
  ui.once('dialog', dialog => dialog.accept());
  await revert.click();
  await revert.waitFor({ state: 'detached' });
  console.log('PASS Revert, failed reads, undo and edits during reload');

  await ui.route('**/api/fs/file?path=*slow.txt', async route => { await sleep(350); await route.continue(); });
  await ui.locator('.node.file .name', { hasText: /^slow.txt$/ }).click();
  await ui.locator('.tab.active .t-close').click();
  await sleep(600);
  assert.equal(await ui.locator('.cm-editor').count(), 1);
  console.log('PASS closing an editor during loading leaves no extra editor');

  const term = await ui.evaluate(async () => {
    const res = await fetch('/api/terminals', { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ title: 'Smoke' }) });
    if (!res.ok) throw new Error(await res.text());
    return res.json();
  });
  await ui.reload();
  await ui.locator('#term-list .title', { hasText: /^Smoke$/ }).click();
  await ui.locator('.tab.active:not(.connecting)').waitFor();
  await ui.locator('.view.active .xterm-helper-textarea').focus();
  await ui.keyboard.type("printf 'CODEENV_SMOKE\\n'");
  await ui.locator('.view.active .xterm-helper-textarea').press('Enter');
  await ui.evaluate(async id => new Promise((resolve, reject) => {
    const ws = mux.channel('terminal', { id, cols: 80, rows: 24 });
    let output = '';
    const timeout = setTimeout(() => { ws.close(); reject(new Error('snapshot missing expected output')); }, 5000);
    ws.onmessage = e => {
      if (typeof e.data !== 'string') output += new TextDecoder().decode(e.data);
      if (output.includes('CODEENV_SMOKE')) { clearTimeout(timeout); ws.close(); resolve(); }
    };
  }), term.id);
  await stop(server);
  server = start(['-c', config]); await ready(url, server);
  await ui.reload();
  await ui.locator('.tab.active:not(.connecting)').waitFor();
  await ui.evaluate(async id => new Promise((resolve, reject) => {
    const ws = mux.channel('terminal', { id, cols: 80, rows: 24 });
    let output = '';
    const timeout = setTimeout(() => { ws.close(); reject(new Error('snapshot missing expected output')); }, 5000);
    ws.onmessage = e => {
      if (typeof e.data !== 'string') output += new TextDecoder().decode(e.data);
      if (output.includes('CODEENV_SMOKE')) { clearTimeout(timeout); ws.close(); resolve(); }
    };
  }), term.id);
  console.log('PASS shell and screen survive a web-server restart');

  // Replacing ptyd ends its streams, but the terminal's tab and shell survive.
  const upgraded = start(['ptyd-upgrade', '--socket', path.join(data, 'ptyd.sock')]);
  await new Promise((resolve, reject) => upgraded.once('exit', code => code === 0 ? resolve() : reject(new Error(upgraded.log))));
  await sleep(1500);
  assert.equal(await ui.locator('.tab.active .t-title').textContent(), 'Smoke');
  await ui.locator('.tab.active:not(.connecting)').waitFor();
  await ui.locator('.view.active .xterm-helper-textarea').focus();
  await ui.keyboard.type("printf '%s%s\\n' AFTER_ UPGRADE");
  await ui.locator('.view.active .xterm-helper-textarea').press('Enter');
  await ui.evaluate(async id => new Promise((resolve, reject) => {
    const channel = mux.channel('terminal', { id });
    let output = '';
    const timeout = setTimeout(() => { channel.close(); reject(new Error('shell did not answer after upgrade')); }, 5000);
    channel.onmessage = event => {
      if (typeof event.data !== 'string') output += new TextDecoder().decode(event.data);
      if (output.includes('AFTER_UPGRADE')) { clearTimeout(timeout); channel.close(); resolve(); }
    };
  }), term.id);
  console.log('PASS terminal tab reconnects after a daemon upgrade');
  await require('./layout-check.cjs')(browser, url);


  const checks = await ui.evaluate(async () => {
    const send = async (method, route, body) => {
      const r = await fetch(route, { method, headers: { 'content-type': 'application/json' }, body: body === undefined ? undefined : JSON.stringify(body) });
      return { status: r.status, text: await r.text() };
    };
    const read = await send('GET', '/api/fs/file?path=note.txt');
    const file = JSON.parse(read.text);
    const saved = await send('PUT', '/api/fs/file', { path: 'note.txt', content: 'new content', version: file.version });
    const conflict = await send('PUT', '/api/fs/file', { path: 'note.txt', content: 'stale', version: file.version });
    const search = await send('GET', '/api/search/text?dir=&q=content');
    const upload = await fetch('/api/fs/upload?dir=&path=uploaded.txt&id=smoke&done=true', { method: 'PUT', body: 'upload body' });
    const download = await send('GET', '/api/fs/download?path=uploaded.txt');
    return { saved, conflict, search, upload: upload.status, download };
  });
  assert.equal(checks.saved.status, 200); assert.equal(checks.conflict.status, 409);
  assert(checks.search.text.includes('"done":true')); assert(checks.search.text.includes('note.txt'));
  assert.equal(checks.upload, 200); assert.equal(checks.download.text, 'upload body');
  const hostStatus = await new Promise((resolve, reject) => {
    http.get(url + '/api/me', { headers: { Host: '127.example.com' } }, res => { res.resume(); resolve(res.statusCode); }).on('error', reject);
  });
  assert.equal(hostStatus, 421);
  await ui.evaluate(async id => fetch(`/api/terminals/${id}`, { method: 'DELETE' }), term.id);
  console.log('PASS conflicts, search, upload/download and Host rejection');
  await ui.route('**/api/fs/file?path=*denied.txt', route => route.fulfill({ status: 403, contentType: 'application/json', body: JSON.stringify({ error: 'read-only file' }) }));
  await ui.locator('.node.file .name', { hasText: /^denied.txt$/ }).click();
  await ui.getByText('read-only file', { exact: true }).waitFor();
  console.log('PASS file permission errors are not reported as expired sessions');

  await ui.locator('.node.dir .name', { hasText: /^folder$/ }).click();
  await ui.locator('.node.file .name', { hasText: /^child.txt$/ }).waitFor();
  await ui.locator('.node.dir .name', { hasText: /^folder$/ }).click({ button: 'right' });
  await ui.getByRole('menuitem', { name: /Rename/ }).click();
  await ui.locator('.rename-input').fill('renamed');
  await ui.locator('.rename-input').press('Enter');
  await ui.locator('.node.dir .name', { hasText: /^renamed$/ }).waitFor();
  await ui.locator('.node.file .name', { hasText: /^child.txt$/ }).waitFor();
  console.log('PASS renaming an expanded directory keeps its contents visible');

  // The tree is drawn again when the server reports the rename. If that happens
  // during the drag, the dragged row is replaced and the drag ends without a
  // drop: drag again until the file has moved.
  const dialogs = [];
  const acceptMove = dialog => { dialogs.push(dialog.message()); dialog.accept(); };
  ui.on('dialog', acceptMove);
  const movedOut = () => [...document.querySelectorAll('.node.file')].some(row =>
    row.dataset.path.endsWith('/child.txt') && !row.dataset.path.endsWith('/renamed/child.txt') || row.dataset.path === 'child.txt');
  for (let attempt = 0; ; attempt++) {
    await ui.locator('.node.file', { hasText: 'child.txt' }).dragTo(ui.locator('#fs-root'));
    try {
      await ui.waitForFunction(movedOut, null, { timeout: 5000 });
      break;
    } catch (error) {
      if (attempt === 4) {
        const seen = await ui.evaluate(() => {
          const root = document.querySelector('#fs-root').getBoundingClientRect();
          const at = document.elementFromPoint(root.x + root.width / 2, root.y + root.height / 2);
          return { paths: [...document.querySelectorAll('.node')].map(row => row.dataset.path), root: [root.x, root.y, root.width, root.height], at: at?.outerHTML.slice(0, 200), toasts: [...document.querySelectorAll('.toast')].map(toast => toast.textContent), viewport: [innerWidth, innerHeight] };
        });
        console.log('drop diagnostics', JSON.stringify({ ...seen, dialogs }));
        throw error;
      }
    }
  }
  ui.off('dialog', acceptMove);
  assert.equal(await fs.readFile(path.join(files, 'child.txt'), 'utf8'), 'child\n');
  console.log('PASS dropping a nested file on the root moves it out of its folder');

  await ui.locator('#panel-search .panel-toggle').click();
  await ui.locator('#search-input').fill('content');
  await ui.waitForFunction(() => document.querySelector('#search-summary').textContent.includes('1 result'));
  await ui.route('**/api/search/text?**', route => route.fulfill({ status: 200, contentType: 'application/x-ndjson', body: '' }));
  await ui.locator('#search-input').fill('interrupted');
  await ui.getByText('Search interrupted. Try again.', { exact: true }).waitFor();
  console.log('PASS content search and interrupted-stream error in the UI');
  assert.deepEqual(errors, []);
  console.log('PASS no browser JavaScript errors');
})().catch(e => { console.error(e); process.exitCode = 1; }).finally(async () => {
  if (browser) await browser.close();
  for (const child of children.reverse()) await stop(child);
  for (const socket of sockets) socket.destroy();
  if (mock) await new Promise(r => mock.close(r));
  // Only the temporary directory created by this script is removed.
  if (root) await fs.rm(root, { recursive: true, force: true });
});
