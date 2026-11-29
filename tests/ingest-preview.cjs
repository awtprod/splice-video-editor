/* Previews of sources whose edit proxy is still building, in the real editor:

   1. An HDR original (10-bit PQ BT.2020) is never loaded by any <video> on the page while its
      tone-mapped proxy builds: not by the program monitor, the Source monitor, a multicam angle
      viewer or a thumbnail. A probe installed before the app's scripts records every URL any
      <video> is given and samples every <video>'s currentSrc. Each preview shows that it is
      waiting, and the Source monitor and the angle viewer switch to the proxy when it lands.
   2. Undo after the queue has gone idle: a source deleted while its proxy built comes back
      already swapped to the proxy (nothing is polling any more to do it later).
   3. A source that cannot be read when its proxy is queued fails with a Retry button that works.

   Proxy encodes run at real time here (an FFmpeg wrapper adds -re to them only). */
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
const make = (file, seconds, video, size = '640x360') => execFileSync('ffmpeg', ['-nostdin', '-v', 'error', '-y', '-f', 'lavfi',
  '-i', `testsrc2=s=${size}:r=25:d=${seconds}`, '-f', 'lavfi', '-i', `sine=f=440:r=48000:d=${seconds}`, ...video,
  '-c:a', 'pcm_s16le', '-shortest', file], {timeout: 120000});

// Runs before the app's scripts (and so before splice-auth.js wraps the same setters): every URL a
// <video> is given, by property or attribute, and a sample of every <video>'s currentSrc.
function probe() {
  const unsign = value => String(value || '').replace(/[?&]splice-exp=\d+&splice-sig=[A-Za-z0-9_-]+/, '');
  const local = value => { try { return new URL(unsign(value), location.href).pathname; } catch { return ''; } };
  const seen = window.__videoUrls = [];
  const videos = window.__videos = new Set();
  const record = (element, value, how) => {
    if (!(element instanceof HTMLVideoElement)) return;
    videos.add(element);
    seen.push({url: local(value), how, at: performance.now()});
  };
  const property = Object.getOwnPropertyDescriptor(HTMLMediaElement.prototype, 'src');
  Object.defineProperty(HTMLMediaElement.prototype, 'src', {...property, set(value) { record(this, value, 'src'); property.set.call(this, value); }});
  const setAttribute = Element.prototype.setAttribute;
  Element.prototype.setAttribute = function (name, value) {
    if (String(name).toLowerCase() === 'src') record(this, value, 'setAttribute');
    return setAttribute.call(this, name, value);
  };
  window.__decoded = [];
  setInterval(() => {
    for (const video of [...videos, ...document.querySelectorAll('video')]) {
      videos.add(video);
      if (video.currentSrc) window.__decoded.push({url: local(video.currentSrc), frames: video.webkitDecodedFrameCount || 0,
                                                    width: video.videoWidth});
    }
    if (window.__decoded.length > 20000) window.__decoded.splice(0, 10000);
  }, 50);
}

async function main() {
  const temp = fs.mkdtempSync(path.join(os.tmpdir(), 'splice-ingest-preview-'));
  const card = path.join(temp, 'CARD'), tools = path.join(temp, 'tools');
  fs.mkdirSync(card, {recursive: true}); fs.mkdirSync(tools);
  fs.writeFileSync(path.join(tools, 'ffmpeg'), `#!/bin/sh
case "$*" in *"/.ingest-"*) first=$1; shift; set -- "$first" -re "$@";; esac
exec "${ffmpegPath}" "$@"
`, {mode: 0o755});
  fs.symlinkSync(ffprobePath, path.join(tools, 'ffprobe'));
  make(path.join(card, 'HDR.mov'), 14, ['-vf', 'setparams=color_primaries=bt2020:color_trc=smpte2084:colorspace=bt2020nc',
    '-c:v', 'libx264', '-pix_fmt', 'yuv420p10le', '-color_primaries', 'bt2020', '-color_trc', 'smpte2084', '-colorspace', 'bt2020nc']);
  make(path.join(card, 'P1.mov'), 4, ['-c:v', 'prores_ks', '-profile:v', '0']);
  make(path.join(card, 'P2.mov'), 5, ['-c:v', 'prores_ks', '-profile:v', '0']);
  make(path.join(card, 'GONE.mov'), 3, ['-c:v', 'prores_ks', '-profile:v', '0']);
  const splice = await startSplice({root, env: {HOME: temp, XDG_DATA_HOME: temp, SPLICE_DATA_DIR: path.join(temp, 'data'),
                                                SPLICE_FFMPEG_DIR: tools}});
  let browser;
  try {
    const executablePath = [process.env.SPLICE_CHROME, '/opt/google/chrome/chrome', '/usr/bin/chromium', '/usr/bin/google-chrome',
      chromium.executablePath()].find(p => p && fs.existsSync(p));
    assert.ok(executablePath, 'Install Chromium or set SPLICE_CHROME');
    browser = await launchChromium(temp, {executablePath, args: ['--no-sandbox', '--autoplay-policy=no-user-gesture-required']});
    const context = await browser.newContext({viewport: {width: 1440, height: 960}});
    await context.addInitScript(probe);
    const page = await context.newPage();
    page.setDefaultTimeout(30000);
    const errors = [];
    page.on('pageerror', e => errors.push(e.message));
    page.on('dialog', d => d.accept());
    await splice.open(page);
    await page.evaluate(() => SpliceSession.newProject({name: 'Previews', width: 1280, height: 720, fps: 25}));
    const media = () => page.evaluate(() => Object.fromEntries(Editor.get().project.media.map(m => [m.name,
      {id: m.id, src: m.src, originalSrc: m.originalSrc || m.src, pending: !!m.proxyPending, hdr: !!m.hdr}])));
    const link = names => page.evaluate(files => Editor.addMedia(files.map(([name, file]) => ({name, splicePath: file, webkitRelativePath: ''}))),
      names.map(name => [name, path.join(card, name)]));
    const ready = (id, timeout = 90000) => page.waitForFunction(id => {
      const item = Editor.get().project.media.find(m => m.id === id);
      return item && !item.proxyPending && /\/edit\.mp4$/.test(item.src);
    }, id, {timeout});

    // 1. The HDR original while its proxy builds.
    await link(['HDR.mov', 'P1.mov']);
    let m = await media();
    const hdr = m['HDR.mov'], p1 = m['P1.mov'];
    assert.ok(hdr.pending && hdr.hdr && hdr.src === hdr.originalSrc, JSON.stringify(hdr));
    assert.ok(p1.pending, JSON.stringify(p1));
    const originals = [hdr.originalSrc, p1.originalSrc];
    // Program monitor: the placeholder.
    await page.evaluate(id => { Editor.addToTimeline(id, {start: 0, track: 1}); Editor.seek(1); }, hdr.id);
    await page.locator('#proxy-placeholder').waitFor({state: 'visible'});
    // Source monitor: the waiting picture, and nothing loaded.
    await page.evaluate(id => SpliceSource.open(id), hdr.id);
    await page.locator('.source-stage.waiting .source-waiting').waitFor({state: 'visible'});
    assert.equal(await page.evaluate(() => document.querySelector('.source-stage video').getAttribute('src')), null);
    assert.match(await page.locator('.source-status').innerText(), /proxy/i);
    // Play and step in the Source monitor while waiting: still nothing loaded, and no error.
    await page.locator('.source-buttons [data-action=play]').click();
    await page.locator('.source-buttons [data-action=forward]').click();
    assert.equal(await page.evaluate(() => document.querySelector('.source-stage video').getAttribute('src')), null);
    // Multicam: an angle viewer for the HDR camera waits too.
    await page.evaluate(([a, b]) => {
      const mc = SpliceMulticam.createMulticam({name: 'MC', angleMediaIds: [a, b], syncMethod: 'start'});
      Editor.editProject(next => {
        next.clips.push({id: 'mc_clip', mediaId: mc.id, type: 'video', track: 2, start: 20, duration: 3, in: 0, color: {}, volume: 100,
                         transition: 'none', multicamAngle: 0});
      });
      Editor.seek(20.5);
    }, [hdr.id, p1.id]);
    await page.locator('#multicam-toggle').click();
    await page.locator('#multicam-grid .multicam-tile').first().waitFor();
    const tile = page.locator('#multicam-grid .multicam-tile[data-angle="0"]');
    await page.waitForFunction(() => document.querySelector('#multicam-grid .multicam-tile[data-angle="0"]')?.classList.contains('proxy-waiting'));
    assert.equal(await tile.evaluate(node => node.querySelector('video').getAttribute('src')), null);
    await page.waitForTimeout(1500);  // let every preview settle while the proxies still build
    m = await media();
    assert.equal(m['HDR.mov'].pending, true, 'the HDR proxy must still be building for this check to mean anything');
    // The proxy lands: the Source monitor and the angle viewer switch to it by themselves.
    await ready(hdr.id);
    m = await media();
    const proxy = m['HDR.mov'].src;
    await page.locator('.source-stage:not(.waiting)').waitFor();
    await page.waitForFunction(src => {
      const video = document.querySelector('.source-stage video');
      return video && SpliceAuth.unsign(video.currentSrc).endsWith(src) && video.readyState >= 1;
    }, proxy);
    await page.waitForFunction(src => {
      const video = document.querySelector('#multicam-grid .multicam-tile[data-angle="0"] video');
      return video?.getAttribute('src') === src && !video.parentElement.classList.contains('proxy-waiting');
    }, proxy);
    await page.evaluate(() => document.querySelector('.source-close').click());
    await page.locator('#multicam-toggle').click();
    // Nothing ever gave a <video> the HDR original (or the undecodable ProRes original).
    const probed = await page.evaluate(() => ({urls: window.__videoUrls, decoded: window.__decoded}));
    const loaded = probed.urls.filter(entry => originals.includes(entry.url));
    assert.deepEqual(loaded, [], 'a <video> was given an original that must not play: ' + JSON.stringify(loaded.slice(0, 5)));
    const decoded = probed.decoded.filter(entry => originals.includes(entry.url));
    assert.deepEqual(decoded, [], 'a <video> held an original that must not play: ' + JSON.stringify(decoded.slice(0, 5)));
    assert.ok(probed.urls.some(entry => entry.url === proxy), 'the probe saw the proxy being loaded (it works)');
    const hdrReport = {videoUrlsRecorded: probed.urls.length, originalsLoaded: 0, proxy};

    // 2. Undo after the queue has gone idle.
    await ready(p1.id);
    await link(['P2.mov']);
    m = await media();
    const p2 = m['P2.mov'];
    assert.equal(p2.pending, true);
    await page.evaluate(id => SpliceBins.deleteMedia([id]), p2.id);
    assert.equal((await media())['P2.mov'], undefined);
    await page.waitForFunction(src => SpliceIngest.jobs.get(src)?.state === 'ready', p2.originalSrc, {timeout: 90000});
    // Idle: no job active, so the window stops polling.
    await page.waitForFunction(() => ![...SpliceIngest.jobs.values()].some(job => ['queued', 'running', 'cancelling'].includes(job.state)));
    await page.waitForTimeout(2500);
    m = await media();
    assert.equal(m['P2.mov'], undefined, 'a proxy finishing for a deleted source brings nothing back');
    await page.evaluate(() => Editor.undo());
    await ready(p2.id, 3000).catch(async () => {
      assert.fail('undo after the queue went idle brought back a source still waiting for a proxy that is ready: ' +
        JSON.stringify((await media())['P2.mov']));
    });
    await page.evaluate(() => Editor.redo());
    assert.equal((await media())['P2.mov'], undefined);
    await page.evaluate(() => Editor.undo());
    await ready(p2.id, 3000);

    // 3. A file that cannot be read when its proxy is queued: Retry works.
    const gone = path.join(card, 'GONE.mov'), away = path.join(card, 'moved away.mov');
    let release;
    const held = new Promise(resolve => { release = resolve; });
    await page.route('**/api/ingest/enqueue', async route => { await held; await route.continue().catch(() => {}); });
    await link(['GONE.mov']);
    fs.renameSync(gone, away);
    release();
    const goneItem = (await media())['GONE.mov'];
    const badge = page.locator(`[data-media="${goneItem.id}"] .proxy-badge`);
    await page.waitForFunction(id => document.querySelector(`[data-media="${id}"] .proxy-badge`)?.dataset.state === 'failed', goneItem.id);
    await page.unroute('**/api/ingest/enqueue');
    fs.renameSync(away, gone);
    const retried = page.waitForResponse(response => response.url().endsWith('/api/ingest/retry'));
    await badge.locator('.proxy-action', {hasText: '↻'}).click();
    const response = await retried;
    const body = JSON.parse(response.request().postData());
    assert.equal(response.status(), 200, await response.text());
    assert.ok(body.ids.length === 1 && typeof body.ids[0] === 'string', JSON.stringify(body));
    await ready(goneItem.id);
    assert.deepEqual(errors, []);
    if (process.env.SPLICE_EVIDENCE_DIR) {
      fs.mkdirSync(process.env.SPLICE_EVIDENCE_DIR, {recursive: true});
      fs.writeFileSync(path.join(process.env.SPLICE_EVIDENCE_DIR, 'ingest-preview.json'), JSON.stringify({hdr: hdrReport,
        undoAfterIdle: 'swapped', retryOfUnreadable: body}, null, 2));
    }
    console.log(`No <video> loaded the HDR or ProRes original while its proxy built (${probed.urls.length} URLs recorded); the Source ` +
      'monitor and the angle viewer switched to the proxy; undo after the queue went idle re-swapped; Retry of an unreadable file works.');
  } finally {
    await browser?.close();
    await splice.stop();
    fs.rmSync(temp, {recursive: true, force: true});
  }
}
main().catch(error => { console.error(error); process.exitCode = 1; });
