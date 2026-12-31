/* Editor ergonomics from the Opus 5.5 re-review (§7, §9 items 7, 8 and 10): match frame and reverse
 * match frame (through subclips, multicam angles and nests); trim mode's A/B view and keyboard
 * roll, ripple and trim by 1 and 10 frames, with locked tracks, sync lock and J/L cuts; rich
 * markers in the Markers panel; the default transition keys, length and alignment; timeline
 * waveform zoom and decibel scale; typed export range timecode; the J/L-cut ramp refusal; and the
 * plain error messages for export, proxy, link, interchange and camera RAW failures.
 * SPLICE_ONLY=<name>[,<name>] runs chosen scenarios; SPLICE_EVIDENCE_DIR saves screenshots of the
 * trim view and the Markers panel at 1440 × 900, 1180 × 780 and 1024 × 640. */
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const {startSplice, openPage, ffmpeg} = require('./browser-harness.cjs');

const evidence = process.env.SPLICE_EVIDENCE_DIR;
const state = (page, fn, arg) => page.evaluate(fn, arg);
const settle = page => page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
const SIZES = [{width: 1440, height: 900}, {width: 1180, height: 780}, {width: 1024, height: 640}];
async function capture(page, name) {
  if (!evidence) return;
  fs.mkdirSync(evidence, {recursive: true});
  await page.screenshot({path: path.join(evidence, `${name}-${page.viewportSize().width}x${page.viewportSize().height}.png`)});
}
const FPS = 25, f = frames => frames / FPS;
const video = (id, name) => ({id, name, src: `assets/${id}.mp4`, type: 'video', duration: 9, fps: 25, width: 1280, height: 720});
const camera = {id: 'cam', name: 'Interview_CamA.mp4', src: 'assets/ridge.mp4', type: 'video', duration: 9, fps: 25, audioChannels: 2};
const pic = (id, mediaId, track, start, duration, extra = {}) => ({id, mediaId, type: 'video', track, start, duration, in: 0,
  color: {}, volume: 100, transition: 'none', title: '', embeddedAudio: false, ...extra});
const snd = (id, mediaId, track, start, duration, extra = {}) => ({id, mediaId, type: 'audio', track, start, duration, in: 0,
  volume: 100, transition: 'none', title: '', ...extra});
async function load(page, project = {}) {
  await state(page, async text => { await Editor.openProject(new File([text], 'ergonomics.splice.json')); },
    JSON.stringify({name: 'Ergonomics', width: 1280, height: 720, fps: FPS,
      media: [video('ridge', 'Ridge'), video('lake', 'Lake'), video('forest', 'Forest'), video('valley', 'Valley'), camera], clips: [], ...project}));
  await state(page, () => { Editor.setLinkedSelection(true); document.activeElement?.blur?.(); document.querySelectorAll('.toast').forEach(n => n.remove()); });
  await settle(page);
}
const clips = page => state(page, () => Object.fromEntries(Editor.get().project.clips.map(c => [c.id, c])));
const toast = page => state(page, () => document.querySelector('.toast')?.textContent || '');
const frames = seconds => Math.round(seconds * FPS);
const blur = page => state(page, () => document.activeElement?.blur?.());
async function sourceAt(page) {
  await page.waitForFunction(() => window.SpliceSource?.isOpen() && document.querySelector('.source-stage video')?.readyState >= 1);
  await page.waitForFunction(() => !document.querySelector('.source-stage video').seeking);
  return state(page, () => ({id: SpliceSource.mediaId(), time: Math.round(SpliceSource.time() * 25),
    marks: Editor.get().project.media.find(m => m.id === SpliceSource.mediaId()).sourceMarks}));
}
const closeSource = page => state(page, () => document.querySelector('.source-close')?.click());

// 1. Match frame (F) and reverse match frame (Shift+F).
async function matchFrame(page) {
  await load(page, {clips: [pic('v1', 'ridge', 1, 2, 4, {in: 1}), pic('fast', 'ridge', 1, 10, 2, {speed: 2})]});
  // A plain clip: source frame under the playhead, the clip's source range marked.
  await state(page, () => { Editor.select('v1'); Editor.seek(3.5); });
  await blur(page);
  await page.keyboard.press('f');
  let shown = await sourceAt(page);
  assert.deepEqual(shown, {id: 'ridge', time: frames(2.5), marks: {in: 1, out: 5}}, 'match frame on a plain clip');
  // Reverse: a frame of the source back to the timeline (focus is in the source monitor).
  await state(page, () => SpliceSource.seek(3));
  await page.waitForFunction(() => !document.querySelector('.source-stage video').seeking);
  await page.keyboard.press('Shift+F');
  let at = await state(page, () => ({time: Math.round(Editor.get().time * 25), selected: Editor.get().selectedId}));
  assert.deepEqual(at, {time: frames(4), selected: 'v1'}, 'reverse match frame');
  await closeSource(page);
  // A clip at 200 %: two source seconds per second.
  await state(page, () => { Editor.select('fast'); Editor.seek(11); });
  await blur(page);
  await page.keyboard.press('f');
  shown = await sourceAt(page);
  assert.deepEqual(shown, {id: 'ridge', time: frames(2), marks: {in: 0, out: 4}}, 'match frame at 200 %');
  await closeSource(page);

  // A subclip: the subclip itself opens, in its own time; reverse match finds it from the parent.
  const sub = await state(page, () => SpliceBins.createSubclip({parentMediaId: 'ridge', name: 'Ridge sub', subclipIn: 3, subclipOut: 7}).id);
  await state(page, id => Editor.editProject(p => { p.clips.push({id: 'c-sub', mediaId: id, type: 'video', track: 1, start: 20, duration: 2, in: 1,
    color: {}, volume: 100, transition: 'none', title: '', embeddedAudio: false}); }), sub);
  await state(page, () => { Editor.select('c-sub'); Editor.seek(20.5); });
  await blur(page);
  await page.keyboard.press('f');
  shown = await sourceAt(page);
  assert.deepEqual(shown, {id: sub, time: frames(1.5), marks: {in: 1, out: 3}}, 'match frame through a subclip');
  await closeSource(page);
  // From the parent clip at 4.5 s (= the subclip's 1.5 s): with c-sub selected it is the hit;
  // with nothing selected, the first use in the sequence is (v1 covers ridge 1-5 s).
  await state(page, () => { SpliceSource.open('ridge', {at: 4.5}); });
  await sourceAt(page);
  await page.keyboard.press('Shift+F');
  at = await state(page, () => ({time: Math.round(Editor.get().time * 25), selected: Editor.get().selectedId}));
  assert.deepEqual(at, {time: frames(20.5), selected: 'c-sub'}, 'reverse match prefers the selected clip');
  await state(page, () => Editor.select(null));
  await state(page, () => document.querySelector('.source-dialog').focus());
  await page.keyboard.press('Shift+F');
  at = await state(page, () => ({time: Math.round(Editor.get().time * 25), selected: Editor.get().selectedId}));
  assert.deepEqual(at, {time: frames(5.5), selected: 'v1'}, 'reverse match: first use in the sequence');
  await closeSource(page);
  // From the subclip (its 1.5 s is the parent's 4.5 s) to a clip of the parent.
  await state(page, id => { Editor.select(null); SpliceSource.open(id, {at: 1.5}); }, sub);
  await sourceAt(page);
  await page.keyboard.press('Shift+F');
  at = await state(page, () => ({time: Math.round(Editor.get().time * 25), selected: Editor.get().selectedId}));
  assert.deepEqual(at, {time: frames(5.5), selected: 'v1'}, 'reverse match from a subclip finds the parent clip on the same frame');
  await closeSource(page);

  // A multicam clip: the active angle's own clip opens (angle 2 here, Forest).
  const mc = await state(page, () => SpliceMulticam.createMulticam({name: 'Two cams', angleMediaIds: ['lake', 'forest'], syncMethod: 'start'}).id);
  await state(page, id => Editor.editProject(p => { p.clips.push({id: 'c-mc', mediaId: id, type: 'video', track: 1, start: 30, duration: 3, in: 2,
    multicamAngle: 1, color: {}, volume: 100, transition: 'none', title: '', embeddedAudio: false}); }), mc);
  await state(page, () => { Editor.select('c-mc'); Editor.seek(31); });
  await blur(page);
  await page.keyboard.press('f');
  shown = await sourceAt(page);
  assert.deepEqual(shown, {id: 'forest', time: frames(3), marks: {in: 2, out: 5}}, 'match frame through the active multicam angle');
  assert.match(await toast(page), /angle 2/);
  // Reverse from the angle's clip finds the multicam clip showing it.
  await state(page, () => SpliceSource.seek(4));
  await page.waitForFunction(() => !document.querySelector('.source-stage video').seeking);
  await page.keyboard.press('Shift+F');
  at = await state(page, () => ({time: Math.round(Editor.get().time * 25), selected: Editor.get().selectedId}));
  assert.deepEqual(at, {time: frames(32), selected: 'c-mc'}, 'reverse match into a multicam clip');
  await closeSource(page);
  // The same with a sync offset and an In on the active angle: angle 2 starts 1.2 s (30 frames)
  // into the multicam and its first 0.48 s (12 frames) are trimmed off, so multicam time t shows
  // the angle's own frame at t - 1.2 + 0.48. (Clip c-mc plays the multicam from 2 s.)
  await state(page, id => Editor.editProject(p => {
    const item = p.media.find(entry => entry.id === id);
    item.multicam = {...item.multicam, angles: item.multicam.angles.map((angle, index) => index === 1 ?
      {...angle, offset: 1.2, in: .48, ...(Number.isFinite(angle.duration) ? {duration: angle.duration - .48} : {})} : angle)};
  }), mc);
  await state(page, () => { Editor.select('c-mc'); Editor.seek(31); });
  await blur(page);
  await page.keyboard.press('f');
  shown = await sourceAt(page);
  // multicam 3 s -> forest 3 - 1.2 + 0.48 = 2.28 s (frame 57); marks: multicam 2..5 s -> 1.28..4.28 s
  assert.deepEqual({...shown, marks: {in: frames(shown.marks.in), out: frames(shown.marks.out)}}, {id: 'forest', time: 57, marks: {in: 32, out: 107}},
    'match frame through an angle with an offset and an In');
  await state(page, () => SpliceSource.seek(2.28 + 7 / 25));
  await page.waitForFunction(() => !document.querySelector('.source-stage video').seeking);
  await page.keyboard.press('Shift+F');
  at = await state(page, () => ({time: Math.round(Editor.get().time * 25), selected: Editor.get().selectedId}));
  assert.deepEqual(at, {time: frames(31) + 7, selected: 'c-mc'}, 'reverse match through the angle offset and In');
  await closeSource(page);

  // A nest: F steps into it, on the matching frame.
  await state(page, () => SpliceNested.nestSelection(['v1'], {name: 'Nest A'}));
  const nest = await state(page, () => Editor.get().project.clips.find(c => window.SpliceNested.isNativeNested(Editor.get().project.media.find(m => m.id === c.mediaId))));
  assert.ok(nest, 'nested');
  await state(page, id => { Editor.select(id); Editor.seek(Editor.get().project.clips.find(c => c.id === id).start + 1.5); }, nest.id);
  await blur(page);
  await page.keyboard.press('f');
  await page.waitForFunction(() => SpliceNested.isNested());
  const inside = await state(page, () => ({time: Math.round(Editor.get().time * 25), name: Editor.get().project.name, depth: SpliceNested.depth()}));
  assert.equal(inside.depth, 1);
  assert.equal(inside.time, frames(nest.in + 1.5), 'stepped into the nest on the matching frame: ' + JSON.stringify(inside));
  await state(page, () => SpliceNested.exit());
  console.log('Match frame: plain, 200 %, subclip, multicam angle 2 and a nest all open on the program frame; reverse match finds the selected or first use.');
}

// 2. Trim mode and keyboard trimming.
async function trimMode(page) {
  const base = () => [pic('a', 'ridge', 1, 0, 3, {in: 1}), pic('b', 'lake', 1, 3, 3, {in: 2}), pic('c', 'forest', 1, 6, 2, {in: 1}),
    snd('s', 'cam', -2, 7, 1, {in: 1})];
  await load(page, {clips: base()});
  await state(page, () => { Editor.select('a'); Editor.seek(2.9); });
  await blur(page);
  await page.keyboard.press('t');
  await page.waitForSelector('.trim-view');
  let point = await state(page, () => SpliceTrim.point());
  assert.deepEqual(point, {lane: 'video:1', time: 3, left: 'a', right: 'b', type: 'roll'}, 'T opens on the nearest cut as a roll');
  await page.waitForFunction(() => [...document.querySelectorAll('.trim-view video')].every(v => v.readyState >= 2 && !v.seeking));
  const sides = await state(page, () => [...document.querySelectorAll('.trim-side')].map(side => ({name: side.querySelector('.trim-name').textContent,
    tc: side.querySelector('.trim-tc').textContent, time: Math.round(side.querySelector('video').currentTime * 25)})));
  assert.deepEqual(sides, [{name: 'Ridge', tc: '00:00:02:24', time: frames(1 + 3) - 1}, {name: 'Lake', tc: '00:00:03:00', time: frames(2)}],
    'A shows the outgoing last frame, B the incoming first frame');
  for (const size of SIZES) { await page.setViewportSize(size); await settle(page); await capture(page, 'trim-view'); }
  await page.setViewportSize(SIZES[0]);
  // Roll by one and by ten frames.
  await page.keyboard.press('.');
  let now = await clips(page);
  assert.deepEqual([frames(now.a.duration), frames(now.b.start), frames(now.b.in), frames(now.c.start)], [76, 76, 51, 150], 'roll +1');
  await page.keyboard.press('Shift+,');
  now = await clips(page);
  assert.deepEqual([frames(now.a.duration), frames(now.b.start), frames(now.b.in)], [66, 66, 41], 'roll −10');
  await page.keyboard.press('Shift+.');
  // T cycles: ripple out moves everything after the cut.
  await page.keyboard.press('t');
  assert.equal((await state(page, () => SpliceTrim.point())).type, 'ripple-out');
  await page.keyboard.press('.');
  now = await clips(page);
  assert.deepEqual([frames(now.a.duration), frames(now.b.start), frames(now.c.start), frames(now.s.start)], [77, 77, 151, 176], 'ripple out +1 moves the clips after it');
  // Sync lock off on A2: a ripple leaves it where it is.
  await state(page, () => Editor.setTrackState(-2, 'audio', {syncLocked: false}));
  await page.keyboard.press(',');
  now = await clips(page);
  assert.deepEqual([frames(now.a.duration), frames(now.c.start), frames(now.s.start)], [76, 150, 176], 'a track without sync lock stays');
  await state(page, () => Editor.setTrackState(-2, 'audio', {syncLocked: true}));
  // Trim in (B side only): leaves a gap, nothing else moves.
  await page.keyboard.press('t'); await page.keyboard.press('t'); await page.keyboard.press('t');
  assert.equal((await state(page, () => SpliceTrim.point())).type, 'trim-in');
  await page.keyboard.press('.');
  now = await clips(page);
  assert.deepEqual([frames(now.a.duration), frames(now.b.start), frames(now.b.in), frames(now.c.start)], [76, 77, 52, 150], 'trim in +1');
  // A locked track: refused, named, nothing changes.
  await state(page, () => Editor.setTrackState(1, 'video', {locked: true}));
  const before = await clips(page);
  await page.keyboard.press(',');
  assert.deepEqual(await clips(page), before, 'a locked track is never trimmed');
  assert.match(await toast(page), /Unlock video track 1/);
  await state(page, () => Editor.setTrackState(1, 'video', {locked: false}));
  // ↓ and ↑ move between edit points on the track.
  await page.keyboard.press('ArrowDown');
  point = await state(page, () => SpliceTrim.point());
  assert.deepEqual([point.left, point.right, frames(point.time)], ['b', 'c', 150]);
  await page.keyboard.press('ArrowUp');
  assert.equal((await state(page, () => SpliceTrim.point())).right, 'b');
  await page.keyboard.press('Escape');
  assert.equal(await state(page, () => !!document.querySelector('.trim-view') || SpliceTrim.active()), false, 'Esc leaves trim mode');

  // J-cut: picture cut at 3 s, sound cut 13 frames earlier (B's sound leads). A roll of the picture cut
  // moves the linked sound cut by the same frames: the J-cut keeps its half second.
  await load(page, {clips: [pic('a', 'cam', 1, 0, 3, {in: 1, linkGroup: 'A'}), snd('as', 'cam', -1, 0, f(62), {in: 1, linkGroup: 'A'}),
    pic('b', 'cam', 1, 3, 3, {in: 4, linkGroup: 'B'}), snd('bs', 'cam', -1, f(62), 6 - f(62), {in: 4 - f(13), linkGroup: 'B'})]});
  await state(page, () => { Editor.select('a'); Editor.seek(3); });
  await blur(page);
  await page.keyboard.press('Shift+T');
  await page.waitForSelector('.trim-view');
  await page.keyboard.press('Shift+.');
  now = await clips(page);
  assert.deepEqual([frames(now.a.duration), frames(now.b.start), frames(now.as.duration), frames(now.bs.start)], [85, 85, 72, 72],
    'a roll moves the J-cut sound cut along (it keeps its 13-frame lead)');
  // With linked selection off, only the picture cut moves.
  await state(page, () => Editor.setLinkedSelection(false));
  await page.keyboard.press(',');
  now = await clips(page);
  assert.deepEqual([frames(now.a.duration), frames(now.as.duration)], [84, 72], 'linked selection off: the sound cut stays');
  await state(page, () => Editor.setLinkedSelection(true));
  await page.keyboard.press('Shift+T');
  assert.equal(await state(page, () => SpliceTrim.active()), false, 'Shift+T leaves trim mode');

  // Outside trim mode, Ctrl+. trims the clicked edge (a trim, Ripple off).
  await load(page, {clips: base()});
  await state(page, () => SpliceWorkspace.setSelectedEdit({id: 'b', edge: 'start'}));
  await blur(page);
  await page.keyboard.press('Control+.');
  now = await clips(page);
  assert.deepEqual([frames(now.a.duration), frames(now.b.start), frames(now.b.in)], [75, 76, 51], 'Ctrl+. trims the selected edge');
  await page.keyboard.press('Control+Shift+,');
  assert.equal(frames((await clips(page)).b.start), 76, 'B cannot cover A by a trim: refused');
  assert.match(await toast(page), /cannot cover the clip before|not enough|overlap/i);
  console.log('Trim mode: roll ±1/±10, ripple, trim in, sync lock, locked track refused, ↑/↓ edit points, J-cut roll keeps the lead, Ctrl+, . outside trim mode.');
}

// 3. Markers: no prompt, the Markers panel, clip markers, colours, filter, save and reopen.
async function markers(page) {
  await load(page, {clips: [pic('v1', 'ridge', 1, 0, 6, {in: 1}), pic('v2', 'lake', 1, 6, 4)]});
  const dialogs = [];
  const listener = dialog => dialogs.push(dialog.type());
  page.on('dialog', listener);
  await state(page, () => Editor.seek(1));
  await blur(page);
  await page.keyboard.press('m');
  await state(page, () => { Editor.select('v1'); Editor.seek(2); });
  await blur(page);
  await page.keyboard.press('Alt+m');
  await settle(page);
  let project = await state(page, () => Editor.get().project);
  assert.deepEqual(project.markers.map(m => [m.name, m.time, m.color]), [['Marker 1', 1, 'green']]);
  const clipMarker = project.clips.find(c => c.id === 'v1').markers[0];
  assert.deepEqual([clipMarker.name, clipMarker.time, clipMarker.color], ['Marker 2', 3, 'blue'], 'a clip marker is at its source time');
  assert.equal(await state(page, () => document.querySelectorAll('[data-clip="v1"] .clip-marker').length), 1, 'drawn on the clip');
  // The panel: rows for both, edited inline.
  await page.locator('[data-library="markers"]').click();
  await page.waitForSelector('.marker-row');
  assert.equal(await page.locator('.marker-row').count(), 2);
  const row = page.locator('.marker-row').first();
  await row.locator('[data-field="name"]').fill('Picture lock');
  await row.locator('[data-field="name"]').press('Enter');
  await page.locator('.marker-row').first().locator('[data-field="note"]').fill('Check the eyeline');
  await page.locator('.marker-row').first().locator('[data-field="duration"]').click();
  await page.locator('.marker-row').first().locator('[data-field="duration"]').fill('12');
  await page.locator('.marker-row').first().locator('[data-field="duration"]').press('Enter');
  await page.locator('.marker-row').first().locator('[data-field="color"]').selectOption('red');
  await settle(page);
  project = await state(page, () => Editor.get().project);
  assert.deepEqual(project.markers[0], {...project.markers[0], name: 'Picture lock', note: 'Check the eyeline', duration: f(12), color: 'red'});
  await page.locator('.marker-row').first().locator('[data-field="duration"]').fill('00:00:01:05');
  await page.locator('.marker-row').first().locator('[data-field="duration"]').press('Enter');
  assert.equal(await state(page, () => Editor.get().project.markers[0].duration), 1.2, 'duration as timecode');
  assert.ok(await state(page, () => document.querySelector('.edit-marker.is-range')?.getBoundingClientRect().width >= 30), 'a range marker spans the ruler');
  // A blank name is refused (×, not a blank name, deletes).
  await page.locator('.marker-row').first().locator('[data-field="name"]').fill('  ');
  await page.locator('.marker-row').first().locator('[data-field="name"]').press('Enter');
  assert.equal(await state(page, () => Editor.get().project.markers[0].name), 'Picture lock');
  // Filter by colour and by kind.
  await page.locator('[data-filter-color="red"]').click();
  assert.deepEqual(await page.locator('.marker-row [data-field="name"]').evaluateAll(nodes => nodes.map(n => n.value)), ['Picture lock']);
  await page.locator('[data-filter-color="blue"]').click();
  assert.deepEqual(await page.locator('.marker-row [data-field="name"]').evaluateAll(nodes => nodes.map(n => n.value)), ['Marker 2']);
  await page.locator('[data-filter-color=""]').click();
  await page.locator('.marker-scope').selectOption('sequence');
  assert.equal(await page.locator('.marker-row').count(), 1);
  await page.locator('.marker-scope').selectOption('all');
  for (const size of SIZES) {
    await page.setViewportSize(size); await settle(page); await capture(page, 'marker-panel');
    // At every size: two whole markers show under the tools, every library tab shows its whole
    // name, and a toast covers none of the program monitor's header buttons.
    const fit = await state(page, () => {
      const body = document.querySelector('.library-body').getBoundingClientRect();
      const whole = [...document.querySelectorAll('.marker-row')].filter(row => {
        const box = row.getBoundingClientRect(); return box.top >= body.top - 1 && box.bottom <= body.bottom + 1;
      }).length;
      const panel = document.querySelector('.marker-panel'), holder = panel.parentElement.getBoundingClientRect();
      const inside = {left: holder.left, right: holder.left + panel.parentElement.clientWidth};
      const spill = [...panel.querySelectorAll('button, select, input, textarea, .marker-count')].filter(node => {
        const box = node.getBoundingClientRect(); return box.width && (box.right > inside.right + 1 || box.left < inside.left - 1);
      }).map(node => node.className || node.tagName);
      const cut = [...document.querySelectorAll('.library-tabs button')].filter(tab => tab.scrollWidth > tab.clientWidth + 1).map(tab => tab.textContent);
      const toast = document.querySelector('.toast')?.getBoundingClientRect();
      const covered = toast ? [...document.querySelectorAll('.viewer-head button, .viewer-head select')]
        .filter(control => { const box = control.getBoundingClientRect(); return box.width && box.left < toast.right && box.right > toast.left &&
          box.top < toast.bottom && box.bottom > toast.top; }).map(control => control.textContent.trim() || control.className) : [];
      const rect = node => node ? Math.round(node.getBoundingClientRect().top) + '+' + Math.round(node.getBoundingClientRect().height) : null;
      return {whole, cut, covered, spill, toast: !!toast, body: rect(document.querySelector('.library-body')), panel: rect(document.querySelector('.marker-panel')),
        rows: [...document.querySelectorAll('.marker-row')].map(rect), parent: document.querySelector('.marker-panel')?.parentElement.className};
    });
    assert.ok(fit.whole >= 2, `${size.width}x${size.height}: ${fit.whole} whole marker rows ${JSON.stringify(fit)}`);
    assert.deepEqual(fit.cut, [], `${size.width}x${size.height}: truncated library tabs`);
    assert.deepEqual(fit.spill, [], `${size.width}x${size.height}: marker panel controls run past its edge`);
    assert.deepEqual(fit.covered, [], `${size.width}x${size.height}: the toast covers monitor controls`);
  }
  await page.setViewportSize(SIZES[0]);
  // Jump to the clip marker.
  await state(page, () => { Editor.seek(9); Editor.select('v2'); });
  await page.locator('.marker-row').nth(1).locator('[data-jump]').click();
  assert.deepEqual(await state(page, () => [Editor.get().time, Editor.get().selectedId]), [2, 'v1']);
  // A clip marker stays on its source frame when the clip is trimmed (it moves with the source).
  await state(page, () => Editor.trimEdge('v1', 'start', .5));
  assert.equal(await state(page, () => Editor.get().project.clips.find(c => c.id === 'v1').markers[0].time), 3);
  assert.equal(await state(page, () => SpliceMarkers.rows(Editor.get().project).find(r => r.kind === 'clip').time), 2);
  await state(page, () => Editor.undo());
  // Save and reopen (working project), and reload the page (the draft).
  const saved = await state(page, () => JSON.stringify(Editor.get().project));
  await state(page, async text => { await Editor.openProject(new File([text], 'reopen.splice.json')); }, saved);
  const reopened = await state(page, () => ({markers: Editor.get().project.markers, clip: Editor.get().project.clips.find(c => c.id === 'v1').markers}));
  assert.deepEqual(reopened, {markers: JSON.parse(saved).markers, clip: JSON.parse(saved).clips.find(c => c.id === 'v1').markers});
  // Delete with ×; undo brings it back.
  await page.locator('.marker-row').first().locator('[data-delete]').click();
  assert.equal(await state(page, () => (Editor.get().project.markers || []).length), 0);
  await state(page, () => Editor.undo());
  assert.equal(await state(page, () => Editor.get().project.markers.length), 1);
  // A project file with a bad marker is refused at the boundary.
  const bad = JSON.parse(saved); bad.clips[0].markers = [{name: 'x', time: 'soon'}];
  const refused = await state(page, async text => { try { await Editor.openProject(new File([text], 'bad.splice.json')); return ''; } catch (error) { return error.message; } }, JSON.stringify(bad));
  assert.match(refused, /invalid clip/i);
  // Every interchange route, over the server's API, keeps what its report says.
  const routes = await state(page, async () => {
    const post = async (route, body) => (await fetch('/api/interchange/' + route, {method: 'POST', headers: {'Content-Type': 'application/json'}, body: JSON.stringify(body)})).json();
    const project = await SpliceMedia.forPremiere(Editor.get().project);
    const exported = await post('export', {project, options: {formats: ['fcpxml', 'xmeml', 'edl', 'otio']}});
    const out = {report: exported.report, routes: {}};
    for (const file of exported.files) {
      if (file.name.endsWith('V1.edl') || !file.name.endsWith('.edl')) {
        const back = (await post('import', {filename: file.name, text: file.content, options: {fps: '25'}})).project;
        out.routes[file.name.split('.').pop()] = {markers: back.markers, clipMarkers: back.clips.flatMap(c => c.markers || [])};
      }
    }
    return out;
  });
  const lock = list => list.find(m => m.name === 'Picture lock');
  assert.deepEqual([lock(routes.routes.otio.markers).color, lock(routes.routes.otio.markers).note, lock(routes.routes.otio.markers).duration], ['red', 'Check the eyeline', 1.2]);
  assert.equal(routes.routes.otio.clipMarkers[0]?.name, 'Marker 2');
  assert.equal(lock(routes.routes.xml.markers).note, 'Check the eyeline');
  assert.equal(routes.routes.xml.clipMarkers[0]?.name, 'Marker 2');
  assert.equal(lock(routes.routes.fcpxml.markers).note, 'Check the eyeline');
  assert.equal(lock(routes.routes.edl.markers).color, 'red');
  for (const phrase of ['FCPXML has no marker colours', 'FCP 7 XML has no marker colours', 'Notes and durations are not carried', 'Markers keep their name, colour, note'])
    assert.ok(routes.report.includes(phrase), phrase);
  page.off('dialog', listener);
  assert.deepEqual(dialogs, [], 'no prompt or dialog anywhere');
  await page.locator('[data-library="media"]').click();
  console.log('Markers: M and Alt+M without a dialog, inline name/note/colour/duration, colour and kind filters, jump, trim-safe clip markers, reopen, and four interchange routes.');
}

// 4. Default transitions: Ctrl+D, Ctrl+Shift+D, the default length, and length/alignment.
async function transitions(page) {
  await state(page, () => localStorage.removeItem('splice.transitionDefaults'));
  await load(page, {clips: [pic('a', 'ridge', 1, 0, 3, {in: 1}), pic('b', 'lake', 1, 3, 3, {in: 2}), pic('c', 'forest', 1, 6, 2),
    snd('x', 'cam', -1, 0, 3, {in: 1}), snd('y', 'cam', -1, 3, 3, {in: 4})]});
  await state(page, () => { Editor.select(null); Editor.seek(2.9); });
  await blur(page);
  await page.keyboard.press('Control+d');
  let now = await clips(page);
  assert.deepEqual([now.b.transition, frames(now.b.transitionDuration), frames(now.b.transitionBefore)], ['dissolve', 25, 12], 'Ctrl+D: 1 s, centred');
  assert.equal(await state(page, () => Editor.get().selectedId), 'b');
  assert.match(await toast(page), /Cross dissolve 00:00:01:00, centred on the cut/);
  // No unused head on C (in 0): the dissolve starts at the cut instead.
  await state(page, () => { Editor.select(null); Editor.seek(6); });
  await page.keyboard.press('Control+d');
  now = await clips(page);
  assert.deepEqual([now.c.transition, frames(now.c.transitionBefore)], ['dissolve', 0], 'no head handle: starts at the cut');
  assert.match(await toast(page), /starting at the cut/);
  // Audio crossfade.
  await state(page, () => { Editor.select(null); Editor.seek(3.1); });
  await page.keyboard.press('Control+Shift+d');
  now = await clips(page);
  assert.deepEqual([now.y.transition, frames(now.y.transitionDuration)], ['dissolve', 25], 'Ctrl+Shift+D: crossfade');
  // The default length dialog.
  await state(page, () => document.querySelector('.edit-menu [data-command="transitionDefaults"]').click());
  const dialog = page.locator('dialog.studio-dialog[open]');
  await dialog.locator('[name=video]').fill('10');
  await dialog.locator('[name=audio]').fill('00:00:00:20');
  await dialog.locator('button.primary').click();
  await state(page, () => Editor.editProject(p => { const b = p.clips.find(c => c.id === 'b'); b.transition = 'none'; delete b.transitionBefore; delete b.transitionDuration; }));
  await state(page, () => { Editor.select('a'); Editor.seek(3); });
  await blur(page);
  await page.keyboard.press('Control+d');
  now = await clips(page);
  assert.deepEqual([frames(now.b.transitionDuration), frames(now.b.transitionBefore)], [10, 5], 'the default length applies');
  // The inspector: length typed as timecode or frames, and the alignment.
  await state(page, () => Editor.select('b'));
  await settle(page);
  const length = page.locator('[data-transition-length]');
  await length.fill('00:00:00:20');
  await length.press('Enter');
  now = await clips(page);
  assert.deepEqual([frames(now.b.transitionDuration), frames(now.b.transitionBefore)], [20, 10], 'length as timecode keeps it centred');
  await page.locator('[data-transition-align]').selectOption('end');
  now = await clips(page);
  assert.equal(frames(now.b.transitionBefore), 20, 'end at the cut');
  await page.locator('[data-transition-length]').fill('8');
  await page.locator('[data-transition-length]').press('Enter');
  now = await clips(page);
  assert.deepEqual([frames(now.b.transitionDuration), frames(now.b.transitionBefore)], [8, 8], 'frames, still ending at the cut');
  await page.locator('[data-transition-align]').selectOption('start');
  assert.equal(frames((await clips(page)).b.transitionBefore), 0);
  // Locked: refused.
  await state(page, () => Editor.setTrackState(1, 'video', {locked: true}));
  await state(page, () => { Editor.select(null); Editor.seek(6); document.querySelectorAll('.toast').forEach(n => n.remove()); });
  await blur(page);
  await page.keyboard.press('Control+d');
  assert.match(await toast(page), /Unlock video track 1/);
  await state(page, () => Editor.setTrackState(1, 'video', {locked: false}));
  await state(page, () => localStorage.removeItem('splice.transitionDefaults'));
  console.log('Transitions: Ctrl+D centred 1 s, start-at-cut without a head handle, Ctrl+Shift+D crossfade, default length, inspector length and alignment, locked refused.');
}

// 5. Waveform zoom and decibel scale: dialogue at −29 dBFS has height; the peaks are fetched once.
async function waveforms(page, temp) {
  const quiet = path.join(temp, 'quiet-dialogue.wav');
  // Peaks at −29 dBFS (0.0355 of full scale), as quiet dialogue.
  ffmpeg(['-y', '-f', 'lavfi', '-i', "aevalsrc='0.0355*sin(2*PI*220*t)':s=48000:d=4", '-ac', '2', quiet]);
  await load(page, {});
  await state(page, () => SpliceWorkspace.setWaveView({zoom: 1, log: false}));
  let requests = 0;
  const count = request => { if (request.url().includes('/api/media/waveform')) requests++; };
  page.on('request', count);
  await state(page, file => Editor.addMedia([{name: 'quiet-dialogue.wav', splicePath: file, webkitRelativePath: ''}]), quiet);
  await page.waitForFunction(() => Editor.get().project.media.some(m => m.name === 'quiet-dialogue.wav' && m.duration > 3));
  await state(page, () => {
    const item = Editor.get().project.media.find(m => m.name === 'quiet-dialogue.wav');
    Editor.editProject(p => { p.clips.push({id: 'q', mediaId: item.id, type: 'audio', track: -1, start: 0, duration: 4, in: 0, volume: 100, transition: 'none', title: ''}); });
  });
  const height = () => page.waitForFunction(() => {
    const canvas = document.querySelector('[data-clip="q"] canvas.clip-wave');
    if (!canvas || canvas.width < 2) return false;
    const data = canvas.getContext('2d').getImageData(0, 0, canvas.width, canvas.height).data;
    let top = canvas.height, bottom = -1;
    for (let y = 0; y < canvas.height; y++) for (let x = 0; x < canvas.width; x++) if (data[(y * canvas.width + x) * 4 + 3] > 0) { top = Math.min(top, y); bottom = Math.max(bottom, y); }
    return bottom >= 0 && (bottom - top + 1) / canvas.height;
  }).then(handle => handle.jsonValue());
  const linear = await height();
  await page.locator('#wave-log').click();
  const decibels = await height();
  await page.locator('#wave-log').click();
  await page.locator('#wave-zoom').selectOption('8');
  const zoomed = await height();
  await page.locator('#wave-zoom').selectOption('1');
  page.off('request', count);
  assert.ok(linear < .1, 'linear −29 dBFS draws nearly flat: ' + linear);
  assert.ok(decibels > .35, 'the dB scale gives it height: ' + decibels);
  assert.ok(zoomed > linear * 4, 'x8 zoom: ' + zoomed + ' vs ' + linear);
  assert.equal(requests, 1, 'the peaks are fetched once and redrawn from the cache');
  console.log(`Waveforms: −29 dBFS dialogue ${Math.round(linear * 100)} % of the lane linear, ${Math.round(decibels * 100)} % in dB, ${Math.round(zoomed * 100)} % at x8; one peaks request.`);
}

// 6. The export range typed as timecode, and "Use timeline In/Out".
async function exportRange(page) {
  await load(page, {clips: [pic('a', 'ridge', 1, 0, 8)], startTimecode: 90000, marks: {in: 2, out: 4}});
  await state(page, () => SpliceDialogs.exportVideo());
  const form = page.locator('dialog[open] form');
  assert.equal(await form.locator('[name=rangeMode]').inputValue(), 'custom');
  assert.deepEqual([await form.locator('[name=rangeInTc]').inputValue(), await form.locator('[name=rangeOutTc]').inputValue()], ['01:00:02:00', '01:00:03:24']);
  await form.locator('[name=rangeInTc]').fill('01:00:01:00');
  await form.locator('[name=rangeInTc]').press('Enter');
  await form.locator('[name=rangeOutTc]').fill('01:00:05:12');
  await form.locator('[name=rangeOutTc]').press('Enter');
  const seconds = await state(page, () => { const e = document.querySelector('dialog[open] form').elements; return [e.rangeStart.valueAsNumber, e.rangeEnd.valueAsNumber]; });
  assert.deepEqual(seconds, [1, 5.52], 'In 01:00:01:00, Out 01:00:05:12 included');
  assert.match(await form.locator('.export-range-help').textContent(), /Duration 00:00:04:13 \(113 frames\)/);
  // Out before In: refused, the range unchanged.
  await form.locator('[name=rangeOutTc]').fill('01:00:00:12');
  await form.locator('[name=rangeOutTc]').press('Enter');
  assert.match(await form.locator('[name=rangeOutTc]').evaluate(input => input.validationMessage), /Out must be on or after In/);
  assert.equal(await state(page, () => document.querySelector('dialog[open] form').elements.rangeEnd.valueAsNumber), 5.52);
  await form.locator('.export-use-marks').click();
  const marked = await state(page, () => { const e = document.querySelector('dialog[open] form').elements; return [e.rangeStart.valueAsNumber, e.rangeEnd.valueAsNumber, e.rangeInTc.value, e.rangeOutTc.value]; });
  assert.deepEqual(marked, [2, 4, '01:00:02:00', '01:00:03:24'], 'Use timeline In/Out');
  await state(page, () => document.querySelector('dialog[open]').close());
  console.log('Export range: typed In/Out timecode (Out included), a refused Out before In, and Use timeline In/Out.');
}

// 7. A speed ramp on a J/L-cut clip is refused with why and what to do.
async function rampOnJCut(page) {
  await load(page, {clips: [pic('v', 'cam', 1, 1, 3, {in: 1, linkGroup: 'g'}), snd('s', 'cam', -1, .5, 3.5, {in: .5, linkGroup: 'g'})]});
  await state(page, () => { Editor.select('v'); Editor.seek(2); });
  await settle(page);
  const group = page.locator('[data-fx-group="speed"]');
  if (await group.locator('.fx-body').evaluate(node => node.hidden)) await group.locator('[data-fx-summary]').click();
  await page.locator('[data-fx-preset="smoothSlowMo"]').click();
  await settle(page);
  assert.match(await toast(page), /J- or L-cut.*sound starts or ends at a different time.*straight cut.*Ctrl\/Cmd\+L/);
  assert.equal((await clips(page)).v.keyframes?.speed, undefined);
  console.log('Ramp on a J-cut: refused, saying why and how (straight cut, or unlink).');
}

// 9. Friendly errors: each kind of raw text, and real failures in each area.
async function friendlyErrors(page, temp) {
  const kinds = await state(page, () => Object.fromEntries([
    ['disk-full', "[Errno 28] No space left on device: '/scratch/x.mp4'"], ['file-too-large', 'av_interleaved_write_frame(): File too large'],
    ['permission', "[Errno 13] Permission denied: '/Volumes/A'"], ['missing', 'ffmpeg: /media/a.mov: No such file or directory'],
    ['memory', 'MemoryError'], ['raw-decoder', 'braw-decode exited with code 1'], ['codec', "Unknown encoder 'libx265'"],
    ['unreadable', 'moov atom not found'], ['unreadable', 'not well-formed (invalid token): line 1, column 0'],
    ['engine', 'Failed to fetch'], ['timeout', 'The operation timed out.'], ['stopped', 'ffmpeg was killed by signal 9'],
    ['stopped', ''], ['stopped', 'FFmpeg render failed:'], ['stopped', 'FFmpeg render failed (stopped by signal 9 (SIGKILL: it was killed)).'],
    ['file-too-large', 'FFmpeg render failed (stopped by signal 25 (SIGXFSZ: the file size limit was exceeded)).'],
    ['permission', 'The render scratch folder /var/tmp/x/scratch is not writable.'], ['internal', "KeyError: 'clips'"],
  ].map(([kind, raw], index) => [index, [kind, SpliceErrors.explain(raw, 'export').kind, SpliceErrors.explain(raw, 'export').message]])));
  for (const [expected, got, message] of Object.values(kinds)) {
    assert.equal(got, expected, message);
    assert.ok(/^The export failed: [A-Za-z].*\.$/.test(message), message);
  }
  // Splice's own messages pass through as they are.
  assert.equal(await state(page, () => SpliceErrors.explain('Choose at least one format.', 'export').message), 'Choose at least one format.');
  // ... but no folder path in the plain message: only its last name, the full text behind Details.
  const own = await state(page, () => SpliceErrors.explain('Could not open /Volumes/CARD_A/clips/A001.mov for reading.', 'export'));
  assert.deepEqual([own.message, own.detail], ['Could not open “A001.mov” for reading.', 'Could not open /Volumes/CARD_A/clips/A001.mov for reading.']);
  // An API error reply: its "error" text, never the JSON body or an HTML page.
  const replies = await state(page, async () => Promise.all([
    new Response(JSON.stringify({error: 'No such sequence.'}), {status: 400}), new Response('<html>Bad gateway</html>', {status: 502}),
    new Response('', {status: 500})].map(async reply => (await SpliceErrors.responseError(reply, 'It failed')).message)));
  assert.deepEqual(replies, ['No such sequence.', 'It failed (HTTP 502).', 'It failed (HTTP 500).']);

  // Interchange: a broken FCPXML through the Import timeline dialog.
  const broken = path.join(temp, 'broken.fcpxml');
  fs.writeFileSync(broken, '<fcpxml version="1.10"><resources><format id="r1"</resources>');
  await state(page, () => document.getElementById('import-timeline').click());
  const dialog = page.locator('dialog[open]');
  await dialog.locator('input[type=file]').setInputFiles(broken);
  await dialog.locator('button[type=submit], button.primary').last().click();
  await dialog.locator('.friendly-error').waitFor();
  const interchange = await dialog.locator('.friendly-error').evaluate(node => ({kind: node.dataset.errorKind, text: node.querySelector('.friendly-message').textContent,
    detail: node.querySelector('details pre')?.textContent}));
  assert.equal(interchange.kind, 'unreadable', JSON.stringify(interchange));
  assert.match(interchange.text, /^The timeline could not be read or written: the file is damaged/);
  assert.match(interchange.detail, /not well-formed|mismatched|unclosed|invalid/i);
  await capture(page, 'friendly-error-interchange');
  await state(page, () => document.querySelector('dialog[open]').close());

  // Link: a folder Splice may not read.
  const locked = path.join(temp, 'locked-card');
  fs.mkdirSync(locked); fs.chmodSync(locked, 0o000);
  try {
    const listed = await state(page, async folder => {
      const response = await fetch('/api/files?path=' + encodeURIComponent(folder));
      return (await response.json()).error || '';
    }, locked);
    const link = await state(page, raw => SpliceErrors.explain(raw, 'link'), listed);
    if (process.getuid?.() !== 0) {
      assert.equal(link.kind, 'permission', listed);
      assert.match(link.message, /^Splice could not link this media: Splice is not allowed/);
    }
  } finally { fs.chmodSync(locked, 0o700); }

  // Proxy: a ProRes file whose pictures are damaged links (its header is fine) but builds no
  // proxy; the Proxies panel says so plainly, FFmpeg's own words behind Details.
  const damaged = path.join(temp, 'A001_C002.mov');
  ffmpeg(['-y', '-f', 'lavfi', '-i', 'color=c=red:s=320x180:r=25:d=2', '-c:v', 'prores_ks', '-profile:v', '0', '-movflags', '+faststart', damaged]);
  const bytes = fs.readFileSync(damaged), body = bytes.indexOf('mdat');
  for (let k = body + 64; k < bytes.length; k++) bytes[k] = (k * 37) & 255;
  fs.writeFileSync(damaged, bytes);
  await state(page, file => Editor.addMedia([{name: 'A001_C002.mov', splicePath: file, webkitRelativePath: ''}]), damaged);
  await page.locator('#proxy-queue').click({timeout: 30000});
  const failedProxy = page.locator('.proxy-state.is-failed .friendly-error');
  await failedProxy.first().waitFor({timeout: 120000});
  const proxy = await failedProxy.first().evaluate(node => ({kind: node.dataset.errorKind, text: node.querySelector('.friendly-message').textContent,
    detail: node.querySelector('details pre')?.textContent || ''}));
  assert.equal(proxy.kind, 'unreadable', JSON.stringify(proxy));
  assert.match(proxy.text, /^The proxy could not be built: the file is damaged/);
  assert.match(proxy.detail, /Invalid data|invalid frame|decod/i);
  await failedProxy.first().locator('summary').click();
  for (const size of SIZES) { await page.setViewportSize(size); await settle(page); await capture(page, 'friendly-error-proxy'); }
  await page.setViewportSize(SIZES[0]);
  await state(page, () => document.querySelector('dialog[open]')?.close());

  // Export: a queued render whose source is deleted before it runs (the queue held meanwhile).
  const doomed = path.join(temp, 'doomed.mp4');
  ffmpeg(['-y', '-f', 'lavfi', '-i', 'color=c=red:s=160x90:r=25:d=2', '-pix_fmt', 'yuv420p', doomed]);
  await load(page, {});
  await state(page, file => Editor.addMedia([{name: 'doomed.mp4', splicePath: file, webkitRelativePath: ''}]), doomed);
  await page.waitForFunction(() => Editor.get().project.media.some(m => m.name === 'doomed.mp4' && m.duration > 1));
  await state(page, () => {
    const item = Editor.get().project.media.find(m => m.name === 'doomed.mp4');
    Editor.editProject(p => { p.clips.push({id: 'd', mediaId: item.id, type: 'video', track: 1, start: 0, duration: 2, in: 0, color: {}, volume: 100, transition: 'none', title: '', embeddedAudio: false}); });
  });
  const exportDialog = '.studio-dialog[data-dialog=export]', queueDialog = '.studio-dialog[data-dialog=queue]';
  await state(page, () => SpliceDialogs.exportVideo());
  await page.locator(`${exportDialog} .export-open-queue`).click();
  await page.locator(`${queueDialog} .queue-pause`).click();
  await page.waitForFunction(() => document.querySelector('.studio-dialog[data-dialog=queue] .queue-pause').textContent === 'Resume queue');
  await page.locator(`${queueDialog} footer button`).click();
  await state(page, () => document.querySelectorAll('.studio-dialog[data-dialog=export] details').forEach(node => { node.open = true; }));
  await page.locator(`${exportDialog} [name=outputName]`).fill('Doomed render');
  await page.locator(`${exportDialog} .export-add-queue`).click();
  await page.locator(queueDialog).waitFor();
  fs.rmSync(doomed);
  await page.locator(`${queueDialog} .queue-pause`).click();
  const failedRender = page.locator(`${queueDialog} .queue-job`, {hasText: 'Doomed render'}).locator('.queue-error .friendly-error');
  await failedRender.waitFor({timeout: 120000});
  const rendered = await failedRender.evaluate(node => ({kind: node.dataset.errorKind || '', text: node.querySelector('.friendly-message').textContent,
    detail: node.querySelector('details pre')?.textContent || ''}));
  assert.ok(!/Traceback|\[Errno|@ 0x|No such file/.test(rendered.text), 'no raw tool text in the message: ' + JSON.stringify(rendered));
  assert.match(rendered.text + rendered.detail, /missing|offline|No such file|Relink/i, JSON.stringify(rendered));
  await state(page, () => document.querySelectorAll('dialog[open]').forEach(dialog => dialog.close()));
  assert.equal(rendered.kind, '', 'Splice\'s own plain message passes through as it is');
  // A render FFmpeg itself fails: the damaged ProRes from above, exported directly.
  await load(page, {});
  await state(page, file => Editor.addMedia([{name: 'A001_C002.mov', splicePath: file, webkitRelativePath: ''}]), damaged);
  await page.waitForFunction(() => Editor.get().project.media.some(m => m.name === 'A001_C002.mov' && m.duration > 1));
  await state(page, () => {
    const item = Editor.get().project.media.find(m => m.name === 'A001_C002.mov');
    Editor.editProject(p => { p.clips.push({id: 'x', mediaId: item.id, type: 'video', track: 1, start: 0, duration: 2, in: 0, color: {}, volume: 100, transition: 'none', title: '', embeddedAudio: false}); });
  });
  await state(page, () => SpliceDialogs.exportVideo());
  await page.locator(`${exportDialog} [type=submit]`).click();
  const failedExport = page.locator(`${exportDialog} .render-state .friendly-error`);
  await failedExport.waitFor({timeout: 120000});
  const direct = await failedExport.evaluate(node => ({kind: node.dataset.errorKind || '', text: node.querySelector('.friendly-message').textContent,
    detail: node.querySelector('details pre')?.textContent || ''}));
  assert.equal(direct.kind, 'unreadable', JSON.stringify(direct));
  assert.match(direct.text, /^The export failed: the file is damaged/);
  assert.ok(direct.detail.length > 10, 'the tool text is behind Details');
  await failedExport.locator('summary').click();
  await page.locator(`${exportDialog} .render-state`).scrollIntoViewIfNeeded();
  for (const size of SIZES) { await page.setViewportSize(size); await settle(page); await page.locator(`${exportDialog} .render-state`).scrollIntoViewIfNeeded(); await capture(page, 'friendly-error-export'); }
  await page.setViewportSize(SIZES[0]);
  await state(page, () => document.querySelectorAll('dialog[open]').forEach(dialog => dialog.close()));

  // Camera RAW: a damaged DNG's preview decode fails; the RAW panel says so plainly.
  const raw = await state(page, () => {
    const node = document.createElement('div');
    SpliceErrors.show(node, 'dng: Invalid data found when processing input (truncated strip at offset 4096)', 'raw');
    return {kind: node.firstChild.dataset.errorKind, text: node.querySelector('.friendly-message').textContent, details: !!node.querySelector('details')};
  });
  assert.deepEqual(raw, {kind: 'unreadable', text: 'The camera RAW file could not be decoded: the file is damaged or not in a format Splice understands.', details: true});
  console.log('Friendly errors: ' + Object.keys(kinds).length + ' raw texts classed; real interchange, link, proxy and export failures shown plainly with Details.');
}

const only = process.env.SPLICE_ONLY?.split(',');
async function main() {
  const splice = await startSplice('splice-ergonomics-');
  try {
    const {page, errors} = await openPage(splice, SIZES[0]);
    for (const [name, run] of [['matchFrame', matchFrame], ['trimMode', trimMode], ['markers', markers], ['transitions', transitions],
      ['waveforms', waveforms], ['exportRange', exportRange], ['rampOnJCut', rampOnJCut], ['friendlyErrors', friendlyErrors]]) {
      if (only && !only.includes(name)) continue;
      await run(page, splice.temp);
    }
    assert.deepEqual(errors, []);
  } finally {
    await splice.stop();
  }
}
main().catch(error => { console.error(error); process.exitCode = 1; });
