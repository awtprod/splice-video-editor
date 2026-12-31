/* The editor checks every edit before it lands (engine.js validateProject and the overlap, link and
 * lock checks), and skips clips and media an earlier edit already passed. These edits must be
 * refused or accepted exactly as when every check ran on the whole project, with the same message:
 * the expected messages below were recorded from the editor before the checks learned to skip.
 * Then: committed clips and media are frozen in test runs; a clip's media changed the way relinking
 * does, in the middle of a drag, has the clip checked against its new media; and a nested preview
 * arriving reaches the undo states that hold its item.
 * SPLICE_ONLY=<name>[,<name>] runs chosen scenarios. */
const assert = require('node:assert/strict');
const path = require('node:path');
const {root, startSplice, openPage} = require('./browser-harness.cjs');

// A timeline like timeline-fuzz.cjs's: 24 linked shots on V1/A1, 14 loose clips on V2, titles,
// music, markers, a multicam clip, a nested sequence and a speed ramp.
async function build(page) {
  const files = ['ridge.mp4', 'lake.mp4', 'forest.mp4', 'valley.mp4', 'score.wav'].map(name => path.join(root, 'assets', name));
  await page.evaluate(() => SpliceSession.newProject({name: 'Checks', width: 1920, height: 1080, fps: 25}));
  await page.locator('#media-input').setInputFiles(files);
  await page.waitForFunction(n => Editor.get().project.media.length >= n, files.length, {timeout: 30000});
  await page.evaluate(() => {
    const p0 = Editor.get().project, fps = p0.fps;
    const videos = p0.media.filter(m => m.type === 'video'), music = p0.media.find(m => m.type === 'audio');
    let s = 11; const r = () => { s = (s * 16807) % 2147483647; return s / 2147483647; };
    const color = {brightness: 100, contrast: 100, saturation: 100};
    Editor.editProject(p => {
      let t = 0;
      for (let i = 0; i < 24; i++) {
        const m = videos[i % videos.length], length = 25 + Math.floor(r() * 100), duration = length / fps;
        const first = Math.floor(r() * Math.max(1, (m.duration || 5) * fps - length - 1));
        const base = {mediaId: m.id, start: t, duration, in: Math.max(0, first) / fps, title: '', volume: 100, transition: 'none', linkGroup: 'g' + i};
        p.clips.push({...base, id: 'v' + i, type: 'video', track: 1, color: {...color}, embeddedAudio: false});
        p.clips.push({...base, id: 'a' + i, type: 'audio', track: -1});
        t += duration + (i % 7 === 3 ? 1 : 0);
      }
      let u = 0.4;
      for (let i = 0; i < 14; i++) {
        const m = videos[(i + 1) % videos.length], length = i % 6 === 5 ? 1 : 20 + Math.floor(r() * 60);
        const clip = {id: 'w' + i, mediaId: m.id, type: 'video', track: 2, start: u, duration: length / fps, in: 0, title: '', volume: 100,
          transition: 'none', color: {...color}, embeddedAudio: i % 5 === 1};
        if (i % 4 === 2) clip.colorLabel = 'red';
        if (i % 9 === 4) clip.enabled = false;
        if (i % 3 === 0) clip.transform = {scale: 50, x: 20, y: -10, rotation: 0};
        p.clips.push(clip);
        u += length / fps + .4 + r() * 2;
      }
      for (let i = 0; i < 6; i++) p.clips.push({id: 't' + i, mediaId: null, type: 'title', track: 3, start: i * 9 + 2, duration: 3, in: 0,
        title: 'Lower third ' + i, color: {...color}, volume: 100, transition: 'none'});
      for (let i = 0; i < 5; i++) p.clips.push({id: 's' + i, mediaId: music.id, type: 'audio', track: -2, start: i * 12,
        duration: Math.min(8, music.duration || 8), in: 0, volume: 80, transition: 'none'});
      p.markers = Array.from({length: 6}, (_, i) => ({id: 'm' + i, name: 'Marker ' + (i + 1), time: Math.round(i * 7.3 * fps) / fps}));
    });
    const multicam = SpliceMulticam.createMulticam({name: 'MC', angleMediaIds: videos.slice(0, 2).map(m => m.id), syncMethod: 'start', audioMode: 'follow'});
    Editor.seek(Editor.get().project.duration + 2);
    Editor.addToTimeline(multicam.id);
    SpliceNested.nestSelection(['w2', 'w3'], {name: 'Checks Nest'});
    Editor.editProject(p => {
      const clip = p.clips.find(c => c.id === 'w6'), ramp = SpliceEffects.presetRamp('speedUp', clip.duration);
      clip.keyframes = {...(clip.keyframes || {}), speed: ramp.keys}; clip.duration = Math.round(ramp.duration * fps) / fps;
    });
    Editor.seek(3.3); Editor.select('v1');
  });
}

const invalidClip = 'This project file has an invalid clip.', invalidMedia = 'This project file has invalid media.';
const past24h = 'This project file has a clip placed past 24 hours on the timeline.';
const aligned = 'Linked audio and video must stay aligned.', together = 'Linked audio and video must be edited together.';
const multicamRamp = 'Speed ramps on multicam clips are not supported. Flatten the multicam clip first.';
// The editor's message for each case below, or null when it is accepted.
const EXPECTED = {
  negStart: invalidClip,
  nanDuration: invalidClip,
  zeroDuration: invalidClip,
  negIn: invalidClip,
  past24h: past24h,
  past24hRipple: past24h,
  negRipple: invalidClip,
  nanRipple: invalidClip,
  infStart: invalidClip,
  stringStart: invalidClip,
  missingMedia: invalidClip,
  dupId: invalidClip,
  dupIdShared: invalidClip,
  nullClip: "Cannot read properties of null (reading 'keyframes')",
  badType: invalidClip,
  badTrack: invalidClip,
  badLabel: invalidClip,
  badLink: invalidClip,
  overlapMove: 'Move blocked: video track 2 already has a clip there.',
  overlapMany: 'Move blocked: video track 2 already has a clip there.',
  overlap20: aligned,
  overlapNew: 'Move blocked: video track 1 already has a clip there.',
  overlapAudio: 'Move blocked: audio track 2 already has a clip there.',
  linkDrift: aligned,
  linkDriftIn: aligned,
  linkRemoveOne: together,
  linkRegroup: together,
  badMedia: invalidMedia,
  badMediaName: invalidMedia,
  dupMedia: invalidMedia,
  dupMediaShared: invalidMedia,
  subclipCycle: 'Circular subclip reference.',
  subclipMissing: 'Subclip references missing parent media.',
  multicamMissing: 'Multicam angle references missing media.',
  multicamNested: 'Nested multicam clips are not supported.',
  removeMedia: invalidClip,
  nestCycle: 'Circular nested sequence reference.',
  nestDeep: 'Circular nested sequence reference.',
  nestBadInner: invalidClip,
  lockedMove: 'Unlock video track 1 before editing.',
  badKeyframes: 'This project file has invalid keyframes.',
  badEffects: 'This project file has invalid effects: Invalid crop left.',
  badGrade: null,
  badTitle: 'A title in this project has invalid text.',
  badTransClock: 'This project file has an invalid transition clock.',
  badAudioTrans: 'This project file has an invalid sound transition.',
  badChannel: 'This project file has an invalid channel mapping.',
  badSettings: 'This project file has invalid settings or timeline data.',
  badTrackState: 'This project file has invalid track controls.',
  stabilizeNest: 'Stabilize the clips inside a nested or multicam clip, or a video clip',
  rampMulticam: multicamRamp,
  moveAndBreakMedia: invalidMedia,
  moveToMulticamRamp: multicamRamp,
  mediaBecomesMulticam: multicamRamp,
  mediaBecomesNestedStab: null,
  valid: null,
  validMove: null,
};
// The cases, each an edit of the draft project (lockedMove locks V1 around its edit, in malformedEdits).
const defineCases = () => {
  window.__editCases = {
    negStart: p => { p.clips.find(c => c.id === 'w0').start = -1; },
    nanDuration: p => { p.clips.find(c => c.id === 'w0').duration = NaN; },
    zeroDuration: p => { p.clips.find(c => c.id === 'w1').duration = 0; },
    negIn: p => { p.clips.find(c => c.id === 'w1').in = -0.5; },
    past24h: p => { p.clips.find(c => c.id === 'w1').start = 24 * 3600; },
    // A ripple moves every later clip on a lane: moved clips are trusted only where they land on the timeline.
    past24hRipple: p => { for (const c of p.clips) if (c.track === 2) c.start += 24 * 3600 - 10; },
    negRipple: p => { for (const c of p.clips) if (c.track === 2) c.start -= 5; },
    nanRipple: p => { for (const c of p.clips) if (c.track === 2) c.start = c.start + NaN; },
    infStart: p => { p.clips.find(c => c.id === 'w4').start = Infinity; },
    stringStart: p => { p.clips.find(c => c.id === 'w4').start = '3'; },
    missingMedia: p => { p.clips.find(c => c.id === 'w5').mediaId = 'nope'; },
    dupId: p => { p.clips.push({...p.clips.find(c => c.id === 'w5'), start: 500}); },
    dupIdShared: p => { const c = p.clips.find(c => c.id === 'w5'); p.clips.push(c); },
    nullClip: p => { p.clips.push(null); },
    badType: p => { p.clips.find(c => c.id === 'w5').type = 'image'; },
    badTrack: p => { p.clips.find(c => c.id === 'w5').track = NaN; },
    badLabel: p => { p.clips.find(c => c.id === 'w5').colorLabel = 5; },
    badLink: p => { p.clips.find(c => c.id === 'w5').linkGroup = 7; },
    overlapMove: p => { const a = p.clips.find(c => c.id === 'w0'), b = p.clips.find(c => c.id === 'w1'); a.start = b.start; },
    overlapMany: p => { for (const c of p.clips) if (c.track === 2) c.start = 1; },
    overlap20: p => { let i = 0; for (const c of p.clips) if (c.type === 'video' && c.track === 1 && i++ < 20) c.start += 0.2; },
    overlapNew: p => { const b = p.clips.find(c => c.id === 'v3'); p.clips.push({...b, id: 'new1', linkGroup: undefined}); },
    overlapAudio: p => { const b = p.clips.find(c => c.id === 's1'); p.clips.find(c => c.id === 's0').start = b.start + 0.5; },
    linkDrift: p => { p.clips.find(c => c.id === 'v2').start += 0.4; },
    linkDriftIn: p => { p.clips.find(c => c.id === 'v2').in += 0.4; },
    // A removed clip's link group is checked too: its partner may not stay behind alone.
    linkRemoveOne: p => { p.clips = p.clips.filter(c => c.id !== 'a2'); },
    linkRegroup: p => { p.clips.find(c => c.id === 'a2').linkGroup = 'g3'; },
    badMedia: p => { p.media[0].duration = -1; },
    badMediaName: p => { p.media[0].name = 5; },
    dupMedia: p => { p.media.push({...p.media[0]}); },
    dupMediaShared: p => { p.media.push(p.media[0]); },
    subclipCycle: p => { const m = p.media[0], n = p.media[1]; m.parentMediaId = n.id; n.parentMediaId = m.id; },
    subclipMissing: p => { p.media[1].parentMediaId = 'nope'; },
    multicamMissing: p => { const m = p.media.find(m => m.multicam); m.multicam.angles[0].mediaId = 'nope'; },
    multicamNested: p => { const m = p.media.find(m => m.multicam); m.multicam.angles[0].mediaId = m.id; },
    // The clip is unchanged, but its media is gone: a trusted clip is trusted only beside its own media object.
    removeMedia: p => { const id = p.clips.find(c => c.id === 'w5').mediaId; p.media = p.media.filter(m => m.id !== id); },
    nestCycle: p => { const m = p.media.find(m => m.nestedProject); const inner = m.nestedProject; inner.media.push({...m, nestedProject: structuredClone(inner)}); },
    nestDeep: p => { const m = p.media.find(m => m.nestedProject); let cur = m; for (let i = 0; i < 6; i++) { const copy = {...structuredClone(cur), id: 'deep' + i}; cur.nestedProject = {...structuredClone(cur.nestedProject), media: [...cur.nestedProject.media, copy]}; cur = cur.nestedProject.media.at(-1); } },
    nestBadInner: p => { const m = p.media.find(m => m.nestedProject); m.nestedProject.clips[0].start = -3; },
    badKeyframes: p => { p.clips.find(c => c.id === 'w7').keyframes = {opacity: [{time: 'x', value: 1}]}; },
    badEffects: p => { p.clips.find(c => c.id === 'w7').effects = {crop: {left: 'bad'}}; },
    badGrade: p => { p.clips.find(c => c.id === 'w7').color = {grade: {bogus: true}}; },
    badTitle: p => { p.clips.find(c => c.id === 't1').title = 5; },
    badTransClock: p => { p.clips.find(c => c.id === 'w7').transitionClock = {origin: 0, rate: 2, duration: 1}; },
    badAudioTrans: p => { p.clips.find(c => c.id === 's2').audioTransition = 'boom'; },
    badChannel: p => { p.clips.find(c => c.id === 's2').channelMap = 'xx'; },
    badSettings: p => { p.fps = 0; },
    badTrackState: p => { p.trackState = {'video:0': {locked: true}}; },
    stabilizeNest: p => { const m = p.media.find(m => m.nestedProject); const c = p.clips.find(c => c.mediaId === m.id && c.type === 'video'); c.effects = {...(c.effects || {}), stabilize: {smoothing: 50}}; },
    rampMulticam: p => { const m = p.media.find(m => m.multicam); const c = p.clips.find(c => c.mediaId === m.id && c.type === 'video'); c.keyframes = {speed: [{time: 0, value: 100}, {time: 1, value: 200}]}; },
    // A clip that only moved, while its media is broken in the same edit.
    moveAndBreakMedia: p => { const c = p.clips.find(c => c.id === 'w8'); c.start += 0.04; const m = p.media.find(m => m.id === c.mediaId); m.duration = NaN; },
    moveToMulticamRamp: p => { const ramped = p.clips.find(c => c.keyframes?.speed?.length); const mc = p.media.find(m => m.multicam); ramped.start += 0.04; ramped.mediaId = mc.id; },
    // The clip is unchanged (shared with the previous state); its media object is replaced by one it is invalid with.
    mediaBecomesMulticam: p => { const ramped = p.clips.find(c => c.keyframes?.speed?.length && c.type === 'video'); const mc = p.media.find(m => m.multicam); const i = p.media.findIndex(m => m.id === ramped.mediaId); p.media[i] = {...structuredClone(mc), id: ramped.mediaId, name: 'swapped'}; },
    mediaBecomesNestedStab: p => { const c = p.clips.find(c => c.id === 'w9'); c.effects = {...(c.effects || {}), stabilize: {smoothing: 40}}; },
    valid: p => { p.clips.find(c => c.id === 'w8').colorLabel = 'blue'; },
    validMove: p => { for (const c of p.clips) if (c.track === 2) c.start += 0.04; },
  };
};

async function malformedEdits(page) {
  await build(page);
  await page.evaluate(defineCases);
  const wrong = [];
  for (const [name, expected] of Object.entries(EXPECTED)) {
    const result = await page.evaluate(name => {
      const revision = Editor.get().revision;
      let error = null;
      try {
        if (name === 'lockedMove') {
          Editor.setTrackState(1, 'video', {locked: true});
          Editor.editProject(p => { p.clips.find(c => c.id === 'v5').start += 0.04; p.clips.find(c => c.id === 'a5').start += 0.04; });
        } else Editor.editProject(window.__editCases[name]);
      } catch (e) { error = String(e.message).slice(0, 160); }
      finally { if (name === 'lockedMove') Editor.setTrackState(1, 'video', {locked: false}); }
      const accepted = Editor.get().revision !== revision && !error;
      // Undo an accepted case so that every case starts from the same project.
      if (accepted && !['valid', 'validMove'].includes(name)) Editor.undo();
      return {accepted, error};
    }, name);
    const ok = expected === null ? result.accepted && result.error === null : !result.accepted && result.error === expected;
    if (!ok) wrong.push(`${name}: expected ${expected === null ? 'accepted' : JSON.stringify(expected)}, got ${result.error === null ? (result.accepted ? 'accepted' : 'no change') : JSON.stringify(result.error)}`);
  }
  assert.deepEqual(wrong, [], 'every malformed edit is refused with the message the full check gives');
  console.log(`${Object.keys(EXPECTED).length} malformed and valid edits: refused or accepted as by the full check, with its messages.`);
}

// Every clip and media object the checks trust is frozen in test runs (the harness sets the flag),
// so a write to one anywhere in the app fails loudly instead of slipping past the checks.
async function frozen(page) {
  if (!await page.evaluate(() => Editor.get().project.clips.some(c => c.id === 'w8'))) await build(page);
  assert.deepEqual(await page.evaluate(() => {
    const p = Editor.get().project, media = p.media.find(m => m.type === 'video'), clip = p.clips.find(c => c.id === 'w8');
    let thrown = null;
    try { Object.assign(media, {raw: true}); } catch (error) { thrown = error.name; }
    return {media: Object.isFrozen(media), clip: Object.isFrozen(clip), thrown, raw: media.raw === true};
  }), {media: true, clip: true, thrown: 'TypeError', raw: false}, 'committed media and clips are frozen in test runs');
  console.log('Committed clips and media are frozen in test runs: writing to one throws.');
}

// relinkMediaItem in the middle of a drag (an open gesture, where snapshot() keeps the current
// state's objects) used to write the new file's details onto the media object the stabilized
// clip had been checked with; the next edit then skipped both and let the clip stabilize a camera
// RAW file. The replacement is now a new media object, so the clip is checked against it.
async function relinkToRaw(page) {
  if (!await page.evaluate(() => Editor.get().project.clips.some(c => c.id === 'w10'))) await build(page);
  const stabilizeRaw = 'Splice cannot stabilize a camera RAW clip yet. Stabilize an exported copy of the clip instead.';
  for (const during of ['a drag', 'no gesture']) {
    const result = await page.evaluate(async gesture => {
      const id = Editor.get().project.clips.find(c => c.id === 'w10').mediaId;
      const original = Editor.get().project.media.find(m => m.id === id), importFile = SpliceMedia.importFile;
      // The new file decodes as camera RAW, otherwise like the original (with sound, which the
      // linked sound clips on this source need), so the relink itself is allowed.
      SpliceMedia.importFile = async () => { const {id: _, ...rest} = original;
        return {...rest, raw: true, rawFormat: 'dng', audioChannels: Math.max(2, rest.audioChannels || 0), audioStreams: Math.max(1, rest.audioStreams || 0)}; };
      const revision = Editor.get().revision;
      if (gesture) Editor.beginGesture();
      let error = null;
      try {
        Editor.editProject(p => { p.clips.find(c => c.id === 'w10').effects = {stabilize: {smoothing: 40}}; });
        await Editor.relinkMediaItem(id, new File(['raw'], 'w10-camera.dng'));
        Editor.editProject(p => { p.clips.find(c => c.id === 'w8').colorLabel = 'green'; });
      } catch (e) { error = e.message; }
      finally { SpliceMedia.importFile = importFile; if (gesture) Editor.endGesture(); }
      const relinked = Editor.get().project.media.find(m => m.id === id).raw === true;
      // Back to the project before the stabilize, for the next pass.
      while (Editor.get().revision !== revision && Editor.get().project.clips.find(c => c.id === 'w10').effects?.stabilize) Editor.undo();
      return {error, relinked, originalRaw: original.raw === true};
    }, during === 'a drag');
    assert.equal(result.error, stabilizeRaw, `relinking a stabilized clip to camera RAW during ${during}, then any edit`);
    assert.equal(result.relinked, true, 'the relink itself went through');
    assert.equal(result.originalRaw, false, 'the media object the clip was checked with is unchanged');
  }
  console.log('Relinking a stabilized clip to camera RAW (in a drag or not): the next edit is refused as before.');
}

// A nested sequence's preview arrives after the edits that follow the nest (here the speed ramp
// on w6). It is filled in by putting a new media object in place of the old one in every state
// that holds it (Editor.replaceMedia), never by writing to the shared object: undo back to before
// the ramp still shows the preview, and the item the next edit trusts is the new one.
async function nestedPreview(page) {
  await build(page);
  await page.waitForFunction(() => ['ready', 'unavailable'].includes(Editor.get().project.media.find(m => m.nestedProject)?.proxyState),
    null, {timeout: 120000, polling: 100});
  const result = await page.evaluate(() => {
    const nest = () => Editor.get().project.media.find(m => m.nestedProject);
    const ramped = () => !!Editor.get().project.clips.find(c => c.id === 'w6').keyframes?.speed;
    const arrived = {src: nest().src, state: nest().proxyState, error: nest().proxyError || null};
    Editor.undo();
    const undone = {ramped: ramped(), src: nest().src, state: nest().proxyState};
    Editor.redo();
    Editor.editProject(p => { p.clips.find(c => c.id === 'w8').colorLabel = 'violet'; });
    return {arrived, undone, redone: {ramped: ramped(), src: nest().src}, frozen: Object.isFrozen(nest())};
  });
  assert.equal(result.arrived.state, 'ready', 'the nested preview was made: ' + JSON.stringify(result.arrived));
  assert.ok(result.arrived.src, 'the nested item has its preview');
  assert.deepEqual(result.undone, {ramped: false, src: result.arrived.src, state: 'ready'}, 'the state before the ramp has the preview too');
  assert.deepEqual(result.redone, {ramped: true, src: result.arrived.src});
  assert.equal(result.frozen, true, 'the new nested item is checked and trusted at the next edit');
  console.log('A nested preview arriving after later edits reaches the undo states that hold its item.');
}

const only = process.env.SPLICE_ONLY?.split(',');
async function main() {
  const splice = await startSplice('splice-edit-checks-');
  try {
    const {page, errors} = await openPage(splice);
    for (const [name, run] of [['malformedEdits', malformedEdits], ['frozen', frozen], ['relinkToRaw', relinkToRaw], ['nestedPreview', nestedPreview]]) {
      if (only && !only.includes(name)) continue;
      await run(page);
    }
    assert.deepEqual(errors, []);
  } finally {
    await splice.stop();
  }
}
main().catch(error => { console.error(error); process.exitCode = 1; });
