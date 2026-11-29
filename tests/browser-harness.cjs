/* Shared setup for browser regressions: a private Splice server, Chromium and media helpers. */
const {execFileSync} = require('node:child_process');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const {chromium} = require('playwright-core');
const {startSplice: startSpliceServer} = require('./splice-server.cjs');

const root = path.resolve(__dirname, '..');

async function startSplice(prefix) {
  const temp = fs.mkdtempSync(path.join(process.env.SPLICE_TEST_SCRATCH || os.tmpdir(), prefix));
  let server, browser;
  try {
    server = await startSpliceServer({root, env: {HOME: temp, XDG_DATA_HOME: temp}});
    const executablePath = [process.env.SPLICE_CHROME, '/opt/google/chrome/chrome', '/usr/bin/chromium',
      '/usr/bin/google-chrome', chromium.executablePath()].find(file => file && fs.existsSync(file));
    if (!executablePath) throw Error('Install Chromium or set SPLICE_CHROME');
    browser = await launchChromium(temp, {executablePath,
      args: ['--no-sandbox', '--autoplay-policy=no-user-gesture-required', '--js-flags=--expose-gc']});
  } catch (error) {
    // Never leave the server.py this call started running: stop exactly that child (by PID).
    await stopServer(server);
    fs.rmSync(temp, {recursive: true, force: true});
    throw error;
  }
  async function stop() {
    await browser.close().catch(() => {});
    await stopServer(server);
    fs.rmSync(temp, {recursive: true, force: true});
  }
  return {url: server.url, server, browser, temp, stop};
}

// Chromium with its own temporary files in `temp` (a suite's private folder, removed when the
// suite ends); in the shared TMPDIR they outlived the run. Suites that start Splice themselves
// launch through this too. Chrome's singleton socket path has to stay short (about 100 bytes).
//
// Every page it opens runs with SPLICE_FREEZE_COMMITTED: the editor freezes each clip and media
// object its checks trust (engine.js trustMedia), so a write to a committed object anywhere in
// the app shows up as a failing suite.
const freezeCommitted = () => { window.SPLICE_FREEZE_COMMITTED = true; };
async function launchChromium(temp, options) {
  const chromeTemp = path.join(temp, 'chrome-tmp');
  fs.mkdirSync(chromeTemp, {recursive: true});
  const env = chromeTemp.length <= 64 ? {...process.env, TMPDIR: chromeTemp} : process.env;
  const browser = await chromium.launch({...options, env});
  const newContext = browser.newContext.bind(browser), newPage = browser.newPage.bind(browser);
  browser.newContext = async (...args) => { const context = await newContext(...args); await context.addInitScript(freezeCommitted); return context; };
  browser.newPage = async (...args) => { const page = await newPage(...args); await page.addInitScript(freezeCommitted); return page; };
  return browser;
}

async function stopServer(server) {
  if (!server) return;
  const pid = server.process.pid;
  await server.stop().catch(() => {});
  // Fall back to a SIGKILL of that exact PID if the graceful stop did not end it.
  if (server.process.exitCode === null && !server.process.signalCode) {
    try { process.kill(pid, 'SIGKILL'); } catch {}
  }
}

async function openPage(splice, viewport = {width: 1440, height: 900}) {
  const context = await splice.browser.newContext({viewport, acceptDownloads: true});
  const page = await context.newPage();
  page.setDefaultTimeout(15000);
  // Exercise the download path used by browsers without native file pickers.
  await page.addInitScript(() => { window.showSaveFilePicker = undefined; window.showOpenFilePicker = undefined; });
  const errors = [];
  page.on('pageerror', error => errors.push(error.message));
  page.on('dialog', dialog => dialog.accept());
  // The first context spends the one-time launch link; later contexts share its session cookie.
  await splice.server.open(page);
  return {page, errors};
}

const ffmpeg = args => execFileSync('ffmpeg', ['-nostdin', '-v', 'error', '-threads', '1', ...args]);

// One second per segment: a distinct colour and a distinct tone (200, 300, ... 700 Hz).
const segmentColors = [[255, 0, 0], [0, 255, 0], [0, 0, 255], [255, 255, 0], [255, 0, 255], [0, 255, 255]];
const segmentTone = index => 200 + 100 * index;
function makeCamera(file) {
  const names = ['red', 'lime', 'blue', 'yellow', 'magenta', 'cyan'];
  const inputs = names.flatMap(name => ['-f', 'lavfi', '-i', `color=c=${name}:s=160x90:r=25:d=1`]);
  ffmpeg([...inputs, '-f', 'lavfi', '-i', "aevalsrc='0.6*sin(2*PI*(200+100*floor(t))*t)':s=48000:d=6",
    '-filter_complex', names.map((_, index) => `[${index}:v]`).join('') + 'concat=n=6:v=1:a=0[v]',
    '-map', '[v]', '-map', '6:a', '-c:v', 'libx264', '-pix_fmt', 'yuv420p', '-g', '1', '-c:a', 'aac', '-b:a', '160k', file]);
}
function nearestSegment(rgb) {
  let best = 0, distance = Infinity;
  segmentColors.forEach((color, index) => {
    const d = color.reduce((sum, value, channel) => sum + (value - rgb[channel]) ** 2, 0);
    if (d < distance) { distance = d; best = index; }
  });
  return best;
}
function colorAt(file, seconds) {
  const pixel = ffmpeg(['-ss', seconds.toFixed(3), '-i', file, '-frames:v', '1', '-vf', 'scale=1:1',
    '-f', 'rawvideo', '-pix_fmt', 'rgb24', '-']);
  return [...pixel.subarray(0, 3)];
}
function readPcm(file) {
  const raw = ffmpeg(['-i', file, '-vn', '-ac', '1', '-ar', '48000', '-f', 's16le', '-']);
  return new Int16Array(raw.buffer, raw.byteOffset, Math.floor(raw.length / 2));
}
// Dominant frequency in a 0.2 s window, from zero crossings of a pure tone.
function toneAt(pcm, seconds, rate = 48000) {
  const from = Math.round((seconds - .1) * rate), to = Math.round((seconds + .1) * rate);
  let crossings = 0;
  for (let index = from + 1; index < to; index++)
    if ((pcm[index - 1] < 0) !== (pcm[index] < 0)) crossings++;
  return crossings / 2 / ((to - from) / rate);
}

module.exports = {root, startSplice, launchChromium, openPage, ffmpeg, makeCamera, nearestSegment, colorAt, readPcm, toneAt, segmentTone};
