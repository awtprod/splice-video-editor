/* Camera RAW in the background proxy queue, in the real editor:

   1. Linking a .braw reads its metadata only: the clip is in the bin at once, with no decode. Its
      proxy is decoded by the queue with per-file progress on the media card, while the program
      monitor and the Source monitor show their waiting pictures and no <video> or <audio> is ever
      given the RAW original. The proxy then swaps in.
   2. Changing the clip's RAW settings in the Inspector queues a proxy with the new settings and
      shows its progress; changing them again before it is ready cancels the stale one. The
      monitor then plays the proxy of the latest settings.
   3. Ten changes in one task (each before the queue has answered the one before) leave exactly
      one live job, for the latest settings.
   4. Undo back onto settings whose proxy was cancelled (superseded while it decoded) decodes them
      again, and the monitor plays them.
   5. Nothing asks the server to decode RAW in a request (/api/raw/preview, /api/media/proxy).

   The RAW decoder is a stand-in speaking Splice's decoder contract, slowed to a fixed time per
   frame so each decode stays in progress long enough to watch. */
const assert = require('node:assert/strict');
const {execFileSync} = require('node:child_process');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const {chromium} = require('playwright-core');
const {startSplice} = require('./splice-server.cjs');
const {launchChromium} = require('./browser-harness.cjs');

const root = path.resolve(__dirname, '..');
const DECODER = `#!${execFileSync('sh', ['-c', 'command -v python3'], {encoding: 'utf8'}).trim()}
import argparse, json, os, signal, struct, sys, time
signal.signal(signal.SIGPIPE, signal.SIG_IGN)
parser = argparse.ArgumentParser()
for name in ('--input', '--pix-fmt', '--decode-using', '--colorspace', '--gamma', '--quality', '--output'):
    parser.add_argument(name)
for name in ('--width', '--height', '--start-frame', '--frames', '--iso', '--kelvin', '--highlight-recovery'):
    parser.add_argument(name, type=int, default=0)
for name in ('--exposure', '--tint'):
    parser.add_argument(name, type=float, default=0.0)
args = parser.parse_args()
folder = os.path.dirname(os.path.abspath(__file__))
delay = float(open(os.path.join(folder, 'delay')).read())
level = max(0, min(65535, int(16384 * 2 ** args.exposure)))
frame = struct.pack('<HHH', level, level, level) * (args.width * args.height)
for index in range(args.frames):
    try:
        sys.stdout.buffer.write(frame)
        sys.stdout.buffer.flush()
    except OSError:
        pass
    time.sleep(delay)
`;

// Runs before the app's scripts: every URL any <video> or <audio> is given, and their currentSrc.
function probe() {
  const unsign = value => String(value || '').replace(/[?&]splice-exp=\d+&splice-sig=[A-Za-z0-9_-]+/, '');
  const local = value => { try { return new URL(unsign(value), location.href).pathname; } catch { return ''; } };
  const seen = window.__mediaUrls = [];
  const elements = new Set();
  const record = (element, value) => {
    if (!(element instanceof HTMLMediaElement)) return;
    elements.add(element);
    seen.push(local(value));
  };
  const property = Object.getOwnPropertyDescriptor(HTMLMediaElement.prototype, 'src');
  Object.defineProperty(HTMLMediaElement.prototype, 'src', {...property, set(value) { record(this, value); property.set.call(this, value); }});
  const setAttribute = Element.prototype.setAttribute;
  Element.prototype.setAttribute = function (name, value) {
    if (String(name).toLowerCase() === 'src') record(this, value);
    return setAttribute.call(this, name, value);
  };
  setInterval(() => {
    for (const element of [...elements, ...document.querySelectorAll('video, audio')]) if (element.currentSrc) seen.push(local(element.currentSrc));
    if (seen.length > 20000) seen.splice(0, 10000);
  }, 50);
}

async function main() {
  const temp = fs.mkdtempSync(path.join(os.tmpdir(), 'splice-raw-ingest-'));
  const card = path.join(temp, 'CARD'), tools = path.join(temp, 'decoder');
  fs.mkdirSync(card, {recursive: true}); fs.mkdirSync(tools);
  const decoder = path.join(tools, 'splice-braw-decode');
  fs.writeFileSync(decoder, DECODER, {mode: 0o755});
  const delay = seconds => fs.writeFileSync(path.join(tools, 'delay'), String(seconds));
  delay(0.03);
  execFileSync('python3', ['-c', [
    'import sys', 'from pathlib import Path', 'sys.path.insert(0, sys.argv[1])', 'from tests import raw_fixtures',
    "raw_fixtures.write_synthetic_braw(Path(sys.argv[2]) / 'A001_C001.braw', width=64, height=36, fps=24, duration=8," +
    ' with_audio=True, with_sidecar=False)'].join('\n'), root, card], {timeout: 120000});
  const splice = await startSplice({root, env: {HOME: temp, XDG_DATA_HOME: temp, SPLICE_DATA_DIR: path.join(temp, 'data')}});
  let browser;
  try {
    const executablePath = [process.env.SPLICE_CHROME, '/opt/google/chrome/chrome', '/usr/bin/chromium', '/usr/bin/google-chrome',
      chromium.executablePath()].find(p => p && fs.existsSync(p));
    assert.ok(executablePath, 'Install Chromium or set SPLICE_CHROME');
    // The harness's launch freezes committed clips and media, so an in-place write throws here.
    browser = await launchChromium(temp, {executablePath, args: ['--no-sandbox', '--autoplay-policy=no-user-gesture-required']});
    const context = await browser.newContext({viewport: {width: 1440, height: 960}});
    await context.addInitScript(probe);
    const page = await context.newPage();
    page.setDefaultTimeout(30000);
    const errors = [], decodesInRequests = [];
    page.on('pageerror', e => errors.push(e.message));
    page.on('dialog', d => d.accept());
    page.on('request', request => {
      if (/\/api\/(raw\/preview|media\/proxy)\b/.test(request.url())) decodesInRequests.push(request.url());
    });
    await splice.open(page);
    assert.equal(await page.evaluate(() => window.SPLICE_FREEZE_COMMITTED), true, 'committed objects are frozen');
    const configured = await page.evaluate(async file => (await fetch('/api/raw/settings', {method: 'POST',
      headers: {'Content-Type': 'application/json'}, body: JSON.stringify({paths: {braw: file}})})).status, decoder);
    assert.equal(configured, 200);
    await page.evaluate(() => SpliceSession.newProject({name: 'RAW ingest', width: 1280, height: 720, fps: 24}));

    // 1. Link: metadata only, then the queue decodes the proxy with progress on the media card.
    const started = Date.now();
    await page.evaluate(file => Editor.addMedia([{name: 'A001_C001.braw', splicePath: file, webkitRelativePath: ''}]),
      path.join(card, 'A001_C001.braw'));
    const linkedMs = Date.now() - started;
    const item = await page.evaluate(() => {
      const m = Editor.get().project.media.find(entry => entry.name === 'A001_C001.braw');
      return {id: m.id, src: m.src, originalSrc: m.originalSrc, pending: !!m.proxyPending, raw: m.raw, decoder: m.rawDecoderAvailable};
    });
    assert.ok(item.raw && item.pending && item.src === item.originalSrc, JSON.stringify(item));
    assert.equal(item.decoder, true);
    assert.ok(linkedMs < 5000, `linking took ${linkedMs} ms`);
    await page.evaluate(id => { Editor.addToTimeline(id, {start: 0, track: 1}); Editor.seek(1); }, item.id);
    await page.locator('#proxy-placeholder').waitFor({state: 'visible'});
    await page.evaluate(id => SpliceSource.open(id), item.id);
    await page.locator('.source-stage.waiting .source-waiting').waitFor({state: 'visible'});
    await page.waitForFunction(() => /Proxy [1-9]\d?%/.test(document.querySelector('#library-body .proxy-badge')?.textContent || ''),
      null, {timeout: 30000});
    const badge = await page.locator('#library-body .proxy-badge .proxy-label').textContent();
    await page.waitForFunction(id => {
      const m = Editor.get().project.media.find(entry => entry.id === id);
      return m && !m.proxyPending && /\/edit\.mp4$/.test(m.src);
    }, item.id, {timeout: 60000});
    await page.locator('#proxy-placeholder').waitFor({state: 'hidden'});
    await page.locator('.source-stage:not(.waiting)').waitFor();
    const loadedOriginal = await page.evaluate(original => window.__mediaUrls.filter(url => url === original).length, item.originalSrc);
    assert.equal(loadedOriginal, 0, 'a <video> or <audio> was given the RAW original');

    // 2. New RAW settings: a fresh proxy, the stale one cancelled.
    const clipId = await page.evaluate(() => Editor.get().project.clips[0].id);
    await page.evaluate(id => Editor.select(id), clipId);
    await page.locator('[data-raw-panel]').waitFor();
    const setExposure = async value => {
      await page.locator('[data-raw-field="exposure"]').fill(String(value));
      await page.locator('[data-raw-field="exposure"]').dispatchEvent('change');
    };
    delay(0.05);
    await setExposure(1);
    const first = await page.waitForFunction(() => {
      const state = Editor.get(), clip = state.project.clips[0];
      const job = SpliceMedia.rawPreviewStatus(state.project.media.find(m => m.id === clip.mediaId), clip.rawSettings);
      return job?.id && job.progress > 0 && job.pending ? job.id : false;
    }, null, {timeout: 30000}).then(h => h.jsonValue());
    await page.waitForFunction(() => /Decoding Camera RAW preview · \d+%/.test(document.querySelector('[data-raw-status]')?.textContent || ''),
      null, {timeout: 15000});
    delay(0);
    await setExposure(2);
    const jobs = async () => page.evaluate(async () => (await (await fetch('/api/ingest/jobs')).json()).jobs);
    const second = await page.waitForFunction(first => {
      const state = Editor.get(), clip = state.project.clips[0];
      const job = SpliceMedia.rawPreviewStatus(state.project.media.find(m => m.id === clip.mediaId), clip.rawSettings);
      return job?.id && job.id !== first && job.src ? job.src : false;
    }, first, {timeout: 60000}).then(h => h.jsonValue());
    const listed = await jobs();
    const stale = listed.find(job => job.id === first), fresh = listed.find(job => job.result === second);
    assert.equal(stale?.state, 'cancelled', JSON.stringify(stale));
    assert.equal(fresh?.state, 'ready', JSON.stringify(fresh));
    assert.equal(fresh.rawSettings.exposure, 2);
    assert.ok(fresh.preview);
    // The monitor plays the proxy of the latest settings.
    await page.evaluate(() => Editor.seek(2));
    await page.waitForFunction(src => [...document.querySelectorAll('video')].some(v => v.getAttribute('src') === src), second,
      {timeout: 30000});
    // The Proxies window lists the settings job with the others.
    await page.locator('#proxy-queue').click();
    const rows = await page.locator('#proxy-list .proxy-row .proxy-name').allInnerTexts();
    assert.ok(rows.some(text => /clip RAW settings/.test(text)), rows.join(' | '));
    await page.locator('dialog.splice-proxies button.primary').click();

    const previews = async () => (await jobs()).filter(job => job.preview);
    const live = list => list.filter(job => ['queued', 'running', 'cancelling'].includes(job.state));
    const clipExposure = () => page.evaluate(() => Editor.get().project.clips[0].rawSettings?.exposure);

    // 3. Ten changes in one task: every stale job is cancelled, even those whose id had not come
    //    back when the next change was made, so only the latest settings' job is left.
    delay(0.2);
    await page.evaluate(() => {
      const field = document.querySelector('[data-raw-field="exposure"]');
      for (let step = 1; step <= 10; step++) {
        field.value = (3 + step / 10).toFixed(1);
        field.dispatchEvent(new Event('change'));
      }
    });
    assert.equal(await clipExposure(), 4);
    const burstEnd = Date.now() + 20000;
    let burst = live(await previews());
    while (Date.now() < burstEnd && !(burst.length === 1 && burst[0].state !== 'cancelling')) {
      await page.waitForTimeout(200);
      burst = live(await previews());
    }
    await page.waitForTimeout(1500);  // and it stays that way: no stale job is queued late
    burst = live(await previews());
    assert.deepEqual(burst.map(job => job.rawSettings.exposure), [4],
      `live jobs after a burst of changes: ${JSON.stringify(burst.map(job => [job.state, job.rawSettings.exposure]))}`);

    // 4. Undo onto cancelled settings: 2.5 decodes, 2.6 replaces it mid-decode (2.5 cancelled), undo.
    await page.locator('[data-raw-panel]').waitFor();
    await setExposure(2.5);
    await page.waitForFunction(() => {
      const state = Editor.get(), clip = state.project.clips[0];
      const job = SpliceMedia.rawPreviewStatus(state.project.media.find(m => m.id === clip.mediaId), clip.rawSettings);
      return clip.rawSettings?.exposure === 2.5 && job?.id && job.progress > 0;
    }, null, {timeout: 30000});
    await setExposure(2.6);
    const cancelledEnd = Date.now() + 30000;
    while (Date.now() < cancelledEnd && !(await previews()).some(job => job.rawSettings.exposure === 2.5 && job.state === 'cancelled'))
      await page.waitForTimeout(200);
    // The page has heard of the cancel (its job for 2.5 is gone) before the undo.
    await page.waitForFunction(() => {
      const state = Editor.get(), media = state.project.media.find(m => m.id === state.project.clips[0].mediaId);
      return !SpliceMedia.rawPreviewStatus(media, {...state.project.clips[0].rawSettings, exposure: 2.5});
    }, null, {timeout: 15000});
    delay(0);
    await page.evaluate(() => Editor.undo());
    assert.equal(await clipExposure(), 2.5);
    const undone = await page.waitForFunction(() => {
      const state = Editor.get(), clip = state.project.clips[0];
      const job = SpliceMedia.rawPreviewStatus(state.project.media.find(m => m.id === clip.mediaId), clip.rawSettings);
      return job?.src || false;
    }, null, {timeout: 60000}).then(h => h.jsonValue());
    const redone = (await previews()).find(job => job.result === undone);
    assert.equal(redone?.rawSettings.exposure, 2.5, JSON.stringify(redone));
    await page.evaluate(() => Editor.seek(2.5));
    await page.waitForFunction(src => [...document.querySelectorAll('video')].some(v => v.getAttribute('src') === src), undone,
      {timeout: 30000});

    // 5. No request decoded RAW.
    assert.deepEqual(decodesInRequests, []);
    assert.deepEqual(errors, []);
    console.log(`Camera RAW: linked in ${linkedMs} ms with no decode; the queue decoded its proxy (${badge.trim()} seen on the card) ` +
      'while every monitor waited and nothing loaded the original; new RAW settings queued a fresh proxy and cancelled the stale one; ' +
      'ten changes in one task left one live job (the latest); undo onto cancelled settings decoded and showed them again.');
  } finally {
    await browser?.close();
    await splice.stop();
    fs.rmSync(temp, {recursive: true, force: true});
  }
}

main().catch(error => { console.error(error); process.exitCode = 1; });
