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
 *    While stopped, every way to change the project (in-place edits too: track state, marks, the
 *    name) is refused and changes nothing; the same calls edit once the engine is back.
 * 4. The stopped banner says the draft reopens on this address (port N) only, and its "Save a
 *    copy" downloads the draft without the engine. Another program on the port (a plain HTTP
 *    server, or one answering {"ok": true} to anything) is not the engine: editing stays blocked
 *    until a server proves it holds this launch's engine key.
 * Every server started here is stopped by its own PID and checked gone. Runs at 1440 × 900,
 * 1180 × 780 and 1024 × 640 for the screenshots (SPLICE_EVIDENCE_DIR). */
const assert = require('node:assert/strict');
const fs = require('node:fs');
const net = require('node:net');
const os = require('node:os');
const path = require('node:path');
const http = require('node:http');
const {spawn} = require('node:child_process');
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
const waitForPort = async port => {
  for (let i = 0; i < 100; i++) {
    const open = await new Promise(resolve => {
      const socket = net.connect(port, '127.0.0.1', () => { socket.destroy(); resolve(true); }).once('error', () => resolve(false));
    });
    if (open) return;
    await new Promise(resolve => setTimeout(resolve, 100));
  }
  throw new Error(`nothing listens on ${port}`);
};
const alive = pid => { try { process.kill(pid, 0); return true; } catch { return false; } };
async function stopByPid(server) {
  if (!server) return;
  const pid = server.process.pid;
  await server.stop().catch(() => {});
  if (alive(pid)) { try { process.kill(pid, 'SIGKILL'); } catch {} }
  for (let i = 0; i < 50 && alive(pid); i++) await new Promise(resolve => setTimeout(resolve, 100));
  assert.ok(!alive(pid), `server ${pid} is gone`);
}
// Calls that change the project, each valid here (two clips 0-2 s and 2-6 s of ridge, playhead at 1 s).
const MUTATORS = [
  ['editProject', "Editor.editProject(p => { p.clips[0].volume = 50; })"],
  ['updateClip', "Editor.updateClip(Editor.get().project.clips[0].id, {volume: 40})"],
  ['setClipSpeed', "Editor.setClipSpeed(Editor.get().project.clips[1].id, 2)"],
  ['trimEdge', "Editor.trimEdge(Editor.get().project.clips[1].id, 'end', 5)"],
  ['split', "Editor.select(Editor.get().project.clips[1].id); Editor.seek(3); Editor.split()"],
  ['deleteClips', "Editor.deleteClips([Editor.get().project.clips[1].id])"],
  ['toggleEnabled', "Editor.toggleEnabled([Editor.get().project.clips[0].id])"],
  ['addTitle', "Editor.seek(1); Editor.addTitle()"],
  ['setTrackState (in place)', "Editor.setTrackState(1, 'video', {locked: true})"],
  ['updateTrackMix (in place)', "Editor.updateTrackMix(-1, {gain: 80})"],
  ['setTrackAutomation (in place)', "Editor.setTrackAutomation(-1, 'volume', [{time: 0, value: 80}, {time: 1, value: 60}])"],
  ['setMark (in place)', "Editor.seek(1); Editor.setMark('in')"],
  ['markClip (in place)', "Editor.markClip(Editor.get().project.clips[0].id)"],
  ['renameProject (in place)', "Editor.renameProject('Renamed while stopped')"],
  ['setTimecodeSettings', "Editor.setTimecodeSettings({startTimecode: '02:00:00:00'})"],
  ['setSourceSettings', "Editor.setSourceSettings('ridge', {sourceMarks: {in: 1, out: 2}})"],
  ['sequence marker (M)', "Editor.seek(1); SpliceMarkers.addSequence()"],
  ['clip marker (Alt+M)', "Editor.select(Editor.get().project.clips[0].id); Editor.seek(1); SpliceMarkers.addClip()"],
  ['swapSequence', "Editor.swapSequence(Editor.get().project)"],
];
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
    const context = await browser.newContext({viewport: SIZES[0], acceptDownloads: true});
    // No native file picker: "Save a copy" downloads, as in a browser without the File System Access API.
    await context.addInitScript(() => { window.showSaveFilePicker = undefined; window.showOpenFilePicker = undefined; });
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
    await page.route('**/api/ping?*', route => route.abort('connectionrefused'));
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
    // Every way to change the project, in-place edits included (they write the project without
    // editProject: track state, marks, the name, ...), is refused while stopped and leaves it as it was.
    const blocked = [];
    for (const [name, code] of MUTATORS) blocked.push(await page.evaluate(`(() => {
      const before = JSON.stringify(Editor.get().project), revision = Editor.get().revision;
      let error = '';
      try { ${code}; } catch (caught) { error = caught.message; }
      return {name: ${JSON.stringify(name)}, error, changed: JSON.stringify(Editor.get().project) !== before || Editor.get().revision !== revision};
    })()`));
    for (const entry of blocked) {
      assert.ok(!entry.changed, `${entry.name} changed the project while the engine was stopped`);
      assert.match(entry.error, /engine stopped, so edits are paused/, `${entry.name} is refused with the banner's reason`);
    }
    await page.unroute('**/api/ping?*');
    await page.waitForSelector('.engine-banner', {state: 'detached', timeout: 15000});
    assert.equal(await state(page, () => Editor.editBlocked()), null);
    assert.match(await state(page, () => document.querySelector('.toast')?.textContent || ''), /engine is back/);
    // The same calls do change the project once the engine is back (so each one above reached a
    // real edit and was refused, not skipped), each one undo step.
    const allowed = [];
    for (const [name, code] of MUTATORS.filter(([name]) => name !== 'swapSequence')) allowed.push(await page.evaluate(`(() => {
      const before = JSON.stringify(Editor.get().project);
      let error = '';
      try { ${code}; } catch (caught) { error = caught.message; }
      const changed = JSON.stringify(Editor.get().project) !== before;
      Editor.undo();
      return {name: ${JSON.stringify(name)}, error, changed, restored: JSON.stringify(Editor.get().project) === before};
    })()`));
    for (const entry of allowed) assert.ok(entry.changed && entry.restored && !entry.error, `${entry.name} edits when running: ${JSON.stringify(entry)}`);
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
    // The stopped banner tells the truth about the draft: it reopens on this address only, and a
    // copy (which needs no engine) can be saved from the banner.
    const stoppedText = await page.locator('.engine-banner').textContent();
    assert.match(stoppedText, new RegExp(`start Splice again on this address \\(port ${port}\\)`));
    assert.match(stoppedText, /Editing, exports and Premiere saves are paused/);
    assert.doesNotMatch(stoppedText, /saving and exports are paused/);
    const copy = page.waitForEvent('download', {timeout: 20000});
    await page.locator('.engine-banner .engine-save-copy').click();
    const saved = await copy;
    assert.match(saved.suggestedFilename(), /\.splice\.json$/);
    assert.equal(JSON.parse(fs.readFileSync(await saved.path(), 'utf8')).clips.length, 3, 'the copy holds the draft');
    await page.waitForFunction(() => /Copy saved/.test(document.querySelector('.engine-banner .engine-status')?.textContent || ''));

    // Another program on the port is not the engine coming back: a plain HTTP server (404 for
    // everything) and one that answers {"ok": true} to anything both leave editing blocked.
    const foreign = spawn('python3', ['-m', 'http.server', String(port), '--bind', '127.0.0.1'], {cwd: temp, stdio: 'ignore'});
    try {
      await waitForPort(port);
      assert.equal(await state(page, () => SpliceEngine.check()), 'foreign');
      assert.ok(await state(page, () => !!Editor.editBlocked()), 'still blocked with a foreign server on the port');
      assert.match(await page.locator('.engine-banner').textContent(), new RegExp(`Another program is answering on port ${port}`));
    } finally {
      foreign.kill('SIGKILL');
      await new Promise(resolve => foreign.exitCode !== null || foreign.signalCode ? resolve() : foreign.once('exit', resolve));
      assert.ok(!alive(foreign.pid), `foreign server ${foreign.pid} is gone`);
    }
    const imposter = http.createServer((request, response) => {
      response.writeHead(200, {'Content-Type': 'application/json'});
      response.end(JSON.stringify({ok: true, proof: 'x'.repeat(43)}));
    });
    await new Promise(resolve => imposter.listen(port, '127.0.0.1', resolve));
    try {
      assert.equal(await state(page, () => SpliceEngine.check()), 'foreign');
      assert.ok(await state(page, () => !!Editor.editBlocked()), 'an {"ok": true} answer without the proof is not the engine');
      await state(page, () => document.activeElement?.blur?.());
      await page.keyboard.press('s');
      assert.equal(await count(), 3, 'no edit with an imposter on the port');
    } finally { await new Promise(resolve => imposter.close(resolve)); }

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
    assert.equal(await state(page, async () => (await fetch('/api/ping?nonce=' + 'n'.repeat(20))).status), 200, 'the new page secret works');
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
