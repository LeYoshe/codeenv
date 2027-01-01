// Drives the real page with a stand-in ACP agent (tests/support/acp_agent.py):
// no terminal, a permission to give, the cost line. No account or network.
const fs = require('node:fs/promises');
const os = require('node:os');
const path = require('node:path');
const net = require('node:net');
const { spawn } = require('node:child_process');
const playwright = require('playwright');
// BROWSER=webkit checks the layout with Safari's engine.
const engine = playwright[process.env.BROWSER || 'chromium'];
const assert = require('node:assert/strict');
const quiet = require('./quiet.cjs');

const repository = path.resolve(__dirname, '../..');
const binary = process.env.CODEENV_BINARY || path.join(repository, 'target/debug/codeenv');

// A command is started from the + of the tabs, which asks which one.
async function startCommand(page, name) {
  await page.locator('#tab-new').click();
  await page.locator('#choose-dialog .cmd-card', { hasText: name }).click();
}
const pause = ms => new Promise(resolve => setTimeout(resolve, ms));
const processes = [];
let browser, temporary;

function start(args) {
  const child = spawn(binary, args, { cwd: repository, stdio: ['ignore', 'pipe', 'pipe'] });
  child.log = '';
  child.stdout.on('data', data => child.log += data);
  child.stderr.on('data', data => child.log += data);
  processes.push(child);
  return child;
}
async function waitFor(check, child, what) {
  for (let attempt = 0; attempt < 100; attempt++) {
    if (child.exitCode !== null) throw new Error(child.log);
    try { if (await check()) return; } catch {}
    await pause(100);
  }
  throw new Error(`${what} did not start: ${child.log}`);
}

(async () => {
  temporary = await fs.mkdtemp(path.join(os.tmpdir(), 'codeenv-acp-'));
  const workspace = path.join(temporary, 'workspace');
  const data = path.join(temporary, 'data');
  await fs.mkdir(workspace); await fs.mkdir(data);
  await fs.mkdir(path.join(workspace, 'sub')); await fs.mkdir(path.join(workspace, 'pinned'));
  const probe = net.createServer();
  await new Promise(resolve => probe.listen(0, '127.0.0.1', resolve));
  const port = probe.address().port;
  await new Promise(resolve => probe.close(resolve));
  const url = `http://127.0.0.1:${port}`;
  const agent = path.join(repository, 'tests/support/acp_agent.py');
  const config = path.join(temporary, 'config.toml');
  await fs.writeFile(config, `listen = "127.0.0.1:${port}"\nroot = ${JSON.stringify(workspace)}\ndata_dir = ${JSON.stringify(data)}\nshell = "/bin/sh"\n[auth]\nmode = "insecure"\nuser = "test@example.com"\n[[buttons]]\nname = "Fake agent"\nmode = "acp"\ndescription = "Answers and asks for permission"\ncommand = ${JSON.stringify('ACP_LOGIN_PAUSE=2 python3 ' + agent)}\n[[buttons]]\nname = "Pinned agent"\nmode = "acp"\nanywhere = false\ncwd = ${JSON.stringify(path.join(workspace, 'pinned'))}\ncommand = ${JSON.stringify('python3 ' + agent)}\n[[buttons]]\nname = "No key agent"\nmode = "acp"\ncommand = ${JSON.stringify('ACP_NEED_LOGIN=1 python3 ' + agent)}\n[[buttons]]\nname = "Fixed agent"\nmode = "acp"\nacp_mode = "bypassPermissions"\ncommand = ${JSON.stringify('python3 ' + agent)}\n[[buttons]]\nname = "Plain terminal"\ncommand = "/bin/sh"\n`);
  const daemon = start(['ptyd', '--socket', path.join(data, 'ptyd.sock'), '--scrollback', '100']);
  await waitFor(() => daemon.log.includes('listening on'), daemon, 'The daemon');
  const server = start(['-c', config]);
  await waitFor(async () => (await fetch(url + '/api/me')).ok, server, 'The server');

  // SCROLLBARS=1 keeps the scrollbars that some systems always show.
  browser = await engine.launch({ executablePath: process.env.BROWSER ? undefined : process.env.CHROME_PATH, headless: true, ignoreDefaultArgs: process.env.SCROLLBARS ? ['--hide-scrollbars'] : undefined });
  await require('./acp-ui.cjs')(browser, url);
  const page = await quiet(browser, { viewport: { width: 1280, height: 800 } });
  // Counts the WebSockets the page opens: it must keep one.
  await page.context().addInitScript(() => {
    const Native = window.WebSocket;
    window.__sockets = 0;
    window.WebSocket = class extends Native { constructor(...args) { super(...args); window.__sockets++; } };
  });
  const errors = [];
  page.on('pageerror', error => errors.push(error.message));
  // Ending a session closes its WebSocket, which Safari reports in the console.
  page.on('console', message => { if (message.type() === 'error' && !message.text().startsWith('WebSocket connection to')) errors.push(message.text()); });
  await page.goto(url);

  // The first visit starts a tour that can be skipped; the help button starts it again.
  const first = await browser.newPage({ viewport: { width: 1280, height: 800 } });
  await first.goto(url);
  await first.locator('#tour .tour-card').waitFor();
  assert.equal(await first.locator('.tour-title').textContent(), 'New session');
  assert.ok(await first.locator('.tour-card').getAttribute('data-side'), 'the bubble points at the part');
  await first.screenshot({ path: path.join(temporary, 'tour.png') });
  await first.keyboard.press('ArrowRight');
  assert.equal(await first.locator('.tour-title').textContent(), 'Files');
  await first.screenshot({ path: path.join(temporary, 'tour-files.png') });
  await first.keyboard.press('Escape');
  await first.locator('#tour').waitFor({ state: 'detached' });
  await first.reload();
  await first.locator('#tab-new').waitFor();
  assert.equal(await first.locator('#tour').count(), 0, 'skipped once, not shown again');
  await first.locator('#help-btn').click();
  await first.locator('#tour .tour-card').waitFor();
  for (let step = 0; step < 6; step++) await first.locator('.tour-card .primary-btn', { hasText: 'Next' }).click();
  await first.locator('.tour-card .primary-btn', { hasText: 'Done' }).click();
  await first.locator('#tour').waitFor({ state: 'detached' });
  await first.close();
  // With nothing open, the screen says what can be started and where things are.
  await page.locator('#empty:not([hidden]) .cmd-card', { hasText: 'Fake agent' }).waitFor();
  assert.match(await page.locator('#home-command-list').textContent(), /Answers and asks for permission/, 'a command shows its description');
  assert.equal(await page.locator('#home-command-list .cmd-card').count(), 5, 'the commands of the configuration, nothing else');
  assert.doesNotMatch(await page.locator('#home-command-list').textContent(), /python3/, 'the command line is not shown');
  assert.match(await page.locator('#home-command-list .cmd-card', { hasText: 'Fixed agent' }).textContent(), /conversation with a coding agent/i, 'a card without a description says what it opens');
  assert.equal(await page.locator('#home-command-list .cmd-card.add').count(), 0, 'no card to add a command');
  await page.locator('.home-card h2', { hasText: 'Commands' }).waitFor();
  assert.equal(await page.locator('#home-map').count(), 0, 'no drawing: the tour explains the page');
  await page.screenshot({ path: path.join(temporary, 'home.png') });
  // "New" asks which command to start.
  await page.locator('#tab-new').click();
  await page.locator('#choose-dialog[open] .cmd-card', { hasText: 'Pinned agent' }).waitFor();
  assert.equal(await page.locator('#choose-list .cmd-card').count(), 5, 'the same commands');
  await page.screenshot({ path: path.join(temporary, 'choose.png') });
  await page.keyboard.press('Escape');
  await page.locator('#choose-dialog[open]').waitFor({ state: 'detached' });
  // Commands are configuration: the page does not add or edit them.
  assert.equal(await page.locator('#choose-list .add').count(), 0, 'no button to add a command');
  assert.equal(await page.locator('#button-dialog').count(), 0);
  // A command that does not run anywhere stays out of the folders' menu, and
  // the server holds it to its folder.
  await page.locator('.node.dir .name', { hasText: /^sub$/ }).click({ button: 'right' });
  await page.locator('#ctxmenu button', { hasText: 'Fake agent' }).waitFor();
  assert.equal(await page.locator('#ctxmenu button', { hasText: 'Pinned agent' }).count(), 0, 'not offered in a folder');
  assert.equal(await page.locator('#ctxmenu button', { hasText: 'Open terminal here' }).count(), 0, 'the commands replace it');
  await page.keyboard.press('Escape');
  const asked = await page.evaluate(async () => {
    const me = await (await fetch('/api/me')).json();
    const button = me.global_buttons.find(b => b.name === 'Pinned agent');
    const response = await fetch('/api/terminals', { method: 'POST', headers: { 'content-type': 'application/json', origin: location.origin }, body: JSON.stringify({ button: button.id, cwd: 'sub', title: 'pinned' }) });
    const terminal = await response.json();
    await fetch('/api/terminals/' + terminal.id, { method: 'DELETE' });
    return terminal.cwd;
  });
  assert.match(asked, /\/pinned$/, 'the folder asked for is ignored');

  // The command opens as a conversation. There is no terminal and no switch.
  await startCommand(page, 'Fake agent');
  await page.locator('#session-form input[name=label]').fill('Agent');
  await page.locator('#session-form .primary-btn').click();
  await page.locator('.chat-acp').waitFor();
  assert.equal(await page.locator('.xterm-screen').count(), 0, 'an ACP session has no terminal');
  assert.equal(await page.locator('.view-modes').count(), 0, 'and no terminal/chat switch');
  await page.locator('.chat-status', { hasText: /^Ready/ }).waitFor();

  // Nothing hides in the box of a fresh conversation, with scrollbars that stay visible.
  const fresh = await page.locator('.chat-input').evaluate(node => ({ h: node.clientHeight, sh: node.scrollHeight, w: node.clientWidth, sw: node.scrollWidth, ov: getComputedStyle(node).overflow }));
  console.log('fresh composer', JSON.stringify(fresh));
  await page.screenshot({ path: path.join(temporary, 'fresh.png') });
  assert.ok(fresh.sh <= fresh.h + 1 && fresh.sw <= fresh.w + 1, 'the empty box shows no scrollbar');
  // The model and the effort the agent offers are lists in the header.
  const model = page.locator('.view.active .chat-session-option[aria-label="Model"]');
  await model.waitFor();
  assert.equal(await page.locator('.view.active .chat-session-option').count(), 2, 'the model and the effort');
  assert.equal(await model.inputValue(), 'fast');
  await model.selectOption({ label: 'Deep' });
  await page.waitForTimeout(600);
  assert.equal(await model.inputValue(), 'deep', 'the choice is kept once the agent has answered');
  await page.locator('.view.active .chat-session-option[aria-label="Effort"]').selectOption('high');
  await page.waitForTimeout(600);
  assert.equal(await page.locator('.view.active .chat-session-option[aria-label="Effort"]').inputValue(), 'high');
  // The folder the agent was started in is shown, discreetly.
  const folder = page.locator('.view.active .chat-cwd');
  await folder.waitFor();
  assert.match(await folder.textContent(), /^…\/workspace(\/sub)?$|\/workspace(\/sub)?$/, 'the end of the folder of the session');
  assert.match(await folder.getAttribute('title'), /started in .*\/workspace/);
  // The tab says which command started the session, under its name.
  assert.equal(await page.locator('.tab.active .t-sub').textContent(), 'Fake agent');
  // Renaming a tab stays open past the periodic refresh of the lists.
  await page.locator('.tab.active .t-title').dblclick();
  const field = page.locator('.tab.active .t-title input');
  await field.waitFor();
  await page.waitForTimeout(5000);
  assert.equal(await field.count(), 1, 'the field is still there after the lists refreshed');
  await field.fill('Renamed');
  await field.press('Enter');
  await page.locator('.tab.active .t-title', { hasText: 'Renamed' }).waitFor();
  await page.locator('#term-list li .title', { hasText: 'Renamed' }).waitFor();
  // The lists are refreshed every few seconds, but drawn again only when they
  // changed: a button of the list must not be replaced under the pointer.
  await page.evaluate(() => document.querySelector('#term-list li').setAttribute('data-kept', '1'));
  await page.waitForTimeout(9000);
  assert.equal(await page.locator('#term-list li[data-kept]').count(), 1, 'an unchanged list is not drawn again');
  // The menu of a session has no "new session in this folder".
  await page.locator('.tab.active').click({ button: 'right' });
  await page.locator('#ctxmenu button', { hasText: 'Rename' }).waitFor();
  assert.equal(await page.locator('#ctxmenu button', { hasText: 'New session' }).count(), 0);
  await page.keyboard.press('Escape');
  await page.locator('.chat-input').fill('hello from the browser');
  await page.keyboard.press('Enter');
  await page.locator('.chat-menu .menu-title', { hasText: 'Allow Bash?' }).waitFor();
  await page.locator('.chat-menu', { hasText: 'echo hi' }).waitFor();
  // The pending permission keeps the turn open while the agent handles settings.
  const effort = page.locator('.view.active .chat-session-option[aria-label="Effort"]');
  assert.ok(await model.isEnabled() && await effort.isEnabled());
  await model.selectOption('broken');
  await page.locator('.chat-status', { hasText: 'The model is not available' }).waitFor();
  assert.equal(await model.inputValue(), 'deep', 'a rejected model is never shown as active');
  await effort.selectOption('low');
  await page.waitForFunction(() => document.querySelector('.view.active select[aria-label="Effort"]').value === 'low');
  await page.screenshot({ path: path.join(temporary, 'permission.png') });
  await page.locator('.chat-menu button', { hasText: 'Yes' }).click();
  await page.locator('.chat-feed', { hasText: 'Permission: allow' }).waitFor();
  await page.locator('.chat-feed', { hasText: 'You said: hello from the browser' }).waitFor();
  await page.locator('.chat-status', { hasText: /^Ready/ }).waitFor();
  await page.locator('.chat-status', { hasText: 'Ready · Deep' }).waitFor();
  const usage = await page.locator('.chat-usage').textContent();
  assert.match(usage, /context 12k \/ 1\.0M/);
  assert.match(usage, /\$0\.01/);
  assert.match(usage, /last ↑54k ↓116/, 'what the last answer used');
  await page.screenshot({ path: path.join(temporary, 'answer.png') });
  // On a phone the header is the folder and a button; the settings open below
  // it, inside the screen, and nothing scrolls sideways.
  await page.setViewportSize({ width: 360, height: 740 });
  const sideways = () => page.evaluate(() => {
    const badge = document.querySelector('.view.active .chat-badge');
    const right = [...document.querySelectorAll('.view.active .chat-controls > *')].map(node => node.getBoundingClientRect().right);
    return { badge: badge.scrollWidth - badge.clientWidth, page: document.documentElement.scrollWidth - innerWidth, outside: Math.max(0, ...right) - innerWidth };
  });
  assert.equal(await page.locator('.view.active .chat-controls').isVisible(), false, 'the settings are folded on a phone');
  await page.locator('.view.active .chat-settings').click();
  await page.locator('.view.active .chat-controls').waitFor();
  await page.screenshot({ path: path.join(temporary, 'phone-settings.png') });
  const narrow = await sideways();
  assert.ok(narrow.badge <= 0 && narrow.page <= 0 && narrow.outside <= 0, 'the settings fit a narrow screen: ' + JSON.stringify(narrow));
  await page.locator('.view.active .chat-settings').click();
  assert.equal(await page.locator('.view.active .chat-controls').isVisible(), false);
  // The keyboard takes room from the conversation: its end stays in view.
  const gap = () => page.evaluate(() => { const feed = document.querySelector('.view.active .chat-feed'); return { gap: feed.scrollHeight - feed.scrollTop - feed.clientHeight, room: feed.scrollHeight - feed.clientHeight }; });
  await page.setViewportSize({ width: 360, height: 300 });
  await page.waitForTimeout(150);
  const kept = await gap();
  assert.ok(kept.room > 0, 'the conversation is longer than the feed: ' + JSON.stringify(kept));
  assert.ok(kept.gap < 5, 'the end of the conversation stays in view: ' + JSON.stringify(kept));
  await page.setViewportSize({ width: 1280, height: 800 });
  // Another mode, named by the agent: it stops asking.
  await page.locator('.chat-session-mode').selectOption({ label: 'Bypass' });
  await page.locator('.chat-input').fill('no questions');
  await page.keyboard.press('Enter');
  await page.locator('.chat-feed', { hasText: 'Permission: bypass' }).waitFor();
  assert.equal(await page.locator('.chat-menu:not([hidden])').count(), 0);
  // A long command is shown whole, wrapped: not squeezed into a sliver with scrollbars.
  await page.setViewportSize({ width: 900, height: 700 });
  await page.locator('.chat-input').fill('long command');
  await page.keyboard.press('Enter');
  const longStep = page.locator('.chat-feed .step', { hasText: 'Rebuild and recheck' });
  await longStep.waitFor();
  await longStep.locator('summary').click();
  const block = longStep.locator('pre.code').first();
  await block.waitFor();
  const shape = await block.evaluate(node => ({ clipped: node.scrollHeight - node.clientHeight, sideways: node.scrollWidth - node.clientWidth, height: node.clientHeight }));
  assert.ok(shape.clipped <= 1 && shape.sideways <= 1 && shape.height > 40, 'the command is whole and wraps: ' + JSON.stringify(shape));
  await page.setViewportSize({ width: 1280, height: 800 });
  // The arrows go back through the messages of the session, as in a terminal.
  const typed = page.locator('.chat-input');
  await typed.fill('half written');
  await typed.press('ArrowUp');
  assert.equal(await typed.inputValue(), 'long command');
  await typed.press('ArrowUp');
  assert.equal(await typed.inputValue(), 'no questions');
  await typed.press('ArrowDown');
  assert.equal(await typed.inputValue(), 'long command');
  await typed.press('ArrowDown');
  assert.equal(await typed.inputValue(), 'half written', 'what was being written comes back');
  await typed.fill('');
  // A helper agent: one call in the conversation, its work inside it.
  await page.locator('.chat-input').fill('run helper');
  await page.keyboard.press('Enter');
  const helper = page.locator('.chat-feed .step', { hasText: 'Look around' }).first();
  await helper.waitFor();
  await page.locator('.chat-feed', { hasText: 'The helper said it is fine.' }).waitFor();
  await helper.locator('summary').first().click();
  // Its steps come once it is shown.
  await helper.locator('.agent:not(.agent-loading)').waitFor();
  assert.match(await helper.locator('.agent:not(.agent-loading)').textContent(), /a\.md/, 'the helper shows its read');
  assert.match(await helper.textContent(), /a\.md is fine/, 'and its report is the result');
  await page.screenshot({ path: path.join(temporary, 'helper.png') });

  // Work in the background. By the cost in the status line: one quiet button for
  // the helpers (what works and what ended) and one for the commands. Above the
  // status line: one bar for each helper that works. One item opens in a drawer,
  // and the conversation stays in view.
  const bar = page.locator('.chat-taskbar');
  const chips = bar.locator('.tb-chip');
  const historyButton = page.locator('.chat-taskbutton[data-kind="agent"]');
  const commandsButton = page.locator('.chat-taskbutton[data-kind="terminal"]');
  const drawer = page.locator('.chat-drawer');
  const agents = drawer.locator('.drawer-col[data-kind="agent"]');
  const commandsZone = drawer.locator('.drawer-col[data-kind="terminal"]');
  const ready = () => page.locator('.chat-status', { hasText: /^Ready/ }).waitFor();
  const openList = async (button) => { if (!(await drawer.isVisible()) || !(await button.evaluate(node => node.classList.contains('on')))) await button.click(); await drawer.waitFor(); };
  const closeList = async () => { if (await drawer.isVisible()) await page.keyboard.press('Escape'); await drawer.waitFor({ state: 'hidden' }); };
  // Stop and remove show when the line is hovered.
  const stop = async (row) => { await row.hover(); await row.locator('.agent-stop').click(); };
  const dismissRow = async (row) => { await row.hover(); await row.locator('.task-dismiss').click(); };
  assert.equal(await bar.isVisible(), false, 'nothing to show: no bar');
  assert.equal(await historyButton.isVisible() && await commandsButton.isVisible(), true, 'the two buttons are always there');
  assert.equal(await historyButton.locator('.tb-dot').count() + await commandsButton.locator('.tb-dot').count(), 0, 'and say nothing works');
  await page.locator('.chat-input').fill('background helper');
  await page.keyboard.press('Enter');
  // Until its turn ends the agent has not listed the helper in the background:
  // it is a helper in the foreground, in the bar and in the text.
  await page.locator('.chat-feed', { hasText: 'Launched.' }).waitFor();
  await ready();
  await chips.filter({ hasText: 'Watch' }).waitFor();
  assert.equal(await chips.filter({ hasText: 'Watch' }).locator('.spin').count(), 1, 'a helper that works turns');
  // While it works it is in the bar, not in the text of the conversation.
  assert.equal(await page.locator('.chat-feed .step', { hasText: 'Watch' }).count(), 0, 'not in the text while it works');
  assert.equal(await drawer.isVisible(), false, 'the drawer opens on demand');
  assert.equal(await commandsButton.locator('.tb-dot').count(), 0, 'no command works: no dot on its button');
  assert.equal(await historyButton.locator('.tb-dot').count(), 1, 'a dot says a helper works');
  assert.equal((await historyButton.textContent()).trim(), '', 'no number on the button');
  // A bar opens the helper's detail directly: no list behind it, so no Back, only
  // the cross (and Esc closes).
  await chips.filter({ hasText: 'Watch' }).click();
  await drawer.locator('.detail-head', { hasText: 'Watch' }).waitFor();
  assert.equal(await drawer.locator('.detail-back').count(), 0, 'opened from a bar: nothing to go back to');
  assert.equal(await drawer.locator('.drawer-close').count(), 1);
  // A second click on the bar closes its window.
  await chips.filter({ hasText: 'Watch' }).click();
  await drawer.waitFor({ state: 'hidden' });
  await chips.filter({ hasText: 'Watch' }).click();
  await drawer.locator('.detail-head', { hasText: 'Watch' }).waitFor();
  await page.keyboard.press('Escape');
  await drawer.waitFor({ state: 'hidden' });
  await openList(historyButton);
  const watch = agents.locator('.agent-row', { hasText: 'Watch' });
  await watch.waitFor();
  assert.equal(await commandsZone.count(), 0, 'one list at a time');
  // A running item shows a spinner that keeps its phase when the list is redrawn.
  assert.match(await watch.locator('.spin').getAttribute('style'), /animation-delay:\s*-/);
  await page.screenshot({ path: path.join(temporary, 'drawer-list.png') });
  await watch.click();
  await drawer.locator('.detail-head', { hasText: 'Watch' }).waitFor();
  assert.equal(await page.locator('.chat-feed').isVisible(), true, 'the conversation stays in view');
  assert.equal(await page.locator('.chat-composer').isVisible(), true);
  assert.equal(await page.locator('.agent-message').count(), 0, 'a helper cannot be written to');
  await page.screenshot({ path: path.join(temporary, 'helper-detail.png') });
  // The conversation behind goes on updating: what is shown is not rebuilt, so a
  // click on it is not lost.
  await page.locator('.chat-input').fill('stream a while');
  await page.keyboard.press('Enter');
  await page.locator('.chat-feed', { hasText: 'chunk 3' }).waitFor();
  await page.evaluate(() => { window.__back = document.querySelector('.chat-drawer .detail-back'); window.__chip = document.querySelector('.chat-taskbar .tb-chip'); window.__button = document.querySelector('.chat-taskbutton[data-kind="agent"] .tb-dot'); window.__turn = document.querySelector('.chat-feed > *:nth-child(2)'); window.__usage = document.querySelector('.chat-usage'); });
  await page.locator('.chat-feed', { hasText: 'chunk 12' }).waitFor();
  const stayed = await page.evaluate(() => ({ back: window.__back === document.querySelector('.chat-drawer .detail-back') && !!window.__back, chip: window.__chip === document.querySelector('.chat-taskbar .tb-chip') && !!window.__chip, button: window.__button === document.querySelector('.chat-taskbutton[data-kind="agent"] .tb-dot') && !!window.__button, turn: window.__turn === document.querySelector('.chat-feed > *:nth-child(2)') && !!window.__turn, usage: window.__usage === document.querySelector('.chat-usage') && !!window.__usage }));
  assert.deepEqual(stayed, { back: true, chip: true, button: true, turn: true, usage: true }, 'what is shown stays while the text updates');
  await ready();
  // The cross at the top right closes the drawer, from the detail and from the list.
  await drawer.locator('.drawer-close').click();
  await drawer.waitFor({ state: 'hidden' });
  await openList(historyButton);
  await agents.waitFor();
  await drawer.locator('.drawer-close').click();
  await drawer.waitFor({ state: 'hidden' });
  await openList(historyButton);
  await agents.locator('.agent-row', { hasText: 'Watch' }).click();
  await drawer.locator('.detail-head', { hasText: 'Watch' }).waitFor();
  await page.keyboard.press('Escape');
  await agents.waitFor();
  assert.equal(await drawer.locator('.detail-head').count(), 0, 'Escape goes back to the list');
  await page.keyboard.press('Escape');
  await drawer.waitFor({ state: 'hidden' });
  assert.equal(await page.locator('.chat-input').inputValue(), '', 'the message being written stays');

  // A command has its own button and its own list, not among the helpers.
  await page.locator('.chat-input').fill('foreground server');
  await page.keyboard.press('Enter');
  await ready();
  await commandsButton.locator('.tb-dot').waitFor();
  assert.equal(await commandsButton.locator('.tb-dot').count(), 1, 'a dot says a command goes on');
  assert.equal((await commandsButton.textContent()).trim(), '', 'no number on the button');
  assert.doesNotMatch(await bar.textContent(), /http\.server/, 'the bar is only for helpers');
  await openList(commandsButton);
  await commandsZone.locator('.agent-row', { hasText: '8001' }).waitFor();
  assert.equal(await agents.count(), 0, 'one list at a time');
  assert.equal(await commandsZone.locator('.agent-row', { hasText: '8001' }).locator('.live-dot').count(), 1, 'a command that goes on shows a still dot');
  assert.equal(await commandsZone.locator('.agent-row', { hasText: '8001' }).locator('.spin').count(), 0, 'and does not turn');
  assert.notEqual(await commandsZone.locator('.agent-row', { hasText: '8001' }).locator('.live-dot').evaluate(node => getComputedStyle(node).backgroundColor), 'rgba(0, 0, 0, 0)', 'the dot has a color');
  await page.screenshot({ path: path.join(temporary, 'drawer-kinds.png') });
  await closeList();
  await page.locator('.chat-input').fill('foreground server');
  await page.keyboard.press('Enter');
  await ready();
  await openList(commandsButton);
  await commandsZone.locator('.agent-row', { hasText: '8002' }).waitFor();
  // What ended stays in its list, dimmed, after what works.
  await stop(commandsZone.locator('.agent-row', { hasText: '8001' }));
  await commandsZone.locator('.agent-row.done', { hasText: '8001' }).waitFor();
  const order = await commandsZone.locator('.agent-row').evaluateAll(nodes => nodes.map(node => (node.classList.contains('done') ? 'done ' : 'running ') + node.textContent.trim().slice(0, 30)));
  assert.match(order[0], /^running .*8002/, 'what works comes first: ' + order);
  assert.match(order[1], /^done .*8001/, 'what ended follows: ' + order);
  await closeList();

  // When the helper has reported, its bar goes, unless its window is open: that
  // one stays until it is closed. Its call is in the text with the report.
  await openList(historyButton);
  await agents.locator('.agent-row', { hasText: 'Watch' }).click();
  await drawer.locator('.detail-head', { hasText: 'Watch' }).waitFor();
  await page.locator('.chat-input').fill('finish background');
  await page.keyboard.press('Enter');
  await drawer.locator('.detail-state', { hasText: 'Finished' }).waitFor();
  const keptBar = bar.locator('.tb-chip.done', { hasText: 'Watch' });
  await keptBar.waitFor();
  assert.equal(await keptBar.locator('.spin').count(), 0, 'ended, its window still open: the bar stays, no longer turning');
  assert.equal(await drawer.isVisible(), true, 'the window stays open until it is closed');
  await drawer.locator('.drawer-close').click();
  await drawer.waitFor({ state: 'hidden' });
  await bar.waitFor({ state: 'hidden' });
  await ready();
  await openList(historyButton);
  const finished = agents.locator('.agent-row.done', { hasText: 'Watch' });
  await finished.waitFor();
  const done = page.locator('.chat-feed .step', { hasText: 'Watch' });
  await done.waitFor();
  assert.equal(await done.evaluate(node => node.open), false, 'a closed line');
  await finished.click();
  await drawer.locator('.detail-state', { hasText: 'Finished' }).waitFor();
  await drawer.locator('.detail-back').click();
  await finished.waitFor();
  await closeList();
  assert.equal(await bar.isVisible(), false, 'a helper that ended with its window closed has no bar');

  // The lists come back with the page: the daemon's log has them. A helper that
  // ended before this page was opened is in the list, not in the bar.
  await page.reload();
  await page.locator('.chat-acp').waitFor();
  await historyButton.waitFor();
  assert.equal(await bar.isVisible(), false, 'nothing works: no bar');
  await openList(historyButton);
  await agents.locator('.agent-row.done', { hasText: 'Watch' }).waitFor();
  await closeList();
  await openList(commandsButton);
  await commandsZone.locator('.agent-row.done', { hasText: '8001' }).waitFor();
  await commandsZone.locator('.agent-row:not(.done)', { hasText: '8002' }).waitFor();
  await closeList();

  // A command that goes on in the background: its output in the detail, with a
  // Stop button; once stopped, its call is in the text.
  await page.locator('.chat-input').fill('background command');
  await page.keyboard.press('Enter');
  await ready();
  await openList(commandsButton);
  const row = commandsZone.locator('.agent-row', { hasText: 'sleep 60' });
  await row.waitFor();
  assert.equal(await page.locator('.chat-feed .step', { hasText: 'Wait a minute' }).count(), 0, 'the running command stays out of the text');
  await row.click();
  await drawer.locator('pre', { hasText: 'Command running in background' }).waitFor();
  await page.screenshot({ path: path.join(temporary, 'background-command.png') });
  await drawer.locator('.agent-stop').click();
  await drawer.locator('.detail-state', { hasText: 'Finished' }).waitFor();
  await drawer.locator('.detail-back').click();
  await page.locator('.chat-feed .step', { hasText: 'Wait a minute' }).waitFor();
  await commandsZone.locator('.agent-row.done', { hasText: 'sleep 60' }).waitFor();

  // A line is removed with its cross, and the page remembers it.
  await dismissRow(commandsZone.locator('.agent-row.done', { hasText: 'sleep 60' }));
  await commandsZone.locator('.agent-row', { hasText: 'sleep 60' }).waitFor({ state: 'detached' });
  await closeList();
  await page.reload();
  await page.locator('.chat-acp').waitFor();
  await openList(commandsButton);
  await commandsZone.locator('.agent-row', { hasText: '8002' }).waitFor();
  assert.equal(await commandsZone.locator('.agent-row', { hasText: 'sleep 60' }).count(), 0, 'what was removed stays removed');

  // Only the latest ones that ended are kept.
  await stop(commandsZone.locator('.agent-row', { hasText: '8002' }));
  await closeList();
  for (let index = 0; index < 11; index++) {
    await page.locator('.chat-input').fill('foreground server');
    await page.keyboard.press('Enter');
    await ready();
    await openList(commandsButton);
    const running = commandsZone.locator('.agent-row:not(.done)');
    await running.waitFor();
    await stop(running.first());
    await commandsZone.locator('.agent-row:not(.done)').waitFor({ state: 'detached' });
    await closeList();
  }
  await openList(commandsButton);
  assert.equal(await commandsZone.locator('.agent-row.done').count(), 10, 'a short history');
  // Clear removes what ended from this list, and nothing else.
  await commandsZone.locator('.side-clear').click();
  await drawer.locator('.drawer-empty').waitFor();
  assert.equal(await commandsZone.locator('.agent-row').count(), 0, 'what ended is gone');
  assert.equal(await commandsButton.isVisible(), true, 'the button stays, empty or not');
  await closeList();
  await page.reload();
  // The chat mounts before its first state makes the task buttons visible.
  await commandsButton.waitFor({ state: 'visible' });
  await openList(commandsButton);
  await drawer.locator('.drawer-empty').waitFor();
  assert.equal(await commandsZone.locator('.agent-row').count(), 0, 'what was cleared stays cleared');
  await closeList();
  await openList(historyButton);
  await agents.locator('.agent-row', { hasText: 'Watch' }).waitFor();
  await closeList();

  // A command that never returns (Codex runs a server this way) shows in the
  // text while the agent works, and moves to the list when the turn ends.
  await page.locator('.chat-input').fill('foreground server');
  await page.keyboard.press('Enter');
  await ready();
  await openList(commandsButton);
  const goingOn = commandsZone.locator('.agent-row:not(.done)');
  await goingOn.waitFor();
  const latest = (await goingOn.first().locator('.task-title').textContent()).match(/\d{4,5}$/)[0];
  assert.equal(await page.locator('.chat-feed .step', { hasText: latest }).count(), 0, 'a server that goes on stays out of the text');
  await stop(goingOn.first());
  await commandsZone.locator('.agent-row:not(.done)').waitFor({ state: 'detached' });
  await closeList();

  // A helper that Codex starts is never listed as background work: it has its
  // bar, and its line in the list, all the same.
  await page.locator('.chat-input').fill('codex helper');
  await page.keyboard.press('Enter');
  await chips.filter({ hasText: 'Verify web' }).waitFor();
  assert.equal(await chips.filter({ hasText: 'Verify web' }).locator('.spin').count(), 1, 'it works: its bar turns');
  await openList(historyButton);
  await agents.locator('.agent-row:not(.done)', { hasText: 'Verify web' }).waitFor();
  await closeList();
  await page.locator('.chat-input').fill('finish codex helper');
  await page.keyboard.press('Enter');
  await bar.waitFor({ state: 'hidden' });
  await openList(historyButton);
  await agents.locator('.agent-row.done', { hasText: 'Verify web' }).waitFor();
  await closeList();

  // A phone: the same buttons by the cost, and a taller drawer.
  await page.setViewportSize({ width: 360, height: 740 });
  await page.locator('.chat-input').fill('foreground server');
  await page.keyboard.press('Enter');
  await ready();
  await commandsButton.waitFor();
  await commandsButton.click();
  await drawer.waitFor();
  const running = commandsZone.locator('.agent-row:not(.done)');
  await running.waitFor();
  await page.screenshot({ path: path.join(temporary, 'phone-list.png') });
  await running.click();
  await drawer.locator('.detail-head').waitFor();
  await page.screenshot({ path: path.join(temporary, 'phone-detail.png') });
  await drawer.locator('.agent-stop').click();
  await drawer.locator('.detail-state', { hasText: 'Finished' }).waitFor();
  await drawer.locator('.detail-back').click();
  await commandsButton.click();
  await drawer.waitFor({ state: 'hidden' });
  await page.setViewportSize({ width: 1280, height: 800 });
  // Questions are answered in the conversation, one after the other.
  await page.locator('.chat-input').fill('ask me');
  await page.keyboard.press('Enter');
  const card = page.locator('.ask');
  await card.waitFor();
  await card.locator('.ask-item.live', { hasText: 'Which color?' }).waitFor();
  await page.screenshot({ path: path.join(temporary, 'question.png') });
  await card.locator('.ask-option', { hasText: 'Blue' }).click();
  await card.locator('.ask-item.live', { hasText: 'Which extras?' }).waitFor();
  await card.locator('.ask-option', { hasText: 'A' }).click();
  await card.locator('.ask-option.ticked', { hasText: 'A' }).waitFor();
  await card.locator('.ask-submit').click();
  await page.locator('.chat-feed', { hasText: 'Answers:' }).waitFor();
  await card.locator('.ask-answer').waitFor();
  assert.equal(await page.locator('.chat-menu:not([hidden])').count(), 0);
  // A mode set by the configuration is applied, and the person cannot change it.
  await startCommand(page, 'Fixed agent');
  await page.locator('#session-form input[name=label]').fill('Fixed');
  await page.locator('#session-form .primary-btn').click();
  const fixed = page.locator('.view.active .chat-session-mode');
  await page.locator('.tab.active', { hasText: 'Fixed' }).waitFor();
  await page.locator('.view.active .chat-session-mode:not([hidden])').waitFor();
  assert.equal(await fixed.inputValue(), 'bypassPermissions');
  assert.equal(await fixed.isDisabled(), true, 'the selector is locked');
  // Closing its tab asks: minimizing keeps the session in the list.
  await page.locator('.tab.active .t-close').click();
  await page.locator('#close-dialog[open]').waitFor();
  // Minimize on the left, End session on the right, the same size.
  const hide = await page.locator('#close-hide').boundingBox();
  const end = await page.locator('#close-end').boundingBox();
  assert.ok(hide.x < end.x, 'Minimize is on the left of End session');
  assert.ok(Math.abs(hide.width - end.width) < 1 && Math.abs(hide.height - end.height) < 1, 'both buttons have the same size');
  await page.locator('#close-hide').click();
  await page.locator('.tab', { hasText: 'Fixed' }).waitFor({ state: 'detached' });
  await page.locator('#term-list li', { hasText: 'Fixed' }).waitFor();
  // It is still running: open it again, then end it.
  await page.locator('#term-list li', { hasText: 'Fixed' }).click();
  await page.locator('.tab', { hasText: 'Fixed' }).waitFor();
  await page.locator('.tab.active .t-close').click();
  await page.locator('#close-end').click();
  await page.locator('.tab', { hasText: 'Fixed' }).waitFor({ state: 'detached' });
  await page.locator('#term-list li', { hasText: 'Fixed' }).waitFor({ state: 'detached' });
  // An agent that cannot start says why in the conversation itself.
  await startCommand(page, 'No key agent');
  await page.locator('#session-form input[name=label]').fill('NoKey');
  await page.locator('#session-form .primary-btn').click();
  await page.locator('.tab.active', { hasText: 'NoKey' }).waitFor();
  await page.locator('.view.active .chat-empty.error', { hasText: 'FAKE_KEY' }).waitFor();
  await page.locator('.tab.active .t-close').click();
  await page.locator('#close-end').click();
  await page.locator('.tab', { hasText: 'NoKey' }).waitFor({ state: 'detached' });
  // Cancelling closes nothing.
  await page.locator('.tab.active .t-close').click();
  await page.locator('#close-dialog[open]').waitFor();
  await page.locator('#close-cancel').click();
  await page.locator('.tab', { hasText: 'Agent' }).waitFor();
  // The text is larger by default, and its size can be changed and is kept.
  const sizeOf = () => page.locator('.chat-feed .md').first().evaluate(node => node.getBoundingClientRect().height / node.scrollHeight);
  assert.equal(await page.locator('.zoom-value').textContent(), '115%');
  const before = await page.locator('.chat-input').evaluate(node => node.getBoundingClientRect().height);
  await page.locator('.chat-zoom button[aria-label="Larger text"]').click();
  assert.equal(await page.locator('.zoom-value').textContent(), '130%');
  await page.screenshot({ path: path.join(temporary, 'zoom.png') });
  const layout = await page.evaluate(() => {
    const box = element => element.getBoundingClientRect();
    const chat = box(document.querySelector('.chat'));
    const composer = box(document.querySelector('.chat-composer'));
    const feed = box(document.querySelector('.chat-feed'));
    return { fits: composer.bottom <= chat.bottom + 1 && feed.top >= chat.top && feed.bottom <= composer.top + 1 };
  });
  assert.equal(layout.fits, true, 'the larger conversation still fits the page');
  await page.reload();
  await page.locator('.chat-acp').waitFor();
  assert.equal(await page.locator('.zoom-value').textContent(), '130%', 'the size is kept');
  await page.locator('.zoom-value').click();
  assert.equal(await page.locator('.zoom-value').textContent(), '115%', 'and can be reset');
  // One WebSocket carries the terminals, the conversations and the lists.
  const terminalOutput = (id, needle) => page.evaluate(async ([id, needle]) => new Promise((resolve, reject) => {
    const channel = mux.channel('terminal', { id, cols: 80, rows: 24 });
    let output = '';
    const timeout = setTimeout(() => { channel.close(); reject(new Error('snapshot missing ' + needle)); }, 8000);
    channel.onmessage = event => {
      if (typeof event.data !== 'string') output += new TextDecoder().decode(event.data);
      if (output.includes(needle)) { clearTimeout(timeout); channel.close(); resolve(); }
    };
  }), [id, needle]);
  const openPlain = async label => {
    await startCommand(page, 'Plain terminal');
    await page.locator('#session-form input[name=label]').fill(label);
    await page.locator('#session-form .primary-btn').click();
    await page.locator('.tab.active .t-title', { hasText: label }).waitFor();
    await page.locator('.tab.active:not(.connecting)').waitFor();
    await page.locator('.view.active .xterm-helper-textarea').focus();
    await page.keyboard.type(`echo MUX_${label}`);
    await page.keyboard.press('Enter');
  };
  await openPlain('One');
  await openPlain('Two');
  const ids = await page.evaluate(async () => { const all = await (await fetch('/api/terminals')).json(); return ['One', 'Two'].map(title => all.find(t => t.title === title).id); });
  await terminalOutput(ids[0], 'MUX_One');
  await terminalOutput(ids[1], 'MUX_Two');
  assert.equal(await page.evaluate(() => window.__sockets), 1, 'a single WebSocket for the whole page');
  const kinds = await page.evaluate(() => mux.kinds());
  assert.ok(kinds.filter(kind => kind === 'terminal').length >= 2 && kinds.includes('sessions') && kinds.includes('fs'), JSON.stringify(kinds));

  // The ports are pushed only while the panel is open.
  const portsOpen = () => page.evaluate(() => mux.kinds().includes('ports'));
  const portsPanel = page.locator('#panel-ports .panel-toggle');
  const collapsedNow = () => page.locator('#panel-ports').evaluate(node => node.classList.contains('collapsed'));
  if (await collapsedNow()) await portsPanel.click();
  await pause(500);
  assert.equal(await portsOpen(), true, 'the ports channel is open with the panel');
  await portsPanel.click();
  await pause(500);
  assert.equal(await portsOpen(), false, 'and closed with it');

  // The list of sessions follows what happens elsewhere, without a reload.
  const other = await quiet(browser, { viewport: { width: 1280, height: 800 } });
  await other.goto(url);
  await other.locator('#term-list .title', { hasText: /^One$/ }).waitFor();
  const call = (method, route, body) => page.evaluate(async ([method, route, body]) => {
    const response = await fetch(route, { method, headers: { 'content-type': 'application/json', origin: location.origin }, body: body && JSON.stringify(body) });
    return response.status === 204 ? null : response.json().catch(() => null);
  }, [method, route, body]);
  await call('PATCH', `/api/terminals/${ids[0]}`, { title: 'Pushed' });
  await other.locator('#term-list .title', { hasText: /^Pushed$/ }).waitFor({ timeout: 6000 });
  const made = await call('POST', '/api/terminals', { title: 'Made elsewhere', button: undefined, cwd: '' }).catch(() => null);
  if (made?.id) {
    await other.locator('#term-list .title', { hasText: /^Made elsewhere$/ }).waitFor({ timeout: 6000 });
    await call('DELETE', `/api/terminals/${made.id}`);
    await other.locator('#term-list .title', { hasText: /^Made elsewhere$/ }).waitFor({ state: 'detached', timeout: 6000 });
  }
  await call('PATCH', `/api/terminals/${ids[0]}`, { title: 'One' });
  await other.close();

  // After a restart of the server, the terminals, the conversation and the
  // lists come back by themselves.
  const stopped = new Promise(resolve => server.once('exit', resolve));
  server.kill('SIGTERM');
  await stopped;
  const restarted = start(['-c', config]);
  await waitFor(async () => (await fetch(url + '/api/me')).ok && restarted.exitCode === null, restarted, 'The new server');
  await waitFor(async () => (await page.evaluate(() => mux.kinds())).includes('sessions'), restarted, 'The page connection');
  await page.waitForFunction(() => !document.querySelector('.tab.connecting'), null, { timeout: 30000 });
  await page.locator('.tab', { hasText: 'Renamed' }).click();
  await page.locator('.view.active .chat-status', { hasText: /^Ready/ }).waitFor({ timeout: 30000 });
  await terminalOutput(ids[1], 'MUX_Two');
  await call('PATCH', `/api/terminals/${ids[1]}`, { title: 'Back' });
  await page.locator('#term-list .title', { hasText: /^Back$/ }).waitFor({ timeout: 6000 });
  assert.equal(await page.evaluate(() => window.__sockets), 2, 'one more connection after the restart');
  // A dropped connection is the same.
  await page.evaluate(() => mux.drop());
  await page.waitForFunction(() => !document.querySelector('.tab.connecting'), null, { timeout: 30000 });
  await call('PATCH', `/api/terminals/${ids[1]}`, { title: 'Again' });
  await page.locator('#term-list .title', { hasText: /^Again$/ }).waitFor({ timeout: 6000 });

  // An ended session keeps an unsent message instead of clearing it on Enter.
  await page.locator('.tab', { hasText: 'Renamed' }).click();
  await page.locator('.view.active .chat-status', { hasText: /^Ready/ }).waitFor();
  // The agent says it is signed out: the ways to sign in are offered, with
  // what to do for each, all in one panel.
  const signBox = page.locator('.view.active .chat-input');
  const panel = page.locator('.view.active .chat-signin');
  const method = name => panel.locator('.signin-method', { hasText: name });
  await signBox.fill('sign out');
  await signBox.press('Enter');
  await method('Device code').waitFor();
  await panel.screenshot({ path: path.join(temporary, 'signin-methods.png') });
  await method('Device code').click();
  await page.context().route('https://auth.example.com/**', route => route.fulfill({ body: 'signed in' }));
  // The code to type on the page is shown whole, with a button to copy it.
  assert.equal(await panel.locator('.user-code code').textContent(), 'ABCD-1234');
  await panel.locator('.user-code button', { hasText: 'Copy code' }).waitFor();
  await panel.screenshot({ path: path.join(temporary, 'signin-device.png') });
  const [popup] = await Promise.all([
    page.waitForEvent('popup'),
    panel.locator('a', { hasText: 'Open the page' }).click(),
  ]);
  await popup.waitForURL(/auth\.example\.com\/device/);
  await popup.close().catch(() => {});
  // The code stays in view while the person is on the page, until the agent is done.
  await panel.locator('.user-code code', { hasText: 'ABCD-1234' }).waitFor({ timeout: 1500 });
  const barText = await panel.innerText();
  if (/null|undefined/.test(barText)) throw new Error('the sign-in panel shows ' + JSON.stringify(barText));
  await panel.waitFor({ state: 'hidden' });
  // A login with a page and a code: both are there at once, the link can be
  // copied and the code given without opening the page here.
  await signBox.fill('sign out');
  await signBox.press('Enter');
  await method('Page and code').click();
  assert.equal(await panel.locator('.link-field').inputValue(), 'https://auth.example.com/code');
  await panel.locator('.signin-btn', { hasText: 'Copy link' }).waitFor();
  await panel.screenshot({ path: path.join(temporary, 'signin.png') });
  await panel.locator('.signin-code input').fill('wrong');
  await panel.locator('.signin-code button', { hasText: 'Continue' }).click();
  await panel.locator('.signin-error', { hasText: 'The code was refused' }).waitFor();
  // Asking again works, and the right code signs in.
  await method('Page and code').click();
  await panel.locator('.signin-code input').fill('good');
  await panel.locator('.signin-code button', { hasText: 'Continue' }).click();
  await panel.waitFor({ state: 'hidden' });
  // /login and /logout are the page's own commands, for an agent with ways to sign in.
  await signBox.fill('/log');
  assert.deepEqual(await page.locator('.view.active .chat-slash li .name').allTextContents(), ['/login', '/logout']);
  await signBox.fill('/login');
  await signBox.press('Enter');
  await panel.locator('.signin-title', { hasText: 'Choose a way to sign in again' }).waitFor();
  await panel.locator('.signin-x').click();
  await panel.waitFor({ state: 'hidden' });
  await signBox.fill('/logout');
  await signBox.press('Enter');
  await panel.locator('.signin-title', { hasText: 'The agent is not signed in' }).waitFor();
  // A sign-in that is under way is still there after a reload, and can be given up.
  await method('Page and code').click();
  await panel.locator('.link-field').waitFor();
  await page.reload();
  await page.locator('.tab', { hasText: 'Renamed' }).click();
  await panel.locator('.link-field').waitFor();
  assert.equal(await panel.locator('.link-field').inputValue(), 'https://auth.example.com/code');
  await panel.locator('.signin-btn', { hasText: 'Cancel' }).click();
  await method('Page and code').waitFor();
  assert.equal(await panel.locator('.signin-error').count(), 0, 'giving up is not an error');
  // Signing in again after that works.
  await method('Page and code').click();
  await panel.locator('.signin-code input').fill('good');
  await panel.locator('.signin-code button', { hasText: 'Continue' }).click();
  await panel.waitFor({ state: 'hidden' });
  await page.locator('.view.active .chat-input').fill('crash now');
  await page.locator('.view.active .chat-input').press('Enter');
  await page.locator('.view.active .chat-status', { hasText: 'the agent crashed' }).waitFor();
  await page.locator('.view.active .chat-input').fill('keep this message');
  await page.locator('.view.active .chat-input').press('Enter');
  assert.equal(await page.locator('.view.active .chat-input').inputValue(), 'keep this message');
  // The commands of the agent are offered when the message starts with "/".
  const box = page.locator('.view.active .chat-input');
  await box.click();
  await box.fill('/');
  const slash = page.locator('.view.active .chat-slash li');
  await slash.nth(2).waitFor();
  // The agent's own commands, then the page's (it has ways to sign in).
  assert.deepEqual(await slash.locator('.name').allTextContents(), ['/plan', '/mcp', '/compact', '/login', '/logout']);
  await box.fill('/mc');
  assert.deepEqual(await slash.locator('.name').allTextContents(), ['/mcp']);
  await box.fill('/pact');
  assert.deepEqual(await slash.locator('.name').allTextContents(), ['/compact'], 'a name that contains it also fits');
  await box.fill('/');
  await box.press('ArrowDown');
  await box.press('Tab');
  assert.equal(await box.inputValue(), '/mcp ', 'the arrows choose, Tab completes');
  assert.equal(await slash.count(), 0, 'the list goes once a space is typed');
  await box.fill('/p');
  await box.press('Escape');
  assert.equal(await page.locator('.view.active .chat-slash').isHidden(), true);
  await box.fill('');
  // A slow listing from a closed dialog must not overwrite the next command's list.
  let oldListing;
  let listingCount = 0;
  await page.route('**/api/acp/sessions?*', async route => {
    if (++listingCount === 1) { oldListing = route; return; }
    await route.fulfill({ json: { sessions: [{ id: 'current', title: 'Current command', updated_at: '', held: false }], error: null } });
  });
  await startCommand(page, 'Fake agent');
  await page.locator('#session-start-earlier').click();
  for (let attempt = 0; !oldListing && attempt < 100; attempt++) await pause(20);
  assert.ok(oldListing, 'the first listing was requested');
  await page.locator('#session-cancel').click();
  await startCommand(page, 'Pinned agent');
  await page.locator('#session-start-earlier').click();
  await page.locator('#session-earlier-list .title', { hasText: 'Current command' }).waitFor();
  await oldListing.fulfill({ json: { sessions: [{ id: 'stale', title: 'Previous command', updated_at: '', held: false }], error: null } });
  await pause(150);
  assert.deepEqual(await page.locator('#session-earlier-list .title').allTextContents(), ['Current command']);
  await page.locator('#session-earlier-list li[role=radio]').click();
  assert.equal(await page.locator('#session-form .primary-btn').isEnabled(), true);
  await page.locator('#session-cancel').click();
  await page.unroute('**/api/acp/sessions?*');
  // Starting from an earlier conversation of the agent: listed in the dialog,
  // taken up with its history, and copied when a session here already holds it.
  await startCommand(page, 'Fake agent');
  await page.locator('#session-dialog').waitFor();
  const earlier = page.locator('#session-earlier-list li[role=radio]');
  assert.equal(await page.locator('#session-form .primary-btn').textContent(), 'Create', 'a new conversation by default');
  assert.equal(await earlier.count(), 0, 'the list is not asked for before it is wanted');
  await page.locator('#session-start-earlier').click();
  await earlier.nth(1).waitFor();
  assert.deepEqual(await earlier.locator('.title').allTextContents(), ['Earlier work', 'Another day']);
  assert.equal(await page.locator('#session-form .primary-btn').textContent(), 'Choose one');
  await earlier.filter({ hasText: 'Earlier work' }).click();
  assert.equal(await page.locator('#session-form .primary-btn').textContent(), 'Resume');
  await page.screenshot({ path: path.join(temporary, 'earlier-dialog.png') });
  assert.equal(await page.locator('#session-fork').isChecked(), false, 'a free conversation is resumed unless a copy is asked for');
  await page.locator('#session-form .primary-btn').click();
  await page.locator('.view.active .chat-feed', { hasText: 'Earlier answer' }).waitFor();
  assert.match(await page.locator('.view.active .chat-feed').textContent(), /Earlier question/);
  assert.equal((await page.locator('.tab.active .t-title').textContent()).trim(), 'Earlier work', 'named after the conversation');
  await page.locator('.view.active .chat-status', { hasText: /^Ready/ }).waitFor();
  // Held by that session now: it is copied, not taken up twice.
  await startCommand(page, 'Fake agent');
  await page.locator('#session-dialog').waitFor();
  await page.locator('#session-start-earlier').click();
  const held = page.locator('#session-earlier-list li[role=radio]', { hasText: 'Earlier work' });
  await held.waitFor();
  assert.match(await held.textContent(), /open now/);
  await held.click();
  assert.equal(await page.locator('#session-form .primary-btn').textContent(), 'Fork');
  assert.match(await page.locator('#session-earlier-note').textContent(), /cannot be taken up twice/);
  assert.equal(await page.locator('#session-fork').isDisabled(), true, 'a held conversation can only be copied');
  await page.locator('#session-start-new').click();
  assert.equal(await page.locator('#session-form .primary-btn').textContent(), 'Create');
  await page.locator('#session-start-earlier').click();
  await held.click();
  await page.locator('#session-form input[name=label]').fill('Copy of it');
  await page.locator('#session-form .primary-btn').click();
  await page.locator('.tab.active .t-title', { hasText: 'Copy of it' }).waitFor();
  await page.locator('.view.active .chat-feed', { hasText: 'Earlier answer' }).waitFor();
  await page.locator('.view.active .chat-status', { hasText: /^Ready/ }).waitFor();
  // A very long conversation: the page has the end of it, fetches what is above
  // while the person scrolls up, lets go of what is far from the screen, and
  // keeps the long calls cut until they are asked for.
  await startCommand(page, 'Fixed agent');
  await page.locator('#session-form input[name=label]').fill('Long');
  await page.locator('#session-form .primary-btn').click();
  await page.locator('.tab.active', { hasText: 'Long' }).waitFor();
  const longBox = page.locator('.view.active .chat-input');
  await page.locator('.view.active .chat-status', { hasText: /^Ready/ }).waitFor();
  await longBox.fill('burst 150');
  await longBox.press('Enter');
  await page.locator('.view.active .chat-feed', { hasText: 'Burst done.' }).waitFor({ timeout: 30000 }).catch(async error => { console.log('FEED:', (await page.locator('.view.active .chat-feed').innerText()).slice(-600)); throw error; });
  await page.reload();
  await page.locator('.tab', { hasText: 'Long' }).click();
  await page.locator('.view.active .chat-feed', { hasText: 'Burst done.' }).waitFor();
  const feedAt = '.view.active .chat-feed';
  const shown = () => page.evaluate(selector => {
    const numbers = [...new Set([...document.querySelectorAll(selector + ' [data-turn]')].map(node => Number(node.dataset.turn)))];
    return { count: numbers.length, first: Math.min(...numbers), last: Math.max(...numbers), gaps: document.querySelectorAll(selector + ' .chat-gap').length };
  }, feedAt);
  const atConnect = await shown();
  assert.ok(atConnect.count <= 45, 'only the end of the conversation is drawn: ' + JSON.stringify(atConnect));
  assert.ok(atConnect.first > 200 && atConnect.gaps === 1, 'and a blank stands for the rest: ' + JSON.stringify(atConnect));
  assert.match(await page.locator(feedAt + ' .chat-gap').textContent(), /earlier messages/);
  // Scrolling up fills the blank, and the turn being read does not move.
  const reading = () => page.evaluate(selector => {
    const feed = document.querySelector(selector);
    const top = feed.getBoundingClientRect().top;
    const node = [...feed.querySelectorAll('[data-turn]')].find(candidate => candidate.getBoundingClientRect().bottom > top + 1);
    return { turn: Number(node.dataset.turn), top: node.getBoundingClientRect().top };
  }, feedAt);
  const longFeed = await page.locator(feedAt).elementHandle();
  await longFeed.evaluate(feed => { feed.scrollTop -= 350; });
  await page.locator('.view.active .chat-jump').waitFor();
  const beforeSwitch = await reading();
  await page.locator('.tab .t-title', { hasText: /^Copy of it$/ }).click();
  await longFeed.evaluate(feed => { feed.scrollTop = 0; });
  await page.locator('.tab .t-title', { hasText: /^Long$/ }).click();
  assert.deepEqual(await reading(), beforeSwitch, 'switching tabs restores the turn being read');
  let moved = 0;
  for (let step = 0; step < 300; step++) {
    const first = await reading();
    const scrolled = await page.evaluate(selector => { const feed = document.querySelector(selector); const was = feed.scrollTop; feed.scrollTop -= 120; return was - feed.scrollTop; }, feedAt);
    await pause(50);
    const second = await reading();
    // Whatever came in above, the turn on screen is where the scroll put it.
    if (second.turn === first.turn) assert.ok(Math.abs(second.top - first.top - scrolled) < 3, `the turn read jumped: ${JSON.stringify([first, second, scrolled])}`);
    moved++;
    if ((await shown()).first < atConnect.first - 20) break;
  }
  const arrived = await shown();
  assert.ok(arrived.first < atConnect.first, 'scrolling up fetched older turns: ' + JSON.stringify([arrived, moved]));
  // Moving to the top fetches the top.
  await page.evaluate(selector => { document.querySelector(selector).scrollTop = 0; }, feedAt);
  for (let attempt = 0; attempt < 40 && (await shown()).first > 0; attempt++) await pause(150);
  assert.equal((await shown()).first, 0, 'the first turn of the conversation can be reached');
  // Reading all the way down loads a lot; what is far from the screen is let go and a blank stands in.
  for (let step = 0; step < 400; step++) {
    const done = await page.evaluate(selector => { const feed = document.querySelector(selector); feed.scrollTop += 700; return feed.scrollHeight - feed.scrollTop - feed.clientHeight < 40; }, feedAt);
    await pause(40);
    if (done) break;
  }
  await page.locator(feedAt + ' .chat-gap').first().waitFor({ timeout: 15000 });
  const lightened = await shown();
  assert.ok(lightened.count <= 200 && lightened.last > 280, 'the page lets go of what it does not need: ' + JSON.stringify(lightened));
  // A long call is sent cut, and whole when asked for.
  await longBox.fill('huge output');
  await longBox.press('Enter');
  await page.locator(feedAt + ' .step', { hasText: 'Print everything' }).waitFor();
  await page.locator(feedAt + ' .step summary', { hasText: 'Print everything' }).click();
  const printed = page.locator(feedAt + ' .step-detail pre.code.out code');
  await printed.waitFor();
  assert.ok((await printed.textContent()).length < 6000, 'the output is cut at first');
  await page.locator(feedAt + ' .show-all').click();
  await page.waitForFunction(selector => (document.querySelector(selector)?.textContent || '').length > 90000, feedAt + ' .step-detail pre.code.out code', { timeout: 10000 });
  assert.deepEqual(errors, []);
  console.log('PASS ACP session: conversation only, permission, answer, usage, helper, questions');
  console.log('Screenshots in', temporary);
})().catch(error => { console.error(error); process.exitCode = 1; }).finally(async () => {
  await browser?.close();
  for (const child of processes) child.kill('SIGTERM');
  try { require('node:child_process').execFileSync('pkill', ['-f', `ptyd --socket ${path.join(temporary || 'x', 'data/ptyd.sock')}`]); } catch {}
});
