/* Background ingest in the editor: linking camera originals returns at once (Cancel stays
   available), clips are editable immediately, a picture the browser cannot decode shows a
   "building proxy" notice, the Media panel shows per-file progress with cancel and retry, the
   queue dialog cancels all and sets the concurrency, and the proxy swaps in without disturbing
   any edit, the selection, the playhead or undo. Proxy encodes run at real time here (an FFmpeg
   wrapper adds -re to them only), so they are slow enough to watch. */
const assert = require('node:assert/strict');
const {execFileSync} = require('node:child_process');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const {chromium} = require('playwright-core');
const {startSplice} = require('./splice-server.cjs');
const {launchChromium} = require('./browser-harness.cjs');

const root = path.resolve(__dirname, '..');
const ffmpegPath = execFileSync('sh', ['-c', 'command -v ffmpeg'], {encoding: 'utf8'}).trim();
const ffprobePath = execFileSync('sh', ['-c', 'command -v ffprobe'], {encoding: 'utf8'}).trim();
const make = (file, seconds, video) => execFileSync('ffmpeg', ['-nostdin', '-v', 'error', '-y', '-f', 'lavfi',
  '-i', `testsrc2=s=640x360:r=25:d=${seconds}`, '-f', 'lavfi', '-i', `sine=f=440:r=48000:d=${seconds}`, ...video,
  '-c:a', 'pcm_s16le', '-shortest', file], {timeout: 120000});

async function main() {
  const temp = fs.mkdtempSync(path.join(os.tmpdir(), 'splice-ingest-flow-'));
  const card = path.join(temp, 'CARD_A'), tools = path.join(temp, 'tools');
  fs.mkdirSync(card, {recursive: true}); fs.mkdirSync(tools);
  fs.writeFileSync(path.join(tools, 'ffmpeg'), `#!/bin/sh
case "$*" in *"/.ingest-"*) first=$1; shift; set -- "$first" -re "$@";; esac
exec "${ffmpegPath}" "$@"
`, {mode: 0o755});
  fs.symlinkSync(ffprobePath, path.join(tools, 'ffprobe'));
  make(path.join(card, 'A001_PRORES.mov'), 12, ['-c:v', 'prores_ks', '-profile:v', '0']);
  make(path.join(card, 'A002_PRORES.mov'), 40, ['-c:v', 'prores_ks', '-profile:v', '0']);
  make(path.join(card, 'B001_H264.mov'), 4, ['-c:v', 'libx264', '-preset', 'ultrafast', '-pix_fmt', 'yuv420p']);
  const splice = await startSplice({root, env: {HOME: temp, XDG_DATA_HOME: temp, SPLICE_DATA_DIR: path.join(temp, 'data'),
                                                SPLICE_FFMPEG_DIR: tools}});
  let browser;
  try {
    const executablePath = [process.env.SPLICE_CHROME, '/opt/google/chrome/chrome', '/usr/bin/chromium', '/usr/bin/google-chrome',
      chromium.executablePath()].find(p => p && fs.existsSync(p));
    assert.ok(executablePath, 'Install Chromium or set SPLICE_CHROME');
    browser = await launchChromium(temp, {executablePath, args: ['--no-sandbox', '--autoplay-policy=no-user-gesture-required']});
    const page = await (await browser.newContext({viewport: {width: 1440, height: 960}})).newPage();
    page.setDefaultTimeout(20000);
    const errors = [];
    page.on('pageerror', e => errors.push(e.message));
    page.on('dialog', d => d.accept());
    await splice.open(page);
    await page.evaluate(() => SpliceSession.newProject({name: 'Ingest', width: 1280, height: 720, fps: 25}));
    const media = () => page.evaluate(() => Editor.get().project.media.map(m => ({id: m.id, name: m.name, src: m.src,
      originalSrc: m.originalSrc, proxyPending: !!m.proxyPending, browserPlayable: m.browserPlayable})));

    const openPicker = async () => {
      await page.locator('.file-menu summary').click();
      await page.locator('#link-media').click();
      await page.locator('#link-location').fill(card);
      await page.locator('#link-location').press('Enter');
      await page.locator('#link-entries label').first().waitFor();
    };
    const choose = async names => { for (const name of names) await page.locator('#link-entries label', {hasText: name}).locator('input').check(); };

    // 1. Cancel stays available while linking, and stops it.
    const baseline = (await media()).length;
    await page.route('**/api/media/link', async route => { await new Promise(r => setTimeout(r, 1500)); await route.continue().catch(() => {}); });
    await openPicker();
    await choose(['A001_PRORES.mov']);
    await page.locator('#link-import').click();
    assert.equal(await page.locator('#link-cancel').isDisabled(), false, 'Cancel is enabled while linking');
    assert.equal(await page.locator('#link-import').isDisabled(), true);
    await page.locator('#link-cancel').click();
    await page.locator('dialog.splice-link').waitFor({state: 'detached'});
    await page.waitForTimeout(1800);
    assert.equal((await media()).length, baseline, 'a cancelled link adds nothing');
    await page.unroute('**/api/media/link');

    // 2. Linking is metadata only: the dialog closes at once and the clips are in the bin.
    await openPicker();
    await choose(['A001_PRORES.mov', 'B001_H264.mov']);
    const started = Date.now();
    await page.locator('#link-import').click();
    await page.locator('dialog.splice-link').waitFor({state: 'detached'});
    const linkMs = Date.now() - started;
    assert.ok(linkMs < 2000, `linking took ${linkMs} ms`);
    let items = await media();
    const prores = items.find(m => m.name === 'A001_PRORES.mov'), h264 = items.find(m => m.name === 'B001_H264.mov');
    assert.equal(prores.proxyPending, true);
    assert.equal(prores.src, prores.originalSrc, 'the original is the source until the proxy is ready');
    assert.equal(prores.browserPlayable, false);
    assert.equal(h264.proxyPending, false, 'an H.264 MOV plays as it is: no proxy');
    assert.equal(h264.src, h264.originalSrc);

    // 3. The Media panel shows the proxy's progress.
    const badge = page.locator(`[data-media="${prores.id}"] .proxy-badge`);
    await badge.waitFor();
    await page.waitForFunction(id => /Proxy \d+%/.test(document.querySelector(`[data-media="${id}"] .proxy-badge`)?.textContent || ''), prores.id);
    assert.equal(await page.locator(`[data-media="${h264.id}"] .proxy-badge`).count(), 0);
    await page.locator('#proxy-queue', {hasText: 'Proxies 1'}).waitFor();

    // 4. Edit at once: place, trim, move, select; the monitor says the picture is coming.
    const edited = await page.evaluate(({id, other}) => {
      Editor.addToTimeline(id, {start: 0, track: 1});
      Editor.addToTimeline(other, {start: 13, track: 1});
      const clip = Editor.get().project.clips.find(c => c.mediaId === id && c.type === 'video');
      Editor.updateClip(clip.id, {duration: 5});
      Editor.select(clip.id);
      Editor.seek(2);
      return clip.id;
    }, {id: prores.id, other: h264.id});
    await page.locator('#proxy-placeholder').waitFor({state: 'visible'});
    assert.match(await page.locator('#proxy-placeholder').innerText(), /Building proxy for A001_PRORES\.mov/);
    await page.evaluate(() => Editor.seek(14));  // the H.264 MOV plays its original: no notice
    await page.locator('#proxy-placeholder').waitFor({state: 'hidden'});
    await page.waitForFunction(() => Editor.get().video?.readyState >= 2 && Editor.get().video.videoWidth > 0);
    await page.evaluate(() => Editor.seek(2));
    const snapshot = () => page.evaluate(() => {
      const state = Editor.get();
      return {clips: state.project.clips, selectedId: state.selectedId, time: state.time, name: state.project.name};
    });
    const before = await snapshot();
    assert.equal(before.clips.find(c => c.id === edited).duration, 5);

    // 5. The proxy swaps in by itself: nothing else changes, and undo still undoes the trim.
    await page.waitForFunction(id => !Editor.get().project.media.find(m => m.id === id).proxyPending, prores.id, {timeout: 60000});
    const after = await snapshot();
    assert.deepEqual(after, before, 'the swap left clips, selection and playhead alone');
    items = await media();
    const swapped = items.find(m => m.id === prores.id);
    assert.match(swapped.src, /^\/media\/[a-f0-9]{32}\/edit\.mp4$/);
    assert.equal(swapped.originalSrc, prores.originalSrc);
    await page.locator('#proxy-placeholder').waitFor({state: 'hidden'});
    await page.waitForFunction(() => Editor.get().video?.readyState >= 2 && Editor.get().video.videoWidth > 0);
    assert.equal(await badge.count(), 0, 'the badge goes once the proxy is in');
    await page.evaluate(() => Editor.undo());
    const undone = await page.evaluate(id => Editor.get().project.clips.find(c => c.id === id)?.duration, edited);
    assert.notEqual(undone, 5, 'undo reverts the trim (the swap is not an undo step)');
    await page.waitForFunction(id => {
      const item = Editor.get().project.media.find(m => m.id === id);
      return !item.proxyPending && item.src.endsWith('/edit.mp4');
    }, prores.id);

    // 6. Cancel one, retry it, cancel all from the queue, and set the concurrency.
    await openPicker();
    await choose(['A002_PRORES.mov']);
    await page.locator('#link-import').click();
    await page.locator('dialog.splice-link').waitFor({state: 'detached'});
    const long = (await media()).find(m => m.name === 'A002_PRORES.mov');
    const longBadge = page.locator(`[data-media="${long.id}"] .proxy-badge`);
    await page.waitForFunction(id => /Proxy \d+%/.test(document.querySelector(`[data-media="${id}"] .proxy-badge`)?.textContent || ''), long.id);
    await longBadge.locator('.proxy-action', {hasText: '×'}).click();
    await page.waitForFunction(id => /cancelled/.test(document.querySelector(`[data-media="${id}"] .proxy-badge`)?.textContent || ''), long.id);
    assert.equal((await page.evaluate(() => Editor.get().selectedId)), before.selectedId, 'the badge buttons do not select the card');
    await longBadge.locator('.proxy-action', {hasText: '↻'}).click();
    await page.waitForFunction(id => /Proxy (queued|\d+%)/.test(document.querySelector(`[data-media="${id}"] .proxy-badge`)?.textContent || ''), long.id);
    await page.locator('#proxy-queue').click();
    const queue = page.locator('dialog.splice-proxies');
    await queue.locator('.proxy-row[data-state=running]').waitFor();
    await queue.locator('#ingest-concurrency').fill('2');
    await queue.locator('#ingest-concurrency').dispatchEvent('change');
    await queue.locator('.link-message', {hasText: 'Up to 2 at once'}).waitFor();
    await queue.locator('#proxy-cancel-all').click();
    await queue.locator('.proxy-row[data-state=cancelled]').waitFor();
    assert.equal(await queue.locator('.proxy-row[data-state=running]').count(), 0);
    await queue.locator('#proxy-retry-failed:not([disabled])').waitFor();
    await queue.locator('button', {hasText: 'Close'}).click();
    const settings = await page.evaluate(async () => (await fetch('/api/ingest/settings')).json());
    assert.equal(settings.concurrency, 2);
    // The linked item that lost its proxy is still editable and exportable: nothing is offline.
    assert.equal((await media()).find(m => m.id === long.id).proxyPending, true);
    assert.deepEqual(errors, []);
    if (process.env.SPLICE_EVIDENCE_DIR) {
      fs.mkdirSync(process.env.SPLICE_EVIDENCE_DIR, {recursive: true});
      await page.screenshot({path: path.join(process.env.SPLICE_EVIDENCE_DIR, 'ingest-flow-end.png')});
    }
    console.log(`Linked in ${linkMs} ms, edited during the build, swapped the proxy in without changing any edit; cancel, retry, cancel all and concurrency work.`);
  } finally {
    await browser?.close();
    await splice.stop();
    fs.rmSync(temp, {recursive: true, force: true});
  }
}
main().catch(error => { console.error(error); process.exitCode = 1; });
