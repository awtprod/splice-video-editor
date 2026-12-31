/* Trace recorder for the reference editor (test-only; not part of the app).
 *
 * Drives the real engine.js Editor (with nested.js and multicam.js) in headless Chromium through
 * tests/browser-harness.cjs, runs scripted and seeded random edit sequences on generated projects,
 * and writes JSON-lines traces the Rust conformance test replays (native/splice-model/tests/
 * conformance.rs). Nothing here changes app behaviour: the page gets two test hooks only, a
 * counter for crypto.randomUUID (so runs are reproducible) and a no-op nested-preview request (the
 * server render it starts is not an edit and would make runs depend on timing).
 *
 *   node native/conformance/tools/record.cjs [out-dir]     (default native/conformance/traces)
 *
 * Output: one gzipped JSON-lines file per scenario. Line 1 of each sequence is a header
 *   {"seq": name, "project": <reference project>}
 * and every following line an operation on the current project
 *   {"seq", "step", "op", "args", "state": {time, selected, linked}, "outcome"}
 * where outcome is {"accepted": <project after>}, {"refused": <message>} or {"unchanged": true}.
 * The project before an operation is the header's, or the last accepted (or undone) one.
 * Non-finite numbers, which JSON cannot hold, are written as {"$nonFinite": "NaN"}.
 * Runs are deterministic: the same seeds give byte-identical files. */
const fs = require('node:fs');
const path = require('node:path');
const zlib = require('node:zlib');
const assert = require('node:assert/strict');
const {root, startSplice} = require(path.join(__dirname, '..', '..', '..', 'tests', 'browser-harness.cjs'));

const outDir = path.resolve(process.argv[2] || path.join(__dirname, '..', 'traces'));

// mulberry32: small, seedable, the same in every Node version.
function rng(seed) {
  let a = seed >>> 0;
  const next = () => {
    a = (a + 0x6D2B79F5) >>> 0;
    let t = a;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
  next.int = (lo, hi) => lo + Math.floor(next() * (hi - lo + 1));
  next.pick = list => list[Math.floor(next() * list.length)];
  next.chance = p => next() < p;
  return next;
}

// ---------------------------------------------------------------- generated projects

const CAMERAS = [['ridge', 'The Ridge'], ['valley', 'Into the Valley'], ['forest', 'Forest Light'], ['lake', 'The Lake']];

// A timeline on the frame grid: linked camera picture/sound pairs on V1/A1 (some with J/L
// offsets), loose shots on V2 (some with embedded sound, some disabled), titles on V3, music on
// A2, markers, transitions with handles, track locks, and at 25 fps a multicam clip.
// The profile being recorded: 'base', or 'edge' (an edge-weighted generator and operation mix
// added in review: clips ending on their source's last whole frame, off-grid media lengths,
// sub-frame synced sound, more locks, J/L cuts and markers, trims to the source's limits).
let EDGE = false;

function generate(seed, fps) {
  const r = rng(seed * 7919 + 17);
  const f = n => n / fps;
  const media = CAMERAS.map(([id, name]) => ({id, name, src: `assets/${id}.mp4`, thumb: `assets/${id}.jpg`, type: 'video',
    duration: EDGE && r.chance(.5) ? Math.round((15 + r() * 7) * 1000) / 1000 : 20, audioChannels: 2, fps}));
  media.push({id: 'score', name: 'Ambient score', src: 'assets/score.wav', type: 'audio', duration: 32, audioChannels: 2});
  media.push({id: 'still', name: 'Card', src: 'assets/ridge.jpg', type: 'video', duration: 0, still: true});
  media.push({id: 'sub', name: 'Ridge subclip', src: 'assets/ridge.mp4', type: 'video', duration: 6, audioChannels: 2,
    parentMediaId: 'ridge', subclipIn: f(Math.round(2 * fps)), subclipOut: f(Math.round(8 * fps))});
  const clips = [];
  const color = () => ({brightness: 100, contrast: 100, saturation: 100});
  let t = 0;
  const shots = r.int(5, 9);
  for (let i = 0; i < shots; i++) {
    const m = media[i % 4], length = r.int(Math.round(fps), Math.round(4 * fps));
    let first = r.int(Math.round(fps), Math.round((EDGE ? 6 : 10) * fps));
    // EDGE: a third of the shots end exactly at the last whole frame of their source, some start at 0.
    if (EDGE && r.chance(.33)) first = Math.floor(m.duration * fps + 1e-9) - length;
    else if (EDGE && r.chance(.2)) first = 0;
    const base = {mediaId: m.id, start: f(t), duration: f(length), in: f(first), title: '', volume: 100, transition: 'none', linkGroup: 'g' + i};
    const picture = {...base, id: 'v' + i, type: 'video', track: 1, color: color(), embeddedAudio: false};
    if (i && r.chance(EDGE ? .45 : .3)) Object.assign(picture, {transition: r.pick(['dissolve', 'wipe']), transitionDuration: f(r.int(4, 12)),
      transitionBefore: f(r.int(0, 3))});
    if (r.chance(.15)) picture.colorLabel = r.pick(['blue', 'green']);
    if (r.chance(.15)) picture.keyframes = {opacity: [{time: 0, value: 100}, {time: f(Math.max(1, length - 1)), value: r.int(0, 100)}]};
    clips.push(picture);
    const sound = {...base, id: 'a' + i, type: 'audio', track: -1};
    if (r.chance(EDGE ? .4 : .2)) { const j = r.int(1, Math.min(6, length - 1)); sound.start = f(t + j); sound.duration = f(length - j); sound.in = f(first + j); }
    else if (EDGE && r.chance(.25)) { const j = r.int(1, Math.min(6, length - 1)); sound.duration = f(length - j); }
    if (r.chance(.2)) { sound.fadeIn = f(r.int(2, 8)); }
    clips.push(sound);
    t += length + (r.chance(.25) ? r.int(1, Math.round(fps)) : 0);
  }
  let u = r.int(0, Math.round(fps));
  for (let i = 0; i < r.int(3, 6); i++) {
    const m = media[(i + 1) % 4], length = r.int(Math.round(fps / 2), Math.round(3 * fps));
    const clip = {id: 'w' + i, mediaId: m.id, type: 'video', track: 2, start: f(u), duration: f(length), in: f(r.int(0, Math.round(8 * fps))),
      title: '', volume: 100, transition: 'none', color: color(), embeddedAudio: r.chance(.4)};
    if (r.chance(.15)) clip.enabled = false;
    if (r.chance(.15)) clip.speed = r.pick([.5, 2]);
    if (r.chance(.1)) clip.reverse = true;
    clips.push(clip);
    u += length + r.int(0, Math.round(2 * fps));
  }
  if (r.chance(.5)) clips.push({id: 'k0', mediaId: 'still', type: 'video', track: 2, start: f(u + 5), duration: f(Math.round(2 * fps)), in: 0,
    title: '', volume: 100, transition: 'none', color: color()});
  if (r.chance(.5)) clips.push({id: 'b0', mediaId: 'sub', type: 'video', track: 2, start: f(u + Math.round(3 * fps) + 5), duration: f(Math.round(2 * fps)),
    in: f(r.int(0, Math.round(fps))), title: '', volume: 100, transition: 'none', color: color(), embeddedAudio: false});
  for (let i = 0; i < r.int(1, 3); i++) clips.push({id: 't' + i, mediaId: null, type: 'title', track: 3, start: f(i * Math.round(4 * fps) + r.int(0, 10)),
    duration: f(Math.round(2 * fps)), in: 0, title: 'Lower third ' + i, color: {}, volume: 100, transition: 'none'});
  for (let i = 0; i < r.int(1, 3); i++) clips.push({id: 's' + i, mediaId: 'score', type: 'audio', track: -2, start: f(i * Math.round(9 * fps)),
    duration: f(Math.round(6 * fps)), in: f(r.int(0, Math.round(10 * fps))), volume: 80, transition: 'none'});
  const COLORS = ['green', 'red', 'purple', 'orange', 'yellow', 'white', 'blue', 'cyan'];
  // EDGE: synced sound between frames (sample offsets) on A3.
  if (EDGE) for (let i = 0; i < r.int(0, 2); i++) clips.push({id: 'x' + i, mediaId: 'score', type: 'audio', track: -3,
    start: f(i * Math.round(7 * fps) + 3) + r.int(1, 700) / 48000, duration: f(Math.round(3 * fps)), in: r.int(0, 48000 * 5) / 48000, volume: 90, transition: 'none'});
  const markers = Array.from({length: EDGE ? r.int(1, 7) : r.int(0, 4)}, (_, i) => {
    const marker = {id: 'm' + i, name: 'Marker ' + (i + 1), time: f(r.int(0, t))};
    if (r.chance(.6)) marker.color = r.pick(COLORS);
    if (r.chance(.3)) marker.note = 'Note ' + i;
    if (r.chance(.3)) marker.duration = f(r.int(1, 48));
    return marker;
  });
  for (const clip of clips) if (clip.type !== 'title' && r.chance(EDGE ? .3 : .15))
    clip.markers = [{id: 'c' + clip.id, name: 'Beat', time: clip.in + f(r.int(0, 10)), color: 'blue', ...(r.chance(.3) ? {duration: f(r.int(1, 12))} : {})}];
  const project = {name: 'Trace ' + seed, width: 1920, height: 1080, fps, media, clips, markers, trackCounts: {video: 4, audio: 3}};
  if (Math.abs(fps - 30000 / 1001) < .001) { project.dropFrame = true; project.startTimecode = 107892; }
  else if (Math.abs(fps - 60000 / 1001) < .001) { project.dropFrame = r.chance(.8); project.startTimecode = project.dropFrame ? 215784 : 216000; }
  else project.startTimecode = Math.round(fps) * 3600;
  if (r.chance(EDGE ? .45 : .25)) project.trackState = {[r.pick(EDGE ? ['video:2', 'audio:-2', 'video:3', 'audio:-1', 'video:1'] : ['video:2', 'audio:-2', 'video:3'])]: {locked: true, syncLocked: true}};
  if (r.chance(EDGE ? .45 : .25)) project.trackState = {...(project.trackState || {}), [EDGE ? r.pick(['audio:-2', 'audio:-3', 'video:2']) : 'audio:-2']: {locked: false, syncLocked: false}};
  return project;
}

// ---------------------------------------------------------------- the page side

// Installed in the page: runs one operation the way the app's commands call the Editor, and
// reports what happened. `nudge` and `addMarker` are workspace.js commands (not Editor methods),
// written here exactly as workspace.js runs them.
function pageRunner() {
  const nonFinite = (key, value) => (typeof value === 'number' && !Number.isFinite(value)) ? {$nonFinite: String(value)} : value;
  window.__snapshot = value => JSON.parse(JSON.stringify(value, nonFinite));
  window.__run = (op, args, state) => {
    const E = window.Editor;
    E.setLinkedSelection(state.linked);
    E.seek(state.time);
    E.select(state.selected);
    const revision = E.get().revision;
    let refused = null, candidate;
    // engine-status.js blocks every edit while the engine is stopped.
    E.setEditBlock(state.block || null);
    try {
      switch (op) {
        case 'split': E.split(); break;
        case 'addEditAll': E.addEditAll(); break;
        case 'deleteClips': E.deleteClips(args.ids, {ripple: args.ripple}); break;
        case 'liftRange': E.liftRange({extract: args.extract}); break;
        case 'setMark': E.setMark(args.edge, args.at); break;
        case 'clearMarks': E.clearMarks(); break;
        case 'markClip': E.markClip(args.id); break;
        case 'placeSource': E.placeSource(args.id, args.options); break;
        case 'addToTimeline': E.addToTimeline(args.id); break;
        case 'moveClip': E.moveClip(args.id, args.start, args.track); break;
        case 'moveClips': E.moveClips(args.placements); break;
        case 'nudge': {
          const all = E.get().project.clips, ids = new Set(args.ids);
          if (E.get().linkedSelection) for (const clip of all.filter(c => ids.has(c.id))) if (clip.linkGroup)
            for (const member of all.filter(item => item.linkGroup === clip.linkGroup)) ids.add(member.id);
          const chosen = all.filter(clip => ids.has(clip.id));
          if (!chosen.length) break;
          const step = args.frames / E.get().project.fps;
          if (chosen.some(c => c.start + step < -1e-6)) throw Error('The selection is already at the start of the sequence.');
          E.moveClips(chosen.map(c => ({id: c.id, start: c.start + step, track: c.track, type: c.type})));
          break;
        }
        case 'trimEdge': E.trimEdge(args.id, args.edge, args.at, {ripple: args.ripple}); break;
        case 'rollEdit': E.rollEdit(args.left, args.right, args.boundary); break;
        case 'slipClip': E.slipClip(args.id, args.delta); break;
        case 'slideClip': E.slideClip(args.id, args.delta); break;
        case 'toggleEnabled': E.toggleEnabled(args.ids, args.lead); break;
        case 'toggleLink': E.toggleLink(args.ids); break;
        case 'setTrackState': E.setTrackState(args.track, args.kind, args.patch); break;
        // markers.js, as M, Alt+M and the Markers panel run it.
        case 'addMarker': window.SpliceMarkers.addSequence(); break;
        case 'addClipMarker': window.SpliceMarkers.addClip(); break;
        case 'updateMarker': window.SpliceMarkers.update(args.id, args.patch); break;
        case 'removeMarker': window.SpliceMarkers.update(args.id, null); break;
        case 'addDefaultTransition': E.addDefaultTransition(args.kind, args.length, args.options); break;
        case 'setTransitionTiming': E.setTransitionTiming(args.id, args.timing); break;
        case 'addTransition': E.addTransition(); break;
        case 'setClipSpeed': E.setClipSpeed(args.id, args.speed); break;
        case 'updateClip': E.updateClip(args.id, args.patch); break;
        case 'undo': E.undo(); break;
        case 'redo': E.redo(); break;
        case 'edit': {
          const fn = window.__editCases[args.name];
          const draft = structuredClone(E.get().project);
          fn(draft);
          candidate = window.__snapshot(draft);
          E.editProject(fn);
          break;
        }
        default: throw Error('unknown op ' + op);
      }
    } catch (error) { refused = String(error.message); }
    finally { E.setEditBlock(null); }
    const changed = E.get().revision !== revision;
    const outcome = refused !== null ? {refused} : changed ? {accepted: window.__snapshot(E.get().project)} : {unchanged: true};
    return {outcome, candidate};
  };
}

// crypto.randomUUID as a counter: the same run gives the same ids. Valid UUID text.
function deterministicIds() {
  let n = 0;
  window.__resetIds = () => { n = 0; };
  crypto.randomUUID = () => '00000000-0000-4000-8000-' + (++n).toString(16).padStart(12, '0');
}

// ---------------------------------------------------------------- recording

class Writer {
  constructor(name) { this.name = name; this.lines = []; this.counts = {}; }
  push(record) { this.lines.push(JSON.stringify(record)); if (record.op) this.counts[record.op] = (this.counts[record.op] || 0) + 1; }
  close() {
    const file = path.join(outDir, this.name + '.jsonl.gz');
    fs.writeFileSync(file, zlib.gzipSync(this.lines.join('\n') + '\n', {level: 9, mtime: 0}));
    return {file, bytes: fs.statSync(file).size, records: this.lines.length, counts: this.counts};
  }
}

// Other parts of the page (autosave, recovery checkpoints) also draw from crypto.randomUUID, on
// timers, so the page's ids depend on timing. Recorded ids are renamed in order of first
// appearance in each sequence (and named back for the arguments sent to the page): the same
// seeds then give the same files, whatever the timing.
const UUID = /00000000-0000-4000-8000-[0-9a-f]{12}/g;
class Names {
  constructor() { this.out = new Map(); this.back = new Map(); }
  canon(value) {
    return JSON.parse(JSON.stringify(value).replace(UUID, id => {
      if (!this.out.has(id)) {
        const name = '00000000-0000-4000-8000-' + (this.out.size + 1).toString(16).padStart(12, '0');
        this.out.set(id, name); this.back.set(name, id);
      }
      return this.out.get(id);
    }));
  }
  page(value) { return JSON.parse(JSON.stringify(value).replace(UUID, id => this.back.get(id) || id)); }
}

async function sequence(page, writer, name, project, steps) {
  await page.evaluate(() => window.__resetIds());
  const names = new Names();
  const loaded = names.canon(await page.evaluate(p => { Editor.swapSequence(p); return window.__snapshot(Editor.get().project); }, project));
  writer.push({seq: name, project: loaded});
  let current = loaded, step = 0;
  for (const make of steps) {
    const planned = typeof make === 'function' ? make(current) : make;
    if (!planned) continue;
    const {op, args = {}, state = {}} = planned;
    const s = {time: state.time ?? 0, selected: state.selected ?? null, linked: state.linked ?? true, block: state.block ?? null};
    const raw = await page.evaluate(({op, args, s}) => {
      window.Editor.seek(s.time);
      const effective = {...s, time: window.Editor.get().time};
      return {...window.__run(op, args, s), effective};
    }, names.page({op, args, s}));
    const result = names.canon(raw);
    const effective = {time: result.effective.time, selected: result.effective.selected, linked: result.effective.linked};
    if (s.block) effective.block = s.block;
    const record = {seq: name, step: step++, op, args, state: effective, outcome: result.outcome};
    if (result.candidate) record.args = {...args, candidate: result.candidate};
    writer.push(record);
    if (result.outcome.accepted) current = result.outcome.accepted;
  }
  return current;
}

// ---------------------------------------------------------------- random operations

const OPS = ['split', 'addEditAll', 'deleteClips', 'rippleDelete', 'liftRange', 'extract', 'setMark', 'clearMarks', 'markClip',
  'insert', 'overwrite', 'append', 'addToTimeline', 'moveClip', 'moveTrack', 'moveClips', 'nudge', 'trimStart', 'trimEnd',
  'rippleTrim', 'jlTrim', 'rollEdit', 'slipClip', 'slideClip', 'toggleEnabled', 'toggleLink', 'lock', 'syncLock', 'hide',
  'addMarker', 'removeMarker', 'addTransition', 'setClipSpeed', 'reverse', 'transitionLength', 'undo', 'redo', 'invalid',
  'addClipMarker', 'updateMarker', 'defaultTransition', 'transitionTiming', 'trimMode', 'blocked'];

const WEIGHTED = [...OPS, 'trimMode', 'trimMode', 'trimMode', 'trimMode', 'trimEnd', 'trimEnd', 'trimStart', 'jlTrim', 'jlTrim', 'rippleTrim',
  'slipClip', 'slipClip', 'rollEdit', 'rollEdit', 'setClipSpeed', 'defaultTransition', 'defaultTransition', 'transitionTiming', 'lock', 'syncLock',
  'addMarker', 'updateMarker', 'addClipMarker', 'split', 'splitEnd', 'splitEnd', 'trimToSource', 'trimToSource', 'trimToSource', 'reverse', 'moveTrack', 'nudge'];

function randomOp(r, p) {
  const fps = p.fps, frame = 1 / fps, clips = p.clips;
  const any = () => r.pick(clips);
  const end = Math.max(0, ...clips.map(c => c.start + c.duration));
  const time = Math.round(r() * (end + 1) * fps) / fps;
  const kind = r.pick(EDGE ? WEIGHTED : OPS);
  const state = {time, selected: clips.length && r.chance(.8) ? any().id : null, linked: r.chance(.85)};
  const id = () => (clips.length ? any().id : 'missing');
  const nextTo = a => clips.find(b => b.id !== a.id && b.type === a.type && b.track === a.track && Math.abs(a.start + a.duration - b.start) < .02);
  const frames = (lo, hi) => r.int(lo, hi) * frame;
  switch (kind) {
    case 'split': case 'addEditAll': case 'clearMarks': case 'addTransition': case 'undo': case 'redo': case 'addMarker':
      return {op: kind, state};
    case 'deleteClips': case 'rippleDelete': {
      const ids = [id()]; if (r.chance(.3)) ids.push(id());
      return {op: 'deleteClips', args: {ids, ripple: kind === 'rippleDelete'}, state};
    }
    case 'liftRange': case 'extract': return {op: 'liftRange', args: {extract: kind === 'extract'}, state};
    case 'setMark': return {op: 'setMark', args: {edge: r.pick(['in', 'out']), at: r.chance(.1) ? null : time}, state};
    case 'markClip': return {op: 'markClip', args: {id: id()}, state};
    case 'insert': case 'overwrite': case 'append': {
      const m = r.pick(p.media.filter(x => !x.nestedProject));
      const options = {mode: kind, track: m.type === 'audio' ? -r.int(1, 3) : r.int(1, 3)};
      if (m.type === 'video' && r.chance(.7)) options.audioTrack = -r.int(1, 3);
      if (r.chance(.5)) options.marks = r.chance(.5) ? {in: frames(0, 40)} : {in: frames(0, 40), out: frames(45, 160)};
      if (r.chance(.15)) options.marks = {out: frames(30, 100)};
      if (r.chance(.15)) options.at = frames(0, Math.round(end * fps));
      if (r.chance(.05)) options.track = 0;
      return {op: 'placeSource', args: {id: m.id, options}, state};
    }
    case 'addToTimeline': return {op: 'addToTimeline', args: {id: r.pick(p.media).id}, state};
    case 'moveClip': case 'moveTrack': {
      const c = any(); if (!c) return null;
      const track = kind === 'moveTrack' ? (c.type === 'audio' ? -r.int(1, 4) : r.int(1, 4)) : c.track;
      return {op: 'moveClip', args: {id: c.id, start: Math.max(0, c.start + frames(-20, 20)), track}, state};
    }
    case 'moveClips': {
      const chosen = [any(), any()].filter(Boolean); const shift = frames(-15, 15), dt = r.chance(.3) ? 1 : 0;
      return {op: 'moveClips', args: {placements: chosen.map(c => ({id: c.id, start: Math.max(0, c.start + shift), track: c.track + (c.type === 'audio' ? -dt : dt)}))}, state};
    }
    case 'nudge': return {op: 'nudge', args: {ids: [id()], frames: r.pick([-5, -1, 1, 5])}, state};
    case 'trimStart': case 'trimEnd': case 'rippleTrim': case 'jlTrim': {
      const c = any(); if (!c) return null;
      const edge = kind === 'trimStart' ? 'start' : kind === 'trimEnd' ? 'end' : r.pick(['start', 'end']);
      const at = (edge === 'start' ? c.start : c.start + c.duration) + frames(-12, 12);
      return {op: 'trimEdge', args: {id: c.id, edge, at, ripple: kind === 'rippleTrim'}, state: kind === 'jlTrim' ? {...state, linked: false} : state};
    }
    case 'rollEdit': {
      const lefts = clips.filter(nextTo); if (!lefts.length) return null;
      const a = r.pick(lefts), b = nextTo(a);
      return {op: 'rollEdit', args: {left: a.id, right: b.id, boundary: a.start + a.duration + frames(-8, 8)}, state};
    }
    case 'slipClip': return {op: 'slipClip', args: {id: id(), delta: frames(-30, 30)}, state};
    case 'slideClip': return {op: 'slideClip', args: {id: id(), delta: frames(-10, 10)}, state};
    case 'toggleEnabled': { const ids = [id()]; if (r.chance(.3)) ids.push(id()); return {op: 'toggleEnabled', args: {ids, lead: ids[0]}, state}; }
    case 'toggleLink': {
      const ids = [id()];
      if (r.chance(.4)) { const v = clips.filter(c => c.type === 'video' && !c.linkGroup), a = clips.filter(c => c.type === 'audio' && !c.linkGroup);
        if (v.length && a.length) return {op: 'toggleLink', args: {ids: [r.pick(v).id, r.pick(a).id]}, state}; }
      return {op: 'toggleLink', args: {ids}, state};
    }
    case 'lock': case 'syncLock': case 'hide': {
      const [track, k] = r.pick([[1, 'video'], [2, 'video'], [3, 'title'], [-1, 'audio'], [-2, 'audio']]);
      const key = (k === 'title' ? 'video' : k) + ':' + track, st = p.trackState?.[key] || {};
      const patch = kind === 'lock' ? {locked: !st.locked} : kind === 'syncLock' ? {syncLocked: st.syncLocked === false} : {hidden: !st.hidden};
      return {op: 'setTrackState', args: {track, kind: k, patch}, state};
    }
    case 'removeMarker': { const m = r.pick([...(p.markers || []), ...clips.flatMap(c => c.markers || [])]); return m ? {op: 'removeMarker', args: {id: m.id}, state} : null; }
    case 'addClipMarker': return {op: 'addClipMarker', state};
    case 'updateMarker': {
      const m = r.pick([...(p.markers || []), ...clips.flatMap(c => c.markers || [])]); if (!m) return null;
      const patch = r.pick([{name: 'Renamed'}, {color: r.pick(['red', 'cyan', 'magenta'])}, {note: r.chance(.5) ? 'A note' : ''}, {duration: frames(0, 30)},
        {time: Math.max(0, m.time + frames(-5, 5))}, {name: 'x'.repeat(501)}, {duration: -1}]);
      return {op: 'updateMarker', args: {id: m.id, patch}, state};
    }
    case 'defaultTransition': {
      const audio = r.chance(.3);
      return {op: 'addDefaultTransition', args: {kind: audio ? 'audio' : 'video', length: r.pick([1, .5, 2, 1 / fps, 10]),
        options: {track: audio ? -r.int(1, 2) : r.int(1, 2), at: time}}, state};
    }
    case 'transitionTiming': {
      const withT = clips.filter(c => c.transition && c.transition !== 'none'), c = withT.length && r.chance(.8) ? r.pick(withT) : any();
      if (!c) return null;
      const timing = {};
      if (r.chance(.6)) timing.duration = frames(r.chance(.1) ? 0 : 1, 30);
      if (r.chance(.6)) timing.align = r.pick(['center', 'start', 'end']);
      return {op: 'setTransitionTiming', args: {id: c.id, timing}, state};
    }
    case 'trimMode': {
      // trim-mode.js: roll, ripple or trim an edit point by ±1 or ±10 frames.
      const lefts = clips.filter(nextTo), step = r.pick([-10, -1, 1, 10]) / fps;
      if (lefts.length && r.chance(.5)) { const a = r.pick(lefts), b = nextTo(a); return {op: 'rollEdit', args: {left: a.id, right: b.id, boundary: b.start + step}, state}; }
      const c = any(); if (!c) return null; const out = r.chance(.5);
      return {op: 'trimEdge', args: {id: c.id, edge: out ? 'end' : 'start', at: (out ? c.start + c.duration : c.start) + step, ripple: r.chance(.5)}, state};
    }
    case 'blocked': return {...randomOp(r, p), state: {...state, block: 'Splice\'s engine has stopped. Restart Splice to keep editing.'}};
    case 'setClipSpeed': return {op: 'setClipSpeed', args: {id: id(), speed: r.pick(EDGE ? [.5, 2, 1, 3, .25, 20, 1.5, .75, 1.001, .999, 0.37, 16, .1] : [.5, 2, 1, 3, .25, 20])}, state};
    case 'splitEnd': { const c = any(); if (!c) return null; return {op: 'split', state: {...state, selected: c.id, time: c.start + c.duration - r.int(1, 2) / fps}}; }
    case 'trimToSource': {
      const c = any(); if (!c) return null; const m = p.media.find(x => x.id === c.mediaId); const sp = c.speed || 1;
      const lim = m && m.duration ? (c.reverse ? c.start + c.duration + c.in / sp : c.start + (m.duration - c.in) / sp) : c.start + c.duration + 1;
      const edge = r.chance(.75) ? 'end' : 'start';
      const at = edge === 'end' ? lim + r.pick([0, 1e-3, .5 / fps, 1 / fps, 3 / fps]) : c.start - c.in / sp - r.pick([0, .5 / fps, 1 / fps]);
      return {op: 'trimEdge', args: {id: c.id, edge, at, ripple: r.chance(.3)}, state: r.chance(.3) ? {...state, linked: false} : state};
    }
    case 'reverse': { const c = any(); return c ? {op: 'updateClip', args: {id: c.id, patch: {reverse: !c.reverse}}, state} : null; }
    case 'transitionLength': { const c = any(); return c ? {op: 'updateClip', args: {id: c.id, patch: {transition: r.pick(['dissolve', 'none']), transitionDuration: frames(2, 20)}}, state} : null; }
    case 'invalid': {
      const c = any();
      return r.pick([
        {op: 'trimEdge', args: {id: c?.id || 'x', edge: 'end', at: 1e6, ripple: false}, state},
        {op: 'moveClip', args: {id: c?.id || 'x', start: 0, track: c?.type === 'audio' ? 2 : -2}, state},
        {op: 'placeSource', args: {id: 'nope', options: {mode: 'overwrite', track: 1}}, state},
        {op: 'placeSource', args: {id: 'ridge', options: {mode: 'splice', track: 1}}, state},
        {op: 'setClipSpeed', args: {id: c?.id || 'x', speed: 0}, state},
        {op: 'slipClip', args: {id: c?.id || 'x', delta: 1e5}, state},
        {op: 'moveClips', args: {placements: c ? [{id: c.id, start: c.start, track: c.type === 'audio' ? 1 : 0}] : []}, state},
      ]);
    }
  }
  return null;
}

// ---------------------------------------------------------------- scripted sequences

// Three- and four-point edits, insert with sync locks, lift and extract, ripple across linked
// spans, J/L trims, roll, slip and slide, links, speed and undo, each from a fresh project.
function scripted(fps) {
  const f = n => n / fps;
  const out = [];
  const add = (name, steps, seed = 3) => out.push({name: `${name}@${fps.toFixed(3)}`, project: generate(seed, fps), steps});
  const place = (options, state = {}) => ({op: 'placeSource', args: {id: 'lake', options}, state});
  add('three-point: source In/Out at the playhead', [place({mode: 'overwrite', track: 1, audioTrack: -1, marks: {in: f(10), out: f(70)}}, {time: f(30)})]);
  add('three-point: timeline In', [{op: 'setMark', args: {edge: 'in', at: f(40)}}, place({mode: 'insert', track: 1, audioTrack: -1, marks: {in: f(5)}})]);
  add('three-point: back-timed from timeline Out', [{op: 'setMark', args: {edge: 'out', at: f(90)}}, place({mode: 'overwrite', track: 2, marks: {in: f(0), out: f(24)}})]);
  add('four-point: timeline In/Out decides the length', [{op: 'setMark', args: {edge: 'in', at: f(20)}}, {op: 'setMark', args: {edge: 'out', at: f(44)}},
    place({mode: 'overwrite', track: 1, audioTrack: -1, marks: {in: f(10)}})]);
  add('four-point: back-timed from source Out', [{op: 'setMark', args: {edge: 'in', at: f(20)}}, {op: 'setMark', args: {edge: 'out', at: f(44)}},
    place({mode: 'overwrite', track: 1, marks: {out: f(200)}})]);
  add('four-point: fit to fill', [{op: 'setMark', args: {edge: 'in', at: f(20)}}, {op: 'setMark', args: {edge: 'out', at: f(44)}},
    place({mode: 'overwrite', track: 1, audioTrack: -1, marks: {in: f(10), out: f(60)}})]);
  add('four-point: fit to fill out of range', [{op: 'setMark', args: {edge: 'in', at: f(20)}}, {op: 'setMark', args: {edge: 'out', at: f(21)}},
    place({mode: 'overwrite', track: 1, marks: {in: f(0), out: f(400)}})]);
  add('insert with a sync-locked and a sync-unlocked track', [{op: 'setTrackState', args: {track: -2, kind: 'audio', patch: {syncLocked: false}}},
    place({mode: 'insert', track: 1, audioTrack: -1, marks: {in: f(0), out: f(30)}}, {time: f(37)})]);
  add('insert on a locked track is refused', [{op: 'setTrackState', args: {track: 1, kind: 'video', patch: {locked: true}}}, place({mode: 'insert', track: 1})]);
  add('append', [place({mode: 'append', track: 2, marks: {in: f(3), out: f(30)}})]);
  add('lift and extract', [{op: 'setMark', args: {edge: 'in', at: f(15)}}, {op: 'setMark', args: {edge: 'out', at: f(60)}}, {op: 'liftRange', args: {extract: false}},
    {op: 'undo'}, {op: 'liftRange', args: {extract: true}}, {op: 'undo'}, {op: 'redo'}]);
  add('ripple delete across a linked span', [p => ({op: 'deleteClips', args: {ids: [p.clips.find(c => c.type === 'video' && c.track === 1 && c.start > 0)?.id || 'v1'], ripple: true}})]);
  add('J and L trims with linking off', [p => ({op: 'trimEdge', args: {id: 'a1', edge: 'start', at: (p.clips.find(c => c.id === 'a1')?.start || 0) + f(6)}, state: {linked: false}}),
    p => ({op: 'trimEdge', args: {id: 'v1', edge: 'end', at: (p.clips.find(c => c.id === 'v1')?.start || 0) + f(10)}, state: {linked: false}})]);
  add('roll, slip and slide', [p => { const a = p.clips.find(c => c.id === 'v1'); return {op: 'rollEdit', args: {left: 'v0', right: 'v1', boundary: a.start + f(3)}}; },
    {op: 'slipClip', args: {id: 'v2', delta: f(7)}}, {op: 'slideClip', args: {id: 'v1', delta: f(-2)}}, {op: 'slideClip', args: {id: 'w1', delta: f(4)}}]);
  add('split, unlink, link, separate', [p => ({op: 'split', state: {time: (p.clips.find(c => c.id === 'v2')?.start || 0) + f(5), selected: 'v2'}}),
    {op: 'toggleLink', args: {ids: ['v0']}}, {op: 'toggleLink', args: {ids: ['v0', 'a0']}}, {op: 'toggleLink', args: {ids: ['w0']}}, {op: 'toggleLink', args: {ids: ['t0', 'a3']}}]);
  add('speed, reverse and their refusals', [{op: 'setClipSpeed', args: {id: 'w0', speed: 2}}, {op: 'setClipSpeed', args: {id: 'w1', speed: .5}},
    {op: 'setClipSpeed', args: {id: 'w2', speed: 30}}, {op: 'updateClip', args: {id: 'w0', patch: {reverse: true}}}, {op: 'setClipSpeed', args: {id: 'k0', speed: 4}}]);
  add('rich and clip markers', [{op: 'addMarker', state: {time: f(12)}}, {op: 'addMarker', state: {time: f(12)}},
    {op: 'addClipMarker', state: {time: f(20), selected: 'v0'}}, {op: 'addClipMarker', state: {time: f(20), selected: 't0'}},
    p => ({op: 'updateMarker', args: {id: p.markers?.[0]?.id || 'none', patch: {color: 'red', note: 'Check focus', duration: f(24)}}}),
    p => ({op: 'updateMarker', args: {id: p.markers?.[0]?.id || 'none', patch: {note: ''}}}),
    p => ({op: 'removeMarker', args: {id: p.clips.find(c => c.markers?.length)?.markers[0].id || 'none'}})]);
  add('default transitions and their timing', [p => ({op: 'addDefaultTransition', args: {kind: 'video', length: 1, options: {track: 1, at: p.clips.find(c => c.id === 'v1').start}}}),
    p => ({op: 'addDefaultTransition', args: {kind: 'audio', length: 1, options: {track: -1, at: p.clips.find(c => c.id === 'a2').start}}}),
    {op: 'addDefaultTransition', args: {kind: 'video', length: 1, options: {track: 4, at: 0}}},
    {op: 'setTransitionTiming', args: {id: 'v1', timing: {align: 'start'}}}, {op: 'setTransitionTiming', args: {id: 'v1', timing: {align: 'end', duration: f(10)}}},
    {op: 'setTransitionTiming', args: {id: 'v1', timing: {duration: 0}}}, {op: 'setTransitionTiming', args: {id: 'w0', timing: {align: 'center'}}}]);
  add('trim mode: roll, ripple and trim by one and ten frames', [p => { const b = p.clips.find(c => c.id === 'v1'); return {op: 'rollEdit', args: {left: 'v0', right: 'v1', boundary: b.start + f(10)}}; },
    p => { const b = p.clips.find(c => c.id === 'v1'); return {op: 'rollEdit', args: {left: 'v0', right: 'v1', boundary: b.start - f(1)}}; },
    p => { const a = p.clips.find(c => c.id === 'v2'); return {op: 'trimEdge', args: {id: 'v2', edge: 'end', at: a.start + a.duration + f(10), ripple: true}}; },
    p => { const a = p.clips.find(c => c.id === 'v2'); return {op: 'trimEdge', args: {id: 'v2', edge: 'start', at: a.start - f(1), ripple: false}}; }]);
  add('a trim clamped to the end of the source', [place({mode: 'overwrite', track: 4}, {time: 0}),
    p => { const c = p.clips.find(c => c.track === 4); return c ? {op: 'trimEdge', args: {id: c.id, edge: 'end', at: c.start + c.duration + f(1), ripple: false}} : null; }]);
  add('edits while the engine is stopped', [{op: 'split', state: {time: f(30), selected: 'v1', block: "Splice's engine has stopped. Restart Splice to keep editing."}},
    {op: 'addMarker', state: {time: f(3), block: "Splice's engine has stopped. Restart Splice to keep editing."}}]);
  add('enable, disable, markers, nudge', [{op: 'toggleEnabled', args: {ids: ['v1'], lead: 'v1'}}, {op: 'toggleEnabled', args: {ids: ['v1', 'w0'], lead: 'v1'}},
    {op: 'addMarker', state: {time: f(12)}}, {op: 'addMarker', state: {time: f(12)}}, {op: 'nudge', args: {ids: ['w1'], frames: 5}}, {op: 'nudge', args: {ids: ['v0'], frames: -1}}]);
  return out;
}

// ---------------------------------------------------------------- the 57 edit-checks cases

// tests/edit-checks.cjs's timeline, built the same way but from media items (no import), and its
// cases word for word. Recorded as `edit` operations carrying the edited project.
function editChecksBuild() {
  const media = ['ridge', 'lake', 'forest', 'valley'].map(id => ({id, name: id, src: `assets/${id}.mp4`, type: 'video', duration: 9, fps: 25}));
  media.push({id: 'score', name: 'score', src: 'assets/score.wav', type: 'audio', duration: 32, audioChannels: 2});
  Editor.swapSequence({name: 'Checks', width: 1920, height: 1080, fps: 25, startTimecode: 90000, trackCounts: {video: 4, audio: 3}, media, clips: []});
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
  // Copied from tests/edit-checks.cjs defineCases().
  window.__editCases = {
    negStart: p => { p.clips.find(c => c.id === 'w0').start = -1; },
    nanDuration: p => { p.clips.find(c => c.id === 'w0').duration = NaN; },
    zeroDuration: p => { p.clips.find(c => c.id === 'w1').duration = 0; },
    negIn: p => { p.clips.find(c => c.id === 'w1').in = -0.5; },
    past24h: p => { p.clips.find(c => c.id === 'w1').start = 24 * 3600; },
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
    removeMedia: p => { const id = p.clips.find(c => c.id === 'w5').mediaId; p.media = p.media.filter(m => m.id !== id); },
    nestCycle: p => { const m = p.media.find(m => m.nestedProject); const inner = m.nestedProject; inner.media.push({...m, nestedProject: structuredClone(inner)}); },
    nestDeep: p => { const m = p.media.find(m => m.nestedProject); let cur = m; for (let i = 0; i < 6; i++) { const copy = {...structuredClone(cur), id: 'deep' + i}; cur.nestedProject = {...structuredClone(cur.nestedProject), media: [...cur.nestedProject.media, copy]}; cur = cur.nestedProject.media.at(-1); } },
    nestBadInner: p => { const m = p.media.find(m => m.nestedProject); m.nestedProject.clips[0].start = -3; },
    lockedMove: p => { p.clips.find(c => c.id === 'v5').start += 0.04; p.clips.find(c => c.id === 'a5').start += 0.04; },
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
    moveAndBreakMedia: p => { const c = p.clips.find(c => c.id === 'w8'); c.start += 0.04; const m = p.media.find(m => m.id === c.mediaId); m.duration = NaN; },
    moveToMulticamRamp: p => { const ramped = p.clips.find(c => c.keyframes?.speed?.length); const mc = p.media.find(m => m.multicam); ramped.start += 0.04; ramped.mediaId = mc.id; },
    mediaBecomesMulticam: p => { const ramped = p.clips.find(c => c.keyframes?.speed?.length && c.type === 'video'); const mc = p.media.find(m => m.multicam); const i = p.media.findIndex(m => m.id === ramped.mediaId); p.media[i] = {...structuredClone(mc), id: ramped.mediaId, name: 'swapped'}; },
    mediaBecomesNestedStab: p => { const c = p.clips.find(c => c.id === 'w9'); c.effects = {...(c.effects || {}), stabilize: {smoothing: 40}}; },
    valid: p => { p.clips.find(c => c.id === 'w8').colorLabel = 'blue'; },
    validMove: p => { for (const c of p.clips) if (c.track === 2) c.start += 0.04; },
  };
  return window.__snapshot(Editor.get().project);
}

// tests/edit-checks.cjs EXPECTED: the reference's own outcome for each case (null: accepted).
const invalidClip = 'This project file has an invalid clip.', invalidMedia = 'This project file has invalid media.';
const past24h = 'This project file has a clip placed past 24 hours on the timeline.';
const aligned = 'Linked audio and video must stay aligned.', together = 'Linked audio and video must be edited together.';
const multicamRamp = 'Speed ramps on multicam clips are not supported. Flatten the multicam clip first.';
const EXPECTED = {negStart: invalidClip, nanDuration: invalidClip, zeroDuration: invalidClip, negIn: invalidClip, past24h, past24hRipple: past24h,
  negRipple: invalidClip, nanRipple: invalidClip, infStart: invalidClip, stringStart: invalidClip, missingMedia: invalidClip, dupId: invalidClip,
  dupIdShared: invalidClip, nullClip: "Cannot read properties of null (reading 'keyframes')", badType: invalidClip, badTrack: invalidClip,
  badLabel: invalidClip, badLink: invalidClip, overlapMove: 'Move blocked: video track 2 already has a clip there.',
  overlapMany: 'Move blocked: video track 2 already has a clip there.', overlap20: aligned, overlapNew: 'Move blocked: video track 1 already has a clip there.',
  overlapAudio: 'Move blocked: audio track 2 already has a clip there.', linkDrift: aligned, linkDriftIn: aligned, linkRemoveOne: together,
  linkRegroup: together, badMedia: invalidMedia, badMediaName: invalidMedia, dupMedia: invalidMedia, dupMediaShared: invalidMedia,
  subclipCycle: 'Circular subclip reference.', subclipMissing: 'Subclip references missing parent media.', multicamMissing: 'Multicam angle references missing media.',
  multicamNested: 'Nested multicam clips are not supported.', removeMedia: invalidClip, nestCycle: 'Circular nested sequence reference.',
  nestDeep: 'Circular nested sequence reference.', nestBadInner: invalidClip, lockedMove: 'Unlock video track 1 before editing.',
  badKeyframes: 'This project file has invalid keyframes.', badEffects: 'This project file has invalid effects: Invalid crop left.', badGrade: null,
  badTitle: 'A title in this project has invalid text.', badTransClock: 'This project file has an invalid transition clock.',
  badAudioTrans: 'This project file has an invalid sound transition.', badChannel: 'This project file has an invalid channel mapping.',
  badSettings: 'This project file has invalid settings or timeline data.', badTrackState: 'This project file has invalid track controls.',
  stabilizeNest: 'Stabilize the clips inside a nested or multicam clip, or a video clip', rampMulticam: multicamRamp, moveAndBreakMedia: invalidMedia,
  moveToMulticamRamp: multicamRamp, mediaBecomesMulticam: multicamRamp, mediaBecomesNestedStab: null, valid: null, validMove: null};

async function recordEditChecks(page) {
  const writer = new Writer('edit-checks');
  await page.evaluate(() => window.__resetIds());
  const names = new Names();
  const base = names.canon(await page.evaluate(editChecksBuild));
  writer.push({seq: 'edit-checks', project: base});
  let step = 0;
  const state = {time: 3.32, selected: 'v1', linked: true};
  const lock = async locked => {
    const result = await page.evaluate(locked => window.__run('setTrackState', {track: 1, kind: 'video', patch: {locked}}, {time: 3.32, selected: 'v1', linked: true}), locked);
    writer.push({seq: 'edit-checks', step: step++, op: 'setTrackState', args: {track: 1, kind: 'video', patch: {locked}}, state, outcome: names.canon(result.outcome)});
  };
  for (const [name, expected] of Object.entries(EXPECTED)) {
    // edit-checks.cjs locks V1 around this case.
    if (name === 'lockedMove') await lock(true);
    const result = names.canon(await page.evaluate(name => window.__run('edit', {name}, {time: 3.32, selected: 'v1', linked: true}), name));
    const outcome = result.outcome;
    const got = outcome.refused ?? (outcome.accepted ? null : 'unchanged');
    assert.equal(got, expected, `edit-checks case ${name}: the reference no longer gives its recorded outcome`);
    writer.push({seq: 'edit-checks', step: step++, op: 'edit', args: {name, candidate: result.candidate}, state: {time: 3.32, selected: 'v1', linked: true}, outcome});
    if (name === 'lockedMove') await lock(false);
    if (outcome.accepted && !['valid', 'validMove'].includes(name)) {
      const undone = await page.evaluate(() => window.__run('undo', {}, {time: 3.32, selected: 'v1', linked: true}));
      writer.push({seq: 'edit-checks', step: step++, op: 'undo', args: {}, state: {time: 3.32, selected: 'v1', linked: true}, outcome: names.canon(undone.outcome)});
    }
  }
  return writer.close();
}

async function main() {
  fs.mkdirSync(outDir, {recursive: true});
  const splice = await startSplice('splice-trace-');
  const summary = [];
  try {
    const context = await splice.browser.newContext({viewport: {width: 1280, height: 800}});
    await context.addInitScript(deterministicIds);
    await context.addInitScript(() => { window.showSaveFilePicker = undefined; window.showOpenFilePicker = undefined; });
    const page = await context.newPage();
    page.setDefaultTimeout(30000);
    const errors = [];
    page.on('pageerror', error => errors.push(error.message));
    page.on('dialog', dialog => dialog.dismiss());
    await splice.server.open(page);
    await page.evaluate(pageRunner);
    // Nested previews are server renders that arrive later, not edits; keep runs deterministic.
    await page.evaluate(() => { if (window.SpliceMedia) window.SpliceMedia.prepareNested = () => {}; });
    // SPLICE_TRACE_ONLY=edit-checks,scripted,fuzz records some scenarios only.
    const only = process.env.SPLICE_TRACE_ONLY?.split(',');
    const want = name => !only || only.includes(name);
    if (want('literal-59.94')) {
      const writer = new Writer('literal-59.94');
      await sequence(page, writer, 'literal 59.94 slip and trim', generate(6001, 59.94), [
        {op: 'slipClip', args: {id: 'v0', delta: 1 / 59.94}},
        p => { const c = p.clips.find(clip => clip.id === 'v0');
          return {op: 'trimEdge', args: {id: c.id, edge: 'end', at: c.start + c.duration - 1 / 59.94}}; },
      ]);
      summary.push(writer.close());
    }
    if (want('edit-checks')) summary.push(await recordEditChecks(page));
    // SPLICE_TRACE_RATES=25,23.976,29.97df,59.94,23.976lit,29.97lit,24,50 records some rates only.
    const rates = process.env.SPLICE_TRACE_RATES?.split(',');
    // Two profiles: 'base' (25, 23.976 and 29.97 DF as the editor stores them) and 'edge' (59.94,
    // literal 23.976 and 29.97 floats, 24, 29.97 DF and 50, with the edge-weighted generator).
    // SPLICE_TRACE_PROFILES=base,edge chooses.
    const profiles = process.env.SPLICE_TRACE_PROFILES?.split(',').filter(Boolean) || ['base', 'edge'];
    const PROFILES = {
      base: {rates: [[25, '25'], [24000 / 1001, '23.976'], [30000 / 1001, '29.97df']], prefix: '', seed: (seed, fps) => seed * 104729 + Math.round(fps * 1000), project: seed => seed},
      edge: {rates: [[60000 / 1001, '59.94'], [23.976, '23.976lit'], [29.97, '29.97lit'], [24, '24'], [30000 / 1001, '29.97df'], [50, '50']], prefix: 'edge-',
        seed: (seed, fps) => seed * 7727 + 991 + Math.round(fps * 1000), project: seed => seed + 5000},
    };
    for (const name of profiles) {
      const profile = PROFILES[name];
      EDGE = name === 'edge';
      for (const [fps, label] of profile.rates) {
        if (rates && !rates.includes(label)) continue;
        if (want('scripted')) {
          const scripts = new Writer(profile.prefix + 'scripted-' + label);
          for (const {name, project, steps} of scripted(fps)) await sequence(page, scripts, name, project, steps);
          summary.push(scripts.close());
        }
        if (!want('fuzz')) continue;
        const fuzz = new Writer(profile.prefix + 'fuzz-' + label);
        const seeds = Number(process.env.SPLICE_TRACE_SEEDS || 40), length = Number(process.env.SPLICE_TRACE_OPS || 60);
        for (let seed = 1; seed <= seeds; seed++) {
          const r = rng(profile.seed(seed, fps));
          const steps = Array.from({length}, () => current => randomOp(r, current));
          await sequence(page, fuzz, `${profile.prefix}fuzz ${label} seed ${seed}`, generate(profile.project(seed), fps), steps);
        }
        summary.push(fuzz.close());
      }
    }
    assert.deepEqual(errors, [], 'the page raised no errors');
  } finally {
    await splice.stop();
  }
  for (const s of summary) console.log(`${path.relative(root, s.file)}: ${s.records} records, ${s.bytes} bytes, ${JSON.stringify(s.counts)}`);
}

if (require.main === module) main().catch(error => { console.error(error); process.exitCode = 1; });

module.exports = {pageRunner, deterministicIds};
