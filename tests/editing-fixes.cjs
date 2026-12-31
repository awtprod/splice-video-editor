/* Fixes from the Opus 5.5 re-review (§5): a speed ramp on a clip with clips after it (and a locked
 * track among them); whole clips added on the frame grid; a picture preset after "Deliver: Stems";
 * a clip placed absurdly far out; M adding a marker without a dialog, named with a number not in
 * use and on the frame grid during playback. SPLICE_ONLY=<name>[,<name>] runs chosen scenarios. */
const assert = require('node:assert/strict');
const {startSplice, openPage} = require('./browser-harness.cjs');

const state = (page, fn, arg) => page.evaluate(fn, arg);
const settle = page => page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
const ridge = {id: 'ridge', name: 'Ridge', src: 'assets/ridge.mp4', type: 'video', duration: 9, audioChannels: 2};
const shot = (id, type, track, start, duration, extra = {}) => ({id, mediaId: 'ridge', type, track, start, duration, in: .5,
  volume: 100, transition: 'none', title: '', ...(type === 'video' ? {color: {}, embeddedAudio: false} : {}), ...extra});
async function load(page, project) {
  await state(page, async text => { await Editor.openProject(new File([text], 'fixes.splice.json')); },
    JSON.stringify({name: 'Fixes', width: 1280, height: 720, fps: 25, media: [ridge], clips: [], ...project}));
  await state(page, () => Editor.setLinkedSelection(true));
  await settle(page);
}
const clips = page => state(page, () => Object.fromEntries(Editor.get().project.clips.map(c => [c.id, c])));
const toast = page => state(page, () => document.querySelector('.toast')?.textContent || '');

// Bug 6: a ramp that lengthens a clip was refused whenever another clip followed it, Ripple or not.
async function rampWithClipsAfter(page) {
  await load(page, {clips: [shot('v1', 'video', 1, 0, 2, {linkGroup: 'g1'}), shot('a1', 'audio', -1, 0, 2, {linkGroup: 'g1'}),
    shot('v2', 'video', 1, 2, 2, {linkGroup: 'g2'}), shot('a2', 'audio', -1, 2, 2, {linkGroup: 'g2'}), shot('t', 'video', 2, 1, 2)]});
  await state(page, () => { Editor.select('v1'); Editor.seek(.5); });
  await settle(page);
  const group = page.locator('[data-fx-group="speed"]');
  if (await group.locator('.fx-body').evaluate(node => node.hidden)) await group.locator('[data-fx-summary]').click();
  // Ripple off: no room after the clip, so the ramp is refused with a way forward.
  await page.locator('[data-fx-preset="smoothSlowMo"]').click();
  await settle(page);
  assert.match(await toast(page), /Turn on Ripple/);
  assert.equal((await clips(page)).v1.keyframes?.speed, undefined);
  // Ripple on: the ramp lengthens the linked pair and every clip after it moves along.
  await page.locator('#ripple-toggle').click();
  await page.locator('[data-fx-preset="smoothSlowMo"]').click();
  await page.waitForFunction(() => Editor.get().project.clips.find(c => c.id === 'v1').keyframes?.speed?.length === 4);
  const after = await clips(page), change = after.v1.duration - 2;
  assert.ok(change > .5, JSON.stringify(after.v1));
  assert.equal(after.a1.duration, after.v1.duration);
  for (const id of ['v2', 'a2']) assert.ok(Math.abs(after[id].start - (2 + change)) < 1e-6, id + ' ' + after[id].start);
  // A clip that starts before the ramped clip's end is not a following clip.
  assert.equal(after.t.start, 1);
  await page.locator('#ripple-toggle').click();
  console.log('Speed ramp with clips after it: refused with Ripple off, ripples them with Ripple on (+' + change.toFixed(3) + ' s).');
}

// With Ripple on, a ramp moves the clips after it on unlocked tracks only: a follower on a locked
// track stays where it is, and the ramp is applied (not refused for moving a locked clip).
async function rampSkipsLockedTracks(page) {
  await load(page, {clips: [shot('v1', 'video', 1, 0, 2, {linkGroup: 'g1'}), shot('a1', 'audio', -1, 0, 2, {linkGroup: 'g1'}),
    shot('v2', 'video', 1, 2, 2, {linkGroup: 'g2'}), shot('a2', 'audio', -1, 2, 2, {linkGroup: 'g2'}), shot('w', 'video', 2, 3, 1)],
    trackState: {'video:2': {locked: true, syncLocked: true}}});
  await state(page, () => { Editor.select('v1'); Editor.seek(.5); document.querySelectorAll('.toast').forEach(node => node.remove()); });
  await settle(page);
  if (!(await state(page, () => SpliceWorkspace.ripple()))) await page.locator('#ripple-toggle').click();
  const group = page.locator('[data-fx-group="speed"]');
  if (await group.locator('.fx-body').evaluate(node => node.hidden)) await group.locator('[data-fx-summary]').click();
  await page.locator('[data-fx-preset="smoothSlowMo"]').click();
  await page.waitForFunction(() => Editor.get().project.clips.find(c => c.id === 'v1').keyframes?.speed?.length === 4, null, {timeout: 5000})
    .catch(async () => assert.fail('the ramp was not applied: ' + await toast(page)));
  const after = await clips(page), change = after.v1.duration - 2;
  assert.ok(change > .5, JSON.stringify(after.v1));
  for (const id of ['v2', 'a2']) assert.ok(Math.abs(after[id].start - (2 + change)) < 1e-6, id + ' ' + after[id].start);
  assert.equal(after.w.start, 3, 'the clip on the locked track stays');
  await page.locator('#ripple-toggle').click();
  console.log('Speed ramp with Ripple on: the clips after it move (+' + change.toFixed(3) + ' s) except on the locked V2.');
}

// Bug 7: a whole clip (no marks) took the container's length, 599.45 frames for 25.002 s at
// 23.976, so every clip after it started between frames.
async function wholeClipsOnTheGrid(page) {
  await load(page, {fps: 24000 / 1001, media: [{...ridge, duration: 25.002}]});
  await state(page, () => { Editor.addToTimeline('ridge'); Editor.addToTimeline('ridge'); Editor.addToTimeline('ridge'); });
  const placed = Object.values(await clips(page)).filter(clip => clip.type === 'video').sort((a, b) => a.start - b.start);
  const fps = 24000 / 1001, frames = value => value * fps;
  assert.equal(placed.length, 3);
  for (const clip of placed) {
    assert.ok(Math.abs(frames(clip.start) - Math.round(frames(clip.start))) < 1e-6, 'start ' + frames(clip.start));
    assert.ok(Math.abs(frames(clip.duration) - 599) < 1e-6, 'duration ' + frames(clip.duration));
  }
  console.log('Whole clips: 599 frames each, every start on a frame.');
}

// Bug 9: choosing a picture preset kept "Deliver: Stems", so the job rendered WAV stems only.
async function presetDelivers(page) {
  await load(page, {clips: [shot('v1', 'video', 1, 0, 2)]});
  await page.locator('#export-video').click();
  const dialog = page.locator('.studio-dialog[data-dialog=export]');
  await dialog.waitFor();
  await dialog.locator('[name=audioDeliver]').selectOption('stems');
  assert.equal(await dialog.locator('[name=isoTracks]').evaluate(node => node.closest('label').hidden), false);
  await page.waitForFunction(() => [...document.querySelectorAll('.studio-dialog[data-dialog=export] [name=preset] option')]
    .some(option => /YouTube.*1080/.test(option.textContent) && !option.disabled), null, {timeout: 30000});
  const preset = await dialog.locator('[name=preset] option').evaluateAll(options =>
    options.find(option => /YouTube.*1080/.test(option.textContent) && !option.disabled)?.value);
  assert.ok(preset, 'a YouTube 1080p preset is offered');
  await dialog.locator('[name=preset]').selectOption(preset);
  assert.equal(await dialog.locator('[name=audioDeliver]').inputValue(), 'program');
  assert.equal(await dialog.locator('[name=isoTracks]').evaluate(node => node.closest('label').hidden), true);
  assert.equal(await dialog.locator('[name=preset]').inputValue(), preset, 'the preset stays chosen');
  await dialog.locator('[data-cancel]').click();
  console.log('A picture preset delivers the program with its picture.');
}

// Bug 10: a clip at 1e20 s passed validation and froze the tab.
async function farClip(page) {
  await load(page, {clips: [shot('v1', 'video', 1, 0, 2)]});
  const message = await state(page, async text => {
    try { await Editor.openProject(new File([text], 'far.splice.json')); return 'opened'; } catch (error) { return error.message; }
  }, JSON.stringify({name: 'Far', width: 1280, height: 720, fps: 25, media: [ridge], clips: [shot('far', 'video', 1, 1e20, 2)]}));
  assert.match(message, /past 24 hours/);
  assert.deepEqual(Object.keys(await clips(page)), ['v1']);
  console.log('A clip placed past 24 hours is refused: ' + message);
}

// Bug 15: M opened a native prompt; now it drops a marker and stays on the keyboard.
async function markerKey(page) {
  await load(page, {clips: [shot('v1', 'video', 1, 0, 4)]});
  const dialogs = [];
  const listener = dialog => dialogs.push(dialog.type());
  page.on('dialog', listener);
  await page.evaluate(() => { document.activeElement?.blur?.(); Editor.seek(1); });
  await page.keyboard.press('m');
  await page.evaluate(() => Editor.seek(2));
  await page.keyboard.press('m');
  await settle(page);
  assert.deepEqual(dialogs, []);
  let markers = await state(page, () => Editor.get().project.markers.map(marker => [marker.name, marker.time]));
  assert.deepEqual(markers, [['Marker 1', 1], ['Marker 2', 2]]);
  // M on a marker's frame opens it in the Markers panel, its name ready to type: still no dialog.
  await page.keyboard.press('m');
  await settle(page);
  assert.deepEqual(dialogs, []);
  const focused = await state(page, () => ({field: document.activeElement?.dataset?.field, value: document.activeElement?.value,
    tab: document.querySelector('[data-library="markers"]')?.classList.contains('active')}));
  assert.deepEqual(focused, {field: 'name', value: 'Marker 2', tab: true});
  markers = await state(page, () => Editor.get().project.markers.map(marker => [marker.name, marker.time]));
  assert.deepEqual(markers, [['Marker 1', 1], ['Marker 2', 2]]);
  await page.evaluate(() => document.querySelector('[data-library="media"]').click());
  page.off('dialog', listener);
  console.log('M adds a marker without a dialog; M on a marker opens it in the Markers panel to rename.');
}

// A new marker's number is the next after the highest existing one, so it never repeats the
// name of a marker in the list (it was the marker count plus one: "Marker 3" again after Marker 2
// was removed). Deleting the highest marker frees its number. M during playback puts the marker
// on the frame the playhead is in, not between frames.
async function markerNames(page) {
  await load(page, {clips: [shot('v1', 'video', 1, 0, 6)]});
  const names = () => state(page, () => (Editor.get().project.markers || []).map(marker => marker.name));
  const markAt = async time => { await page.evaluate(time => { document.activeElement?.blur?.(); Editor.seek(time); }, time); await page.keyboard.press('m'); };
  for (const time of [1, 2, 3]) await markAt(time);
  assert.deepEqual(await names(page), ['Marker 1', 'Marker 2', 'Marker 3']);
  await state(page, () => Editor.editProject(project => { project.markers = project.markers.filter(marker => marker.name !== 'Marker 2'); }));
  await markAt(4);
  await markAt(5);
  const listed = await names(page);
  assert.deepEqual(listed, ['Marker 1', 'Marker 3', 'Marker 4', 'Marker 5']);
  assert.equal(new Set(listed).size, listed.length);
  // The numbers come from the list as it is: with the highest marker deleted, its number is next.
  await state(page, () => Editor.editProject(project => { project.markers = project.markers.filter(marker => marker.name !== 'Marker 5'); }));
  await markAt(5);
  assert.deepEqual(await names(page), listed);
  // During playback.
  await page.evaluate(() => { Editor.seek(.2); Editor.togglePlay(); });
  await page.waitForFunction(() => Editor.get().time > .45 && Editor.get().time < .95, null, {polling: 'raf', timeout: 5000});
  await page.keyboard.press('m');
  await page.evaluate(() => { if (Editor.get().playing) Editor.togglePlay(); });
  const played = await state(page, () => Editor.get().project.markers.find(marker => marker.name === 'Marker 6'));
  assert.ok(played, 'a marker was added during playback');
  assert.ok(Math.abs(played.time * 25 - Math.round(played.time * 25)) < 1e-9, 'on the frame grid: ' + played.time);
  console.log('Markers: each new number is the next after the highest existing (' + listed.join(', ') +
    '; Marker 5 again once Marker 5 is deleted); M during playback lands on frame ' + Math.round(played.time * 25) + '.');
}

const only = process.env.SPLICE_ONLY?.split(',');
async function main() {
  const splice = await startSplice('splice-fixes-');
  try {
    const {page, errors} = await openPage(splice, {width: 1440, height: 900});
    for (const [name, run] of [['rampWithClipsAfter', rampWithClipsAfter], ['rampSkipsLockedTracks', rampSkipsLockedTracks],
      ['wholeClipsOnTheGrid', wholeClipsOnTheGrid], ['presetDelivers', presetDelivers], ['farClip', farClip], ['markerKey', markerKey],
      ['markerNames', markerNames]]) {
      if (only && !only.includes(name)) continue;
      await run(page);
    }
    assert.deepEqual(errors, []);
  } finally {
    await splice.stop();
  }
}
main().catch(error => { console.error(error); process.exitCode = 1; });
