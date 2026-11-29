/* "Splice's engine stopped": the local server stops or restarts in the middle of a session.
 *
 * 1. The page cannot reach its server for a moment (requests refused): the banner says the engine
 *    stopped and is reconnecting, edits are refused (keys, undo, the editor API), and when the
 *    same server answers again editing resumes.
 * 2. The server is killed (SIGKILL, by its PID): the same banner, the same refusal; the draft in
 *    the browser holds every edit made before.
 * 3. A new server starts on the same port: the banner asks for its launch link (a new server
 *    refuses the old page secret, by design). A wrong link is refused; the right one reconnects,
 *    and the editor reopens the draft with the edits made before the stop.
 * Every server started here is stopped by its own PID and checked gone. Runs at 1440 × 900,
 * 1180 × 780 and 1024 × 640 for the screenshots (SPLICE_EVIDENCE_DIR). */
const assert = require('node:assert/strict');
const fs = require('node:fs');
const net = require('node:net');
const os = require('node:os');
const path = require('node:path');
const {chromium} = require('playwright-core');
const {startSplice} = require('./splice-server.cjs');
const {root, launchChromium} = require('./browser-harness.cjs');

const evidence = process.env.SPLICE_EVIDENCE_DIR;
const SIZES = [{width: 1440, height: 900}, {width: 1180, height: 780}, {width: 1024, height: 640}];
const state = (page, fn, arg) => page.evaluate(fn, arg);
const settle = page => page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
async function captureAll(page, name) {
  if (!evidence) return;
  fs.mkdirSync(evidence, {recursive: true});
  const before = page.viewportSize();
  for (const size of SIZES) {
    await page.setViewportSize(size);
    await settle(page);
    await page.screenshot({path: path.join(evidence, `${name}-${size.width}x${size.height}.png`)});
  }
  await page.setViewportSize(before);
}
const freePort = () => new Promise((resolve, reject) => {
  const server = net.createServer().once('error', reject).listen(0, '127.0.0.1', () => {
    const {port} = server.address();
    server.close(() => resolve(port));
  });
});
const alive = pid => { try { process.kill(pid, 0); return true; } catch { return false; } };
async function stopByPid(server) {
  if (!server) return;
  const pid = server.process.pid;
  await server.stop().catch(() => {});
  if (alive(pid)) { try { process.kill(pid, 'SIGKILL'); } catch {} }
  for (let i = 0; i < 50 && alive(pid); i++) await new Promise(resolve => setTimeout(resolve, 100));
  assert.ok(!alive(pid), `server ${pid} is gone`);
}
const shot = (id, start, duration) => ({id, mediaId: 'ridge', type: 'video', track: 1, start, duration, in: 0, color: {}, volume: 100,
  transition: 'none', title: '', embeddedAudio: false});

async function main() {
  const temp = fs.mkdtempSync(path.join(process.env.SPLICE_TEST_SCRATCH || os.tmpdir(), 'splice-engine-'));
  const env = {HOME: temp, XDG_DATA_HOME: temp};
  let first = null, second = null, browser = null;
  try {
    let port = await freePort();
    while (port === 47834) port = await freePort();
    first = await startSplice({root, env, port});
    const executablePath = [process.env.SPLICE_CHROME, '/opt/google/chrome/chrome', '/usr/bin/chromium',
      '/usr/bin/google-chrome', chromium.executablePath()].find(file => file && fs.existsSync(file));
    browser = await launchChromium(temp, {executablePath, args: ['--no-sandbox']});
    const context = await browser.newContext({viewport: SIZES[0]});
    const page = await context.newPage();
    page.setDefaultTimeout(20000);
    const errors = [];
    page.on('pageerror', error => errors.push(error.message));
    page.on('dialog', dialog => dialog.accept());
    // Only the launch link lets a tab in: no copied secret, as a real browser.
    await first.open(page, {copy: false});
    await state(page, async text => { await Editor.openProject(new File([text], 'engine.splice.json')); },
      JSON.stringify({name: 'Engine test', width: 1280, height: 720, fps: 25,
        media: [{id: 'ridge', name: 'Ridge', src: 'assets/ridge.mp4', type: 'video', duration: 9}], clips: [shot('a', 0, 6)]}));
    await state(page, () => { Editor.select('a'); Editor.seek(2); Editor.split(); });
    await page.waitForFunction(() => /Draft saved locally/.test(document.getElementById('session-status').textContent));
    const count = () => state(page, () => Editor.get().project.clips.length);
    assert.equal(await count(), 2);

    // 1. Requests refused for a moment: stopped, then the same engine is back.
    await page.route('**/api/ping', route => route.abort('connectionrefused'));
    await state(page, () => SpliceEngine.check());
    await page.waitForSelector('.engine-banner');
    assert.match(await page.locator('.engine-banner').textContent(), /Splice’s engine stopped — reconnecting…/);
    await state(page, () => { document.activeElement?.blur?.(); Editor.seek(1); });
    await page.keyboard.press('s');
    await page.keyboard.press('Control+z');
    assert.equal(await count(), 2, 'no edit, no undo while stopped');
    assert.match(await state(page, () => document.querySelector('.toast')?.textContent || ''), /engine stopped/);
    const refused = await state(page, () => { try { Editor.editProject(p => { p.clips = []; }); return ''; } catch (error) { return error.message; } });
    assert.match(refused, /engine stopped, so edits are paused/);
    await page.unroute('**/api/ping');
    await page.waitForSelector('.engine-banner', {state: 'detached', timeout: 15000});
    assert.equal(await state(page, () => Editor.editBlocked()), null);
    assert.match(await state(page, () => document.querySelector('.toast')?.textContent || ''), /engine is back/);
    await state(page, () => { Editor.select(Editor.get().project.clips[1].id); Editor.seek(4); Editor.split(); });
    assert.equal(await count(), 3, 'editing resumed');
    await page.waitForFunction(() => /Draft saved locally/.test(document.getElementById('session-status').textContent));

    // 2. The server is killed.
    const firstPid = first.process.pid;
    const exited = new Promise(resolve => first.process.once('exit', resolve));
    process.kill(firstPid, 'SIGKILL');
    await exited;
    assert.ok(!alive(firstPid), 'the killed server is gone');
    await page.waitForSelector('.engine-banner:not(.is-back)', {timeout: 15000});
    assert.equal(await state(page, () => SpliceEngine.state()), 'stopped');
    await state(page, () => document.activeElement?.blur?.());
    await page.keyboard.press('s');
    assert.equal(await count(), 3, 'no edit while the engine is down');
    assert.ok(await state(page, () => document.body.classList.contains('engine-stopped')));
    await captureAll(page, 'engine-stopped');
    first = null;

    // 3. A new server on the same port.
    second = await startSplice({root, env, port});
    await page.waitForSelector('.engine-banner.is-back', {timeout: 20000});
    assert.match(await page.locator('.engine-banner').textContent(), /Splice’s engine restarted/);
    assert.ok(await state(page, () => !!Editor.editBlocked()), 'still refusing edits until it reconnects');
    await captureAll(page, 'engine-restarted');
    // A link to another server, or no launch code, is refused here.
    await page.locator('.engine-reconnect input').fill(`http://127.0.0.1:${port + 1}/?launch=${'x'.repeat(43)}`);
    await page.locator('.engine-reconnect button').click();
    assert.match(await page.locator('.engine-banner .engine-status').textContent(), /not this Splice’s launch link/);
    await page.locator('.engine-reconnect input').fill(second.launchUrl);
    // The address before and after is the same: wait for a new document, not a URL.
    await state(page, () => { window.__beforeReconnect = true; });
    await page.locator('.engine-reconnect button').click();
    await page.waitForFunction(() => !window.__beforeReconnect && window.SpliceSession?.ready, null, {timeout: 20000});
    await state(page, () => SpliceSession.ready);
    await page.waitForFunction(() => Editor.get().project.name === 'Engine test' && Editor.get().project.clips.length === 3, null, {timeout: 20000});
    assert.equal(await state(page, () => Editor.editBlocked()), null);
    assert.equal(await page.locator('.engine-banner').count(), 0);
    assert.equal(await state(page, async () => (await fetch('/api/ping')).status), 200, 'the new page secret works');
    await state(page, () => { Editor.select(Editor.get().project.clips[0].id); Editor.seek(1); Editor.split(); });
    assert.equal(await count(), 4, 'editing works after reconnecting');
    assert.deepEqual(errors, []);
    console.log(`Engine stopped: refused requests and a killed server (PID ${firstPid}) show the banner and block edits; ` +
      'the same engine back resumes; a new one on the same port reconnects by its launch link with the draft (3 clips) intact.');
  } finally {
    await browser?.close().catch(() => {});
    await stopByPid(first);
    await stopByPid(second);
    fs.rmSync(temp, {recursive: true, force: true});
  }
}
main().catch(error => { console.error(error); process.exitCode = 1; });
