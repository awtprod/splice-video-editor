// Match frame (F) and reverse match frame (Shift+F).
//
// F opens the source of the timeline clip under the playhead in the Source monitor, on the frame
// the program shows, with the clip's source range marked In to Out. Through a subclip it opens the
// subclip; through a multicam clip, the active angle's own clip; on a nested sequence it steps into
// the nest with the playhead on the matching frame. Shift+F does the reverse: from the frame in the
// Source monitor to the timeline clip that uses it (any clip of the same original: the subclip, its
// parent, or a multicam angle), selecting it and parking the playhead on that frame.
window.SpliceMatchFrame = (() => {
  const editor = window.Editor;
  const frame = () => 1 / editor.get().project.fps;
  const onGrid = (seconds, fps) => Math.round(seconds * fps + 1e-6) / fps;

  // Seconds of the clip's own media (a subclip's from its In, a multicam clip's on its multicam
  // timeline, a nest's on the nested sequence) shown at clip-local time `local`.
  function sourceAt(clip, local) {
    const speed = Number(clip.speed) || 1;
    if (clip.reverse) return clip.in + Math.max(0, clip.duration - frame() - local) * speed;
    return clip.in + window.SpliceEffects.sourceDelta(clip, 0, local);
  }
  // The clip-local time that shows source second `source`, or null when the clip never shows it.
  function localFor(clip, source) {
    const speed = Number(clip.speed) || 1, span = window.SpliceEffects.sourceDelta(clip, 0, clip.duration);
    const offset = source - clip.in;
    if (offset < -1e-6 || offset >= span - 1e-6) return null;
    if (clip.reverse) return Math.max(0, clip.duration - frame() - offset / speed);
    if (!window.SpliceEffects.rampPoints(clip)) return offset / speed;
    // A ramp's source position only grows with time: bisect it.
    let low = 0, high = clip.duration;
    for (let step = 0; step < 50; step++) {
      const middle = (low + high) / 2;
      if (window.SpliceEffects.sourceDelta(clip, 0, middle) < offset) low = middle; else high = middle;
    }
    return high;
  }
  // The original file a clip (or a source opened on its own) reads, and the seconds of that file
  // that its own media's second 0 is at: a subclip's In, a multicam angle's offset and In.
  function original(clip, project) {
    const resolved = editor.resolveClipMedia(clip, project);
    if (!resolved.item) return null;
    return {item: resolved.item, shift: resolved.inShift - (resolved.angle ? resolved.minTime : 0), resolved};
  }

  // The clip a match frame acts on: the selected clip when the playhead is over it, else the
  // picture the program shows, else the sound it plays.
  function timelineClip(state) {
    const t = state.time, spans = clip => clip.start <= t + 1e-6 && t < clip.start + clip.duration - 1e-6;
    if (state.selected && state.selected.type !== 'title' && spans(state.selected)) return state.selected;
    return state.activeClip || state.activeAudio || null;
  }

  async function match(notify) {
    const state = editor.get(), project = state.project;
    const clip = timelineClip(state);
    if (!clip) return notify('Park the playhead over a clip to match its frame.');
    const media = project.media.find(item => item.id === clip.mediaId);
    if (!media) return notify('This clip has no source to match.');
    const local = Math.min(Math.max(0, state.time - clip.start), clip.duration - frame());
    const source = sourceAt(clip, local);
    const span = window.SpliceEffects.sourceDelta(clip, 0, clip.duration);
    // A nest: step into it, on the frame the program shows.
    if (window.SpliceNested?.isNativeNested?.(media)) {
      await window.SpliceNested.enter(media.id);
      const inside = editor.get();
      editor.seek(Math.min(onGrid(source, inside.project.fps), inside.duration));
      const shown = editor.get().activeClip || editor.get().activeAudio;
      if (shown) editor.select(shown.id);
      return notify(`Stepped into ${media.name} at ${editor.sequenceTimecode(editor.get().time)}`);
    }
    if (Number.isInteger(clip.nestedSequence)) return notify('Open this nested Premiere sequence from the sequence list to match into it.');
    // A multicam clip: the active angle's own clip, on its own timeline.
    let target = media, at = source, from = clip.in, to = clip.in + span;
    if (media.multicam) {
      const resolved = editor.resolveClipMedia(clip, project);
      const angleMedia = project.media.find(item => item.id === resolved.angle?.mediaId);
      if (!angleMedia) return notify('The active angle of this multicam clip has no source.');
      const shift = (Number(resolved.angle.in) || 0) - (Number(resolved.angle.offset) || 0);
      target = angleMedia;
      at = source + shift; from += shift; to += shift;
    }
    const length = Number(target.duration) || Infinity;
    const fps = Number.isFinite(target.fps) && target.fps > 0 ? target.fps : project.fps;
    const marks = {in: Math.max(0, onGrid(from, fps)), out: Math.min(length, onGrid(to, fps))};
    if (!(marks.out > marks.in)) return notify(`This clip's frames lie outside ${target.name}.`);
    if (target.offline) return notify(`Relink ${target.name} to match its frame.`);
    editor.setSourceSettings(target.id, {sourceMarks: marks});
    window.SpliceSource.open(target.id, {at: Math.min(Math.max(0, onGrid(at, fps)), Math.max(0, length - 1 / fps))});
    notify(`Matched ${target.name} at ${editor.formatTimecode(at, fps)}${media.multicam ? ` (angle ${(clip.multicamAngle || 0) + 1})` : media.parentMediaId ? ' (subclip)' : ''}`);
  }

  // Reverse match frame: the timeline clip that shows the Source monitor's frame.
  function reverse(notify) {
    if (!window.SpliceSource?.isOpen?.()) return notify('Open a clip in the source monitor first.');
    const state = editor.get(), project = state.project;
    const id = window.SpliceSource.mediaId(), local = window.SpliceSource.time();
    const media = project.media.find(item => item.id === id);
    if (!media || local === null) return;
    // The source's own original and position in it (a multicam source plays its first picture angle).
    const self = original({mediaId: id, type: media.type, multicamAngle: editor.defaultPictureAngle(media, project)}, project);
    if (!self) return notify(`${media.name} has no source on this machine.`);
    const wanted = self.shift + local, fps = project.fps;
    const hits = [];
    for (const clip of project.clips) {
      if (clip.type === 'title') continue;
      const other = original(clip, project);
      if (!other || other.item.id !== self.item.id) continue;
      const at = localFor(clip, wanted - other.shift);
      if (at === null) continue;
      hits.push({clip, time: Math.min(clip.start + clip.duration - 1 / fps, onGrid(clip.start + at, fps))});
    }
    if (!hits.length) return notify(`This frame of ${media.name} is not in the sequence.`);
    // The selected clip when it holds the frame, else the first use in the sequence, picture first.
    const rank = hit => hit.clip.id === state.selectedId ? 0 : 1;
    hits.sort((a, b) => rank(a) - rank(b) || a.time - b.time || (a.clip.type === 'audio') - (b.clip.type === 'audio'));
    const hit = hits[0];
    editor.select(hit.clip.id);
    editor.seek(hit.time);
    notify(`Found in the sequence at ${editor.sequenceTimecode(hit.time)}` + (hits.length > 1 ? ` (${hits.length} uses)` : ''));
  }

  return {match, reverse, sourceAt, localFor};
})();
