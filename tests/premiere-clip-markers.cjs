/* Saving a Premiere project never drops clip markers silently.
 *
 * A Premiere project has no clip markers. Alt+M adds two on a clip, then Ctrl+S (Save Premiere
 * project) asks first, saying how many will not be kept:
 * 1. "Save anyway": the .prproj is written, the "saved" message says 2 clip markers were not kept,
 *    and the project opened again from that file lists the loss among its compatibility notes.
 * 2. "Convert to sequence markers" (one undo step): they become sequence markers on the frames
 *    where they showed (a range keeps its length), the .prproj keeps them, and it reopens with no
 *    loss note.
 * 3. "Save working project…" writes a .splice.json that keeps the clip markers as they are.
 * 4. Cancel writes nothing.
 * Real keys, real downloads, real reopen through the Open project input. */
const assert = require('node:assert/strict');
const fs = require('node:fs');
const net = require('node:net');
const os = require('node:os');
const path = require('node:path');
const {chromium} = require('playwright-core');
const {startSplice} = require('./splice-server.cjs');
const {root, launchChromium} = require('./browser-harness.cjs');

const evidence = process.env.SPLICE_EVIDENCE_DIR;
const FPS = 25;
const state = (page, fn, arg) => page.evaluate(fn, arg);
const alive = pid => { try { process.kill(pid, 0); return true; } catch { return false; } };
const freePort = async () => {
  for (;;) {
    const port = await new Promise((resolve, reject) => {
      const server = net.createServer().once('error', reject).listen(0, '127.0.0.1', () => {
        const {port} = server.address(); server.close(() => resolve(port));
      });
    });
    if (port !== 47834) return port;
  }
};
const shot = (id, mediaId, start, duration, extra = {}) => ({id, mediaId, type: 'video', track: 1, start: start / FPS, duration: duration / FPS,
  in: 0, color: {}, volume: 100, transition: 'none', title: '', embeddedAudio: false, ...extra});
const PROJECT = JSON.stringify({name: 'Clip markers', width: 1280, height: 720, fps: FPS,
  media: [{id: 'ridge', name: 'Ridge', src: 'assets/ridge.mp4', type: 'video', duration: 9},
          {id: 'valley', name: 'Valley', src: 'assets/valley.mp4', type: 'video', duration: 9}],
  clips: [shot('a', 'ridge', 0, 100), shot('b', 'valley', 100, 100, {in: 1, speed: 2})],
  markers: [{id: 'seq', name: 'Act one', time: 10 / FPS, color: 'green'}]});

async function main() {
  const temp = fs.mkdtempSync(path.join(process.env.SPLICE_TEST_SCRATCH || os.tmpdir(), 'splice-clipmarkers-'));
  let server = null, browser = null;
  try {
    server = await startSplice({root, env: {HOME: temp, XDG_DATA_HOME: temp}, port: await freePort()});
    const executablePath = [process.env.SPLICE_CHROME, '/opt/google/chrome/chrome', '/usr/bin/chromium',
      '/usr/bin/google-chrome', chromium.executablePath()].find(file => file && fs.existsSync(file));
    browser = await launchChromium(temp, {executablePath, args: ['--no-sandbox']});
    const context = await browser.newContext({viewport: {width: 1440, height: 900}, acceptDownloads: true});
    // No native file picker: a save downloads, as in a browser without the File System Access API.
    await context.addInitScript(() => { window.showSaveFilePicker = undefined; window.showOpenFilePicker = undefined; });
    const page = await context.newPage();
    page.setDefaultTimeout(30000);
    const errors = [], browserDialogs = [];
    page.on('pageerror', error => errors.push(error.message));
    page.on('dialog', dialog => { browserDialogs.push(dialog.message()); dialog.accept(); });
    await server.open(page);
    await state(page, () => {
      window.seenToasts = [];
      new MutationObserver(() => {
        const text = document.querySelector('.toast')?.textContent;
        if (text && window.seenToasts.at(-1) !== text) window.seenToasts.push(text);
      }).observe(document.body, {childList: true, subtree: true, characterData: true});
    });
    const toastMatching = async pattern => {
      await page.waitForFunction(source => window.seenToasts.some(text => new RegExp(source).test(text)), pattern.source, {timeout: 60000});
      return state(page, source => window.seenToasts.find(text => new RegExp(source).test(text)), pattern.source);
    };

    async function fresh() {
      await state(page, async text => { await Editor.openProject(new File([text], 'clip-markers.splice.json')); }, PROJECT);
      // Alt+M on clip a at frame 40, and on the 200 % clip b at frame 130 (source frame 1 s + 60).
      for (const [clip, frame] of [['a', 40], ['b', 130]]) {
        await state(page, ({clip, frame, fps}) => { Editor.select(clip); Editor.seek(frame / fps); }, {clip, frame, fps: FPS});
        await page.locator('body').focus().catch(() => {});
        await state(page, () => document.activeElement?.blur?.());
        await page.keyboard.press('Alt+m');
      }
      // The marker on a is a 10-frame range.
      await state(page, () => {
        const marker = Editor.get().project.clips.find(clip => clip.id === 'a').markers[0];
        SpliceMarkers.update(marker.id, {duration: 10 / Editor.get().project.fps});
      });
      const counts = await state(page, () => Editor.get().project.clips.map(clip => (clip.markers || []).length));
      assert.deepEqual(counts, [1, 1], 'Alt+M added one clip marker on each clip');
      await state(page, () => { window.seenToasts = []; });
    }
    const lossDialog = page.locator('dialog.splice-marker-loss');
    async function ctrlS() {
      await state(page, () => document.activeElement?.blur?.());
      await page.keyboard.press('Control+s');
      await lossDialog.waitFor();
      assert.equal(await lossDialog.locator('h2').textContent(), '2 clip markers will not be kept');
    }
    async function reopen(file, name) {
      await state(page, () => { window.seenToasts = []; });
      await page.locator('#project-input').setInputFiles({name, mimeType: 'application/octet-stream', buffer: fs.readFileSync(file)});
      await page.waitForFunction(() => window.seenToasts.some(text => /^Project opened/.test(text)), null, {timeout: 60000})
        .catch(async error => { throw new Error(error.message + ' toasts: ' + JSON.stringify(await state(page, () => window.seenToasts))); });
      return state(page, () => ({project: Editor.get().project, notes: SpliceDialogs.compatibility(Editor.get().project),
        toast: window.seenToasts.find(text => /^Project opened/.test(text))}));
    }

    // 1. Save anyway.
    await fresh();
    await ctrlS();
    if (evidence) { fs.mkdirSync(evidence, {recursive: true}); await page.screenshot({path: path.join(evidence, 'clip-marker-loss-dialog.png')}); }
    let download = page.waitForEvent('download', {timeout: 60000});
    await lossDialog.locator('[data-choice=anyway]').click();
    const anyway = await (await download).path();
    const saved = await toastMatching(/^Project saved/);
    assert.equal(saved, 'Project saved. 2 clip markers were not kept: a Premiere project has no clip markers (a working project keeps them).');
    assert.equal(await state(page, () => Editor.get().project.clips.reduce((n, clip) => n + (clip.markers || []).length, 0)), 2,
      'saving anyway leaves the editor project as it was');
    let back = await reopen(anyway, 'Anyway.prproj');
    assert.deepEqual(back.project.clips.map(clip => (clip.markers || []).length), [0, 0]);
    assert.ok(back.notes.includes('When Splice saved this Premiere project, 2 clip markers were not kept: a Premiere project has no clip markers. ' +
      'A Splice working project keeps them.'), JSON.stringify(back.notes));
    assert.match(back.toast, /compatibility note/);
    console.log(`Save anyway: "${saved}"; reopened with the note.`);

    // 2. Convert to sequence markers.
    await fresh();
    await ctrlS();
    download = page.waitForEvent('download', {timeout: 60000});
    await lossDialog.locator('[data-choice=convert]').click();
    const converted = await (await download).path();
    assert.equal(await toastMatching(/^Project saved/), 'Project saved. 2 clip markers were converted to sequence markers.');
    const after = await state(page, () => Editor.get().project);
    const frames = list => list.map(marker => [marker.name, Math.round(marker.time * FPS), Math.round((marker.duration || 0) * FPS)]);
    // a: frame 40, a 10-frame source range at 100 %: 10 timeline frames. b at frame 130.
    assert.deepEqual(frames(after.markers), [['Act one', 10, 0], ['Marker 1', 40, 10], ['Marker 2', 130, 0]]);
    assert.deepEqual(after.clips.map(clip => clip.markers || []), [[], []]);
    back = await reopen(converted, 'Converted.prproj');
    assert.deepEqual(frames(back.project.markers), [['Act one', 10, 0], ['Marker 1', 40, 10], ['Marker 2', 130, 0]]);
    assert.ok(!back.notes.some(note => /clip marker/.test(note)), JSON.stringify(back.notes));
    // One undo step brings the clip markers back.
    await state(page, async text => { await Editor.openProject(new File([text], 'clip-markers.splice.json')); }, PROJECT);
    console.log('Convert: sequence markers at frames 40 (10-frame range) and 130, kept in the .prproj.');

    // 3. Save working project keeps them.
    await fresh();
    await ctrlS();
    download = page.waitForEvent('download', {timeout: 60000});
    await lossDialog.locator('[data-choice=working]').click();
    const working = await download;
    assert.match(working.suggestedFilename(), /\.splice\.json$/);
    const json = JSON.parse(fs.readFileSync(await working.path(), 'utf8'));
    assert.deepEqual(json.clips.map(clip => (clip.markers || []).length), [1, 1]);
    console.log('Save working project: both clip markers kept.');

    // 4. Cancel writes nothing (and undo of a convert is one step).
    await fresh();
    await ctrlS();
    let downloads = 0;
    page.on('download', () => downloads++);
    await lossDialog.locator('button', {hasText: 'Cancel'}).click();
    await page.waitForTimeout(800);
    assert.equal(downloads, 0);
    assert.equal(await lossDialog.count(), 0);
    assert.deepEqual(browserDialogs, []);
    assert.deepEqual(errors, []);
    console.log('Cancel: nothing written.');
  } finally {
    await browser?.close().catch(() => {});
    if (server) {
      const pid = server.process.pid;
      await server.stop().catch(() => {});
      if (alive(pid)) { try { process.kill(pid, 'SIGKILL'); } catch {} }
      for (let i = 0; i < 50 && alive(pid); i++) await new Promise(resolve => setTimeout(resolve, 100));
      assert.ok(!alive(pid), `server ${pid} is gone`);
    }
    fs.rmSync(temp, {recursive: true, force: true});
  }
}

main().then(() => console.log('Premiere save: clip markers are never dropped silently.'), error => { console.error(error); process.exitCode = 1; });
