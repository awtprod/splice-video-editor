/* The timeline keeps clip nodes between repaints. These check what that must still get right:
 * clip nodes in time order on each lane (the Tab order) while unmoved nodes are kept; and three
 * changes that used to show only at some later repaint: a press on a clip edge on a locked track,
 * the multi-selection after Shift+Delete, and a source (a nested sequence's preview) arriving
 * without an edit; and the program monitor drawing again exactly when its picture can change.
 * SPLICE_ONLY=<name>[,<name>] runs chosen scenarios. */
const assert = require('node:assert/strict');
const {startSplice, openPage} = require('./browser-harness.cjs');

const state = (page, fn, arg) => page.evaluate(fn, arg);
const settle = page => page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
const ridge = {id: 'ridge', name: 'Ridge', src: 'assets/ridge.mp4', type: 'video', duration: 9, audioChannels: 2};
const shot = (id, type, track, start, duration, extra = {}) => ({id, mediaId: 'ridge', type, track, start, duration, in: .5,
  volume: 100, transition: 'none', title: '', ...(type === 'video' ? {color: {}, embeddedAudio: false} : {}), ...extra});
async function load(page, project) {
  await state(page, async text => { await Editor.openProject(new File([text], 'redraws.splice.json')); },
    JSON.stringify({name: 'Redraws', width: 1280, height: 720, fps: 25, media: [ridge], clips: [], ...project}));
  await state(page, () => { Editor.setLinkedSelection(true); document.querySelectorAll('.toast').forEach(node => node.remove()); });
  await settle(page);
  // Thumbnails are made after the first drawing and draw their clips again: wait for them.
  await page.waitForFunction(() => !window.SpliceWorkspace.thumbnailsPending(), null, {timeout: 15000});
  await settle(page);
}
// The clip ids on a lane, in document order.
const laneOrder = (page, kind, track) => state(page, ([kind, track]) =>
  [...document.querySelectorAll(`#track-lanes .track-lane[data-kind="${kind}"][data-track="${track}"] .timeline-clip`)].map(node => node.dataset.clip), [kind, track]);
// Draw the timeline again from the current state (as a window resize does).
const redraw = async page => { await state(page, () => window.dispatchEvent(new Event('resize'))); await settle(page); };
const classesOf = (page, selector) => state(page, selector => Object.fromEntries([...document.querySelectorAll(selector)]
  .map(node => [node.dataset.clip, [...node.classList].filter(name => /^(selected|group-selected|edit-start|edit-end)$/.test(name)).sort().join(' ')])), selector);

// Clip nodes follow time on their lane, whatever the order of the project's clip list, and a
// clip that moves past others is moved in the document; the nodes that did not move are kept.
async function timeOrder(page) {
  // "e" on V2 holds the sequence length (and so the zoom) while "a" moves.
  await load(page, {clips: [shot('c', 'video', 1, 4, 2), shot('a', 'video', 1, 0, 2), shot('d', 'video', 1, 6, 2), shot('b', 'video', 1, 2, 2),
    shot('e', 'video', 2, 10, 2)]});
  assert.deepEqual(await laneOrder(page, 'video', 1), ['a', 'b', 'c', 'd']);
  await state(page, () => document.querySelectorAll('.timeline-clip').forEach(node => { node.dataset.mark = node.dataset.clip; }));
  await state(page, () => Editor.updateClip('a', {start: 8}));
  await settle(page);
  assert.deepEqual(await laneOrder(page, 'video', 1), ['b', 'c', 'd', 'a']);
  const kept = await state(page, () => [...document.querySelectorAll('.timeline-clip')].filter(node => node.dataset.mark === node.dataset.clip).map(node => node.dataset.clip).sort());
  assert.deepEqual(kept, ['a', 'b', 'c', 'd', 'e'], 'every clip kept its node ("a" moved with its own)');
  // Tab walks the clips in time order.
  await state(page, () => document.querySelector('.timeline-clip[data-clip="b"]').focus());
  const visited = ['b'];
  for (let step = 0; step < 3; step++) {
    await page.keyboard.press('Tab');
    visited.push(await state(page, () => document.activeElement?.dataset?.clip || document.activeElement?.tagName));
  }
  assert.deepEqual(visited, ['b', 'c', 'd', 'a']);
  // Back to the start: "a" is first again, in the document and for Tab.
  await state(page, () => { document.activeElement?.blur?.(); Editor.updateClip('a', {start: 0}); });
  await settle(page);
  assert.deepEqual(await laneOrder(page, 'video', 1), ['a', 'b', 'c', 'd']);
  console.log('Clip nodes follow time on the lane and in Tab order (b, c, d, a after a move), and keep their nodes.');
}

// A press on a clip's edge on a locked track is refused and changes nothing: no edge is chosen,
// so no later repaint shows one, and the multi-selection stays.
async function lockedEdge(page) {
  await load(page, {clips: [shot('v1', 'video', 1, 0, 4), shot('v2', 'video', 2, 0, 4), shot('v3', 'video', 2, 5, 3)],
    trackState: {'video:1': {locked: true, syncLocked: true}}});
  await page.keyboard.press('Equal');
  await settle(page);
  // A multi-selection on V2 first.
  const click = async (id, x, modifiers = []) => {
    const box = await page.locator(`.timeline-clip[data-clip="${id}"]`).boundingBox();
    for (const key of modifiers) await page.keyboard.down(key);
    await page.mouse.click(x(box), box.y + box.height / 2);
    for (const key of modifiers) await page.keyboard.up(key);
    await settle(page);
  };
  await click('v2', box => box.x + box.width / 2);
  await click('v3', box => box.x + box.width / 2, ['Control']);
  const before = await classesOf(page, '.timeline-clip');
  assert.equal(before.v3, 'group-selected');
  await click('v1', box => box.x + 2);
  assert.match(await state(page, () => document.querySelector('.toast')?.textContent || ''), /Unlock the track/);
  assert.deepEqual(await classesOf(page, '.timeline-clip'), before, 'nothing changed at the press');
  await redraw(page);
  assert.deepEqual(await classesOf(page, '.timeline-clip'), before, 'nor at the next repaint');
  console.log('A press on a locked clip edge selects no edge and keeps the multi-selection: ' + JSON.stringify(before));
}

// Shift+Delete of a multi-selection: refused, the selection stays (drawn as it is held); done,
// no clip keeps the multi-selection highlight.
async function deleteGroup(page) {
  const project = {clips: [shot('v1', 'video', 1, 0, 2, {linkGroup: 'g1'}), shot('a1', 'audio', -1, 0, 2, {linkGroup: 'g1'}),
    shot('v2', 'video', 1, 2, 2, {linkGroup: 'g2'}), shot('a2', 'audio', -1, 2, 2, {linkGroup: 'g2'}),
    shot('v3', 'video', 1, 4, 2, {linkGroup: 'g3'}), shot('a3', 'audio', -1, 4, 2, {linkGroup: 'g3'})]};
  const choose = async () => {
    for (const [id, modifiers] of [['v1', []], ['v2', ['Control']]]) {
      const box = await page.locator(`.timeline-clip[data-clip="${id}"]`).boundingBox();
      for (const key of modifiers) await page.keyboard.down(key);
      await page.mouse.click(box.x + box.width / 2, box.y + box.height / 2);
      for (const key of modifiers) await page.keyboard.up(key);
    }
    await settle(page);
  };
  const highlighted = page => state(page, () => [...document.querySelectorAll('.timeline-clip.group-selected')].map(node => node.dataset.clip).sort());
  await load(page, {...project, trackState: {'audio:-1': {locked: true, syncLocked: true}}});
  await choose();
  const chosen = await highlighted(page);
  assert.deepEqual(chosen, ['v1', 'v2']);
  await page.keyboard.press('Shift+Delete');
  await settle(page);
  assert.match(await state(page, () => document.querySelector('.toast')?.textContent || ''), /Unlock audio track 1/);
  assert.deepEqual(await highlighted(page), chosen, 'a refused delete keeps the selection');
  await redraw(page);
  assert.deepEqual(await highlighted(page), chosen, 'and the selection is really held');
  await load(page, project);
  await choose();
  await page.keyboard.press('Shift+Delete');
  await settle(page);
  assert.deepEqual(await state(page, () => Editor.get().project.clips.map(clip => clip.id + '@' + clip.start)), ['v3@0', 'a3@0']);
  assert.deepEqual(await highlighted(page), [], 'no highlight after the delete');
  await redraw(page);
  assert.deepEqual(await highlighted(page), []);
  console.log('Shift+Delete of a multi-selection: refused keeps it, done leaves no highlight.');
}

// A nested sequence's preview arrives by putting a copy of its media item with the new source in
// its place and asking the editor to refresh its media (media-store.js prepareNested): no edit. The clip's thumbnail must
// follow without one, both when it has to be made and when one for that source exists already.
async function sourceArrives(page) {
  const late = {id: 'late', name: 'Late', src: '', type: 'video', duration: 9, audioChannels: 0};
  const twin = {id: 'twin', name: 'Twin', src: '', type: 'video', duration: 9, audioChannels: 0};
  await load(page, {media: [ridge, late, twin], clips: [shot('v1', 'video', 1, 0, 3, {mediaId: 'late'}), shot('v2', 'video', 1, 3, 3, {mediaId: 'twin'})]});
  const image = id => state(page, id => !!document.querySelector(`.timeline-clip[data-clip="${id}"] img.clip-image`), id);
  assert.equal(await image('v1'), false);
  const revision = await state(page, () => Editor.get().revision);
  await state(page, () => { Editor.replaceMedia(Editor.get().project.media.find(item => item.id === 'late'), {src: 'assets/lake.mp4'}); Editor.refreshMedia(); });
  await page.waitForFunction(() => !!document.querySelector('.timeline-clip[data-clip="v1"] img.clip-image'), null, {timeout: 15000})
    .catch(() => assert.fail('the new source got no thumbnail on the timeline without an edit'));
  // The same source for another item: its thumbnail exists, so the clip shows it at once.
  await state(page, () => { Editor.replaceMedia(Editor.get().project.media.find(item => item.id === 'twin'), {src: 'assets/lake.mp4'}); Editor.refreshMedia(); });
  assert.equal(await image('v2'), true, 'an existing thumbnail is drawn at once');
  assert.equal(await state(page, () => Editor.get().revision), revision, 'no edit was made');
  console.log('A source set without an edit (a nested preview arriving) gets its timeline thumbnail.');
}

// The program monitor draws again when what it shows can have changed, and only then: an edit
// to a clip away from the playhead keeps the picture; the clip under it, a dissolve's outgoing
// clip, its track's visibility or the frame size changing draws it again.
async function monitorRedraws(page) {
  await load(page, {clips: [shot('before', 'video', 1, 0, 1), shot('under', 'video', 1, 1, 2), shot('far', 'video', 1, 6, 2),
    shot('title', 'title', 2, 1, 1, {mediaId: null, title: 'Hello'})]});
  await state(page, () => {
    Editor.seek(1.5);
    window.__draws = 0;
    const draw = Editor.drawFrame;
    Editor.drawFrame = canvas => { window.__draws++; return draw(canvas); };
  });
  // Video frames arriving draw too: let them finish first.
  await page.waitForTimeout(800);
  const draws = async edit => {
    await state(page, () => { window.__draws = 0; });
    await state(page, edit);
    await settle(page); await settle(page);
    return state(page, () => window.__draws);
  };
  assert.equal(await draws(() => Editor.updateClip('far', {color: {brightness: 140}})), 0, 'an edit away from the playhead');
  assert.equal(await draws(() => Editor.updateClip('far', {start: 5})), 0, 'a move away from the playhead');
  assert.ok(await draws(() => Editor.updateClip('under', {color: {brightness: 60}})) > 0, 'the clip under the playhead');
  assert.ok(await draws(() => Editor.updateClip('title', {title: 'Changed'})) > 0, 'a title over the playhead');
  assert.ok(await draws(() => Editor.updateClip('under', {transition: 'dissolve', transitionDuration: 1})) > 0, 'a dissolve on it');
  assert.ok(await draws(() => Editor.updateClip('before', {color: {brightness: 50}})) > 0, 'its outgoing clip');
  assert.ok(await draws(() => Editor.setTrackState(2, 'video', {hidden: true})) > 0, 'a track hidden');
  assert.ok(await draws(() => Editor.editProject(project => { project.width = 1920; project.height = 1080; })) > 0, 'the frame size');
  await state(page, () => { delete Editor.drawFrame; });
  console.log('Program monitor: kept for edits away from the playhead, drawn again for the clips it shows and the track and frame settings.');
}

const only = process.env.SPLICE_ONLY?.split(',');
async function main() {
  const splice = await startSplice('splice-redraws-');
  try {
    const {page, errors} = await openPage(splice, {width: 1440, height: 900});
    for (const [name, run] of [['timeOrder', timeOrder], ['lockedEdge', lockedEdge], ['deleteGroup', deleteGroup], ['sourceArrives', sourceArrives], ['monitorRedraws', monitorRedraws]]) {
      if (only && !only.includes(name)) continue;
      await run(page);
    }
    assert.deepEqual(errors, []);
  } finally {
    await splice.stop();
  }
}
main().catch(error => { console.error(error); process.exitCode = 1; });
