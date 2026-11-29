/* One-frame moves on the program monitor at the NTSC rates (23.976, 29.97, 59.94, and a 59.94
 * timeline over 29.97 footage). The footage shows its own frame number (red = N % 16, green =
 * N / 16), so the monitor's centre pixel says which source frame it shows. Stepping the playhead
 * one frame at a time, and slipping a clip one source frame at a time under a still playhead (an
 * edit, which sends every video element to its time again), must show exactly the frame due.
 * An element already at its time is not sent there again (engine.js syncClipPlayback): that skip
 * must stay far below one frame. */
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const {startSplice, openPage, ffmpeg} = require('./browser-harness.cjs');

const frames = (page, n) => page.evaluate(n => new Promise(resolve => {
  let left = n; const step = () => (--left ? requestAnimationFrame(step) : resolve()); requestAnimationFrame(step);
}), n);
// Until no element is seeking and the thumbnails are made, then a few frames for the monitor to draw.
async function settle(page) {
  await page.waitForFunction(() => [...document.querySelectorAll('video')].filter(video => video.getAttribute('src'))
    .every(video => !video.seeking && video.readyState >= 2) && !window.SpliceWorkspace.thumbnailsPending?.(), null, {timeout: 30000, polling: 50});
  await frames(page, 4); await page.waitForTimeout(120); await frames(page, 2);
}
const shownFrame = async page => {
  const [red, green] = await page.evaluate(() => {
    const canvas = document.getElementById('preview-canvas');
    return Array.from(canvas.getContext('2d').getImageData(canvas.width / 2 | 0, canvas.height / 2 | 0, 1, 1).data);
  });
  return Math.round((green - 8) / 16) * 16 + Math.round((red - 8) / 16);
};

const RATES = [['23.976', '24000/1001', 24000 / 1001, 24000 / 1001], ['29.97', '30000/1001', 30000 / 1001, 30000 / 1001],
  ['59.94', '60000/1001', 60000 / 1001, 60000 / 1001], ['59.94 over 29.97', '30000/1001', 30000 / 1001, 60000 / 1001]];

async function main() {
  const splice = await startSplice('splice-frame-steps-');
  try {
    const {page, errors} = await openPage(splice);
    const folder = path.join(splice.temp, 'steps');
    fs.mkdirSync(folder, {recursive: true});
    const wrong = [];
    for (const [label, rate, sourceFps, timelineFps] of RATES) {
      const file = path.join(folder, label.replace(/\W+/g, '-') + '.mp4');
      // Every frame a keyframe, so each seek decodes exactly the frame asked for.
      ffmpeg(['-f', 'lavfi', '-i', `color=c=black:s=160x90:r=${rate}:d=4,format=rgb24,geq=r='mod(N\\,16)*16+8':g='floor(N/16)*16+8':b='128'`,
        '-c:v', 'libx264', '-pix_fmt', 'yuv420p', '-crf', '8', '-g', '1', '-bf', '0', file]);
      await page.evaluate(fps => SpliceSession.newProject({name: 'Steps', width: 160, height: 90, fps}), timelineFps);
      await page.locator('#media-input').setInputFiles(file);
      await page.waitForFunction(() => Editor.get().project.media.length === 1, null, {timeout: 30000});
      await page.evaluate(() => {
        const media = Editor.get().project.media[0];
        Editor.editProject(p => { p.clips = [{id: 'c', mediaId: media.id, type: 'video', track: 1, start: 0, duration: 3, in: 0, color: {}}]; });
        Editor.select('c'); Editor.seek(0);
      });
      await settle(page);
      for (let step = 0; step < 40; step++) {
        if (step) { await page.evaluate(() => document.activeElement?.blur?.()); await page.keyboard.press('ArrowRight'); }
        await settle(page);
        const shown = await shownFrame(page), due = Math.floor(step * sourceFps / timelineFps + 1e-6);
        if (shown !== due) wrong.push(`${label}: step ${step} shows source frame ${shown}, not ${due}`);
      }
      // Slip the clip one source frame at a time with the playhead still on timeline frame 10.
      await page.evaluate(() => { Editor.seek(10 / Editor.get().project.fps); Editor.editProject(p => { p.clips[0].in = 0.5; }); });
      for (let slip = 0; slip < 8; slip++) {
        await settle(page);
        const shown = await shownFrame(page);
        const {time, inPoint} = await page.evaluate(() => ({time: Editor.get().time, inPoint: Editor.get().project.clips[0].in}));
        const due = Math.floor((inPoint + time) * sourceFps + 1e-6);
        if (shown !== due) wrong.push(`${label}: slip ${slip} shows source frame ${shown}, not ${due}`);
        await page.evaluate(fps => Editor.editProject(p => { p.clips[0].in = Math.round((p.clips[0].in + 1 / fps) * 1e9) / 1e9; }), sourceFps);
      }
    }
    assert.deepEqual(wrong, [], 'each one-frame step and slip shows the frame due');
    assert.deepEqual(errors, []);
    console.log('One-frame steps and slips at 23.976, 29.97 and 59.94 (and 59.94 over 29.97): the monitor shows each frame due.');
  } finally {
    await splice.stop();
  }
}
main().catch(error => { console.error(error); process.exitCode = 1; });
