/* AAF in the browser: the render queue's Turnover package dialog shows the AAF options only when
 * AAF is ticked (handles only when consolidating, the picture guide only with a reference movie),
 * fades default to transitions, the choices survive Cancel and reopening, "Add to queue" is in view
 * without scrolling at 1440x900, 1180x780 and 1024x640; it queues an AAF-only consolidated package
 * that the queue writes (AAF + Broadcast WAVs + report), and File > Export timeline offers a linked
 * AAF that downloads as a binary file. SPLICE_EVIDENCE_DIR saves screenshots. */
const assert = require('node:assert/strict');
const {execFileSync} = require('node:child_process');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const {chromium} = require('playwright-core');
const {startSplice} = require('./splice-server.cjs');
const {launchChromium} = require('./browser-harness.cjs');

const root = path.resolve(__dirname, '..');
const evidence = process.env.SPLICE_EVIDENCE_DIR;
const turnover = '.studio-dialog[data-dialog=turnover]';
const queueDialog = '.studio-dialog[data-dialog=queue]';
const waitFor = (page, fn, arg, timeout = 30000) => page.waitForFunction(fn, arg, {timeout, polling: 100});

async function shot(page, name) {
  if (!evidence) return;
  fs.mkdirSync(evidence, {recursive: true});
  await page.screenshot({path: path.join(evidence, `${name}.png`)});
}

async function main() {
  const temp = fs.mkdtempSync(path.join(process.env.SPLICE_TEMP_DIR || os.tmpdir(), 'splice-aaf-'));
  const out = path.join(temp, 'Exports');
  fs.mkdirSync(out);
  const env = {HOME: temp, XDG_DATA_HOME: temp, SPLICE_NO_REVEAL: '1', SPLICE_EXPORT_DIR: out, SPLICE_TEMP_DIR: path.join(temp, 'scratch')};
  const splice = await startSplice({root, env});
  let browser;
  try {
    const executablePath = [process.env.SPLICE_CHROME, '/opt/google/chrome/chrome', '/usr/bin/chromium', '/usr/bin/google-chrome',
      chromium.executablePath()].find(file => file && fs.existsSync(file));
    assert.ok(executablePath, 'Install Chromium or set SPLICE_CHROME');
    browser = await launchChromium(temp, {executablePath, args: ['--no-sandbox']});
    const clip = path.join(temp, 'scene.mov');
    execFileSync('ffmpeg', ['-nostdin', '-v', 'error', '-y', '-f', 'lavfi', '-i', 'testsrc2=s=320x180:r=25:d=4', '-f', 'lavfi',
      '-i', 'sine=f=440:d=4:sample_rate=48000', '-shortest', '-ac', '2', '-c:v', 'mpeg4', '-c:a', 'pcm_s24le', '-timecode', '01:00:00:00', clip]);
    const context = await browser.newContext({viewport: {width: 1440, height: 900}, acceptDownloads: true});
    const page = await context.newPage();
    page.setDefaultTimeout(20000);
    const errors = [];
    page.on('pageerror', error => errors.push(error.message));
    await splice.open(page);
    await page.evaluate(() => SpliceSession.newProject({name: 'AAF film', width: 640, height: 360, fps: 25}));
    await page.locator('#media-input').setInputFiles(clip);
    await waitFor(page, () => Editor.get().project.media[0]?.audioChannels > 0);
    await page.evaluate(() => Editor.editProject(project => {
      const mediaId = project.media[0].id;
      project.clips.push({id: 'v', mediaId, type: 'video', track: 1, start: 0, duration: 2, in: 1, linkGroup: 'p', embeddedAudio: false,
                          color: {}, volume: 100, transition: 'none', title: ''},
                         {id: 'a', mediaId, type: 'audio', track: -1, start: 0, duration: 2, in: 1, linkGroup: 'p', color: {},
                          volume: 50, fadeIn: 0.5, transition: 'none', title: ''});
    }));

    // The turnover dialog: AAF options appear only when asked for.
    await page.evaluate(() => SpliceDelivery.queuePanel());
    await page.locator(`${queueDialog} .queue-turnover`).click();
    await page.locator(turnover).waitFor();
    const visible = () => page.evaluate(selector => {
      const node = document.querySelector(selector);
      const shown = name => { const control = node.querySelector(`[name=${name}]`); return Boolean(control && control.closest('fieldset, label').offsetParent !== null && !control.closest('[hidden]')); };
      return {options: !node.querySelector('.turnover-aaf').hidden, handles: shown('handleFrames'), guide: shown('pictureGuide'),
              handleValue: node.querySelector('[name=handleFrames]').value};
    }, turnover);
    assert.deepEqual(await visible(), {options: false, handles: false, guide: false, handleValue: '50'});
    await page.locator(`${turnover} [name=aaf]`).check();
    assert.deepEqual(await visible(), {options: true, handles: true, guide: true, handleValue: '50'}, '2 s of handles at 25 fps');
    assert.equal(await page.locator(`${turnover} [name=fades]`).inputValue(), 'transition', 'fades are transitions by default');
    assert.deepEqual(await page.locator(`${turnover} [name=fades] option`).evaluateAll(options => options.map(o => o.value)),
      ['transition', 'gain'], 'the legacy SourceClip fade mode is not offered');
    await shot(page, 'aaf-turnover-dialog');
    // The choices survive Cancel and reopening the dialog.
    const settings = () => page.evaluate(selector => {
      const node = document.querySelector(selector);
      const value = name => { const control = node.querySelector(`[name=${name}]`); return control.type === 'checkbox' ? control.checked : control.value; };
      return {aaf: value('aaf'), mode: value('aafMode'), handles: value('handleFrames'), rate: value('sampleRate'), fades: value('fades'),
              guide: value('pictureGuide'), movie: value('movie')};
    }, turnover);
    await page.locator(`${turnover} [name=sampleRate]`).selectOption('96000');
    await page.locator(`${turnover} [name=fades]`).selectOption('gain');
    await page.locator(`${turnover} [name=handleFrames]`).fill('30');
    await page.locator(`${turnover} [name=pictureGuide]`).uncheck();
    await page.locator(`${turnover} [name=movie]`).selectOption('prores');
    const chosen = await settings();
    await page.locator(`${turnover} footer button`, {hasText: 'Cancel'}).click();
    await page.locator(turnover).waitFor({state: 'detached'});
    await page.locator(`${queueDialog} .queue-turnover`).click();
    await page.locator(turnover).waitFor();
    assert.deepEqual(await settings(), chosen, 'the AAF options come back after Cancel');
    assert.deepEqual(chosen, {aaf: true, mode: 'consolidated', handles: '30', rate: '96000', fades: 'gain', guide: false, movie: 'prores'});
    await page.locator(`${turnover} [name=sampleRate]`).selectOption('48000');
    await page.locator(`${turnover} [name=fades]`).selectOption('transition');
    await page.locator(`${turnover} [name=pictureGuide]`).check();
    await page.locator(`${turnover} [name=movie]`).selectOption('h264');
    // "Add to queue" is in view without scrolling the dialog, at every window size.
    for (const [width, height] of [[1440, 900], [1180, 780], [1024, 640]]) {
      await page.setViewportSize({width, height});
      const place = await page.evaluate(selector => {
        const node = document.querySelector(selector);
        node.scrollTop = 0;
        const button = node.querySelector('footer .primary').getBoundingClientRect();
        const box = node.getBoundingClientRect();
        return {buttonTop: button.top, buttonBottom: button.bottom, dialogBottom: box.bottom, scrollTop: node.scrollTop,
                scrolls: node.scrollHeight > node.clientHeight};
      }, turnover);
      assert.ok(place.buttonBottom <= height && place.buttonBottom <= place.dialogBottom + 1 && place.buttonTop >= 0,
        `Add to queue in view at ${width}x${height}: ${JSON.stringify(place)}`);
      await shot(page, `aaf-turnover-${width}x${height}`);
      console.log(`${width}x${height}: Add to queue at ${Math.round(place.buttonTop)}-${Math.round(place.buttonBottom)} px` +
                  (place.scrolls ? ' (the options scroll above the footer)' : ''));
    }
    await page.setViewportSize({width: 1440, height: 900});
    await page.locator(`${turnover} [name=aafMode]`).selectOption('linked');
    assert.equal((await visible()).handles, false, 'a linked AAF has no handles');
    await page.locator(`${turnover} [name=aafMode]`).selectOption('consolidated');
    await page.locator(`${turnover} [name=movie]`).selectOption('none');
    assert.equal((await visible()).guide, false, 'no picture guide without a reference movie');
    for (const box of await page.locator(`${turnover} .export-check input[type=checkbox]:not([name])`).all()) await box.uncheck();
    await page.locator(`${turnover} [name=handleFrames]`).fill('12');
    await page.locator(`${turnover} footer .primary`).click();
    await page.locator(turnover).waitFor({state: 'detached'});
    await waitFor(page, () => [...document.querySelectorAll('.studio-dialog[data-dialog=queue] .queue-state')].some(n => n.textContent === 'Done'), null, 120000);
    await shot(page, 'aaf-turnover-queued');
    const files = fs.readdirSync(out);
    assert.deepEqual(files, ['AAF-film-turnover.zip']);
    const listing = execFileSync('python3', ['-c', 'import sys, zipfile; print("\\n".join(sorted(zipfile.ZipFile(sys.argv[1]).namelist())))',
      path.join(out, files[0])]).toString().trim().split('\n');
    assert.deepEqual(listing, ['AAF-film/AAF-film Audio Files/scene.A1.wav', 'AAF-film/AAF-film Audio Files/scene.A2.wav',
      'AAF-film/AAF-film-AAF-REPORT.txt', 'AAF-film/AAF-film.aaf']);
    console.log('Turnover dialog queued an AAF-only consolidated package: ' + listing.join(', '));
    await page.locator(`${queueDialog} footer button`).click();

    // File > Export timeline: a linked AAF downloads as a binary file.
    await page.evaluate(() => SpliceInterchange.exportTimeline());
    const form = '.interchange-dialog form';
    await page.locator(form).waitFor();
    assert.equal(await page.locator(`${form} [name=aafRate]`).isVisible(), false);
    await page.locator(`${form} [name=fcpxml]`).uncheck();
    await page.locator(`${form} [name=aaf]`).check();
    assert.equal(await page.locator(`${form} [name=aafRate]`).isVisible(), true);
    const download = page.waitForEvent('download');
    await page.locator(`${form} footer .primary`).click();
    const file = await download;
    assert.equal(file.suggestedFilename(), 'AAF-film.aaf');
    const saved = path.join(temp, 'linked.aaf');
    await file.saveAs(saved);
    assert.deepEqual([...fs.readFileSync(saved).subarray(0, 8)], [0xd0, 0xcf, 0x11, 0xe0, 0xa1, 0xb1, 0x1a, 0xe1], 'a Compound File');
    await waitFor(page, () => /Exported 1 file/.test(document.querySelector('.interchange-dialog [role=status]').textContent));
    await shot(page, 'aaf-export-timeline');
    console.log('File > Export timeline downloaded a linked AAF (' + fs.statSync(saved).size + ' bytes).');
    assert.deepEqual(errors, []);
    await context.close();
  } finally {
    await browser?.close().catch(() => {});
    await splice.stop();
    fs.rmSync(temp, {recursive: true, force: true});
  }
}

main().catch(error => { console.error(error); process.exitCode = 1; });
