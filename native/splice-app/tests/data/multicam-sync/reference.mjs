// Runs the reference's multicam.js `computeAngles` on cases.json and writes expected.json:
//   node reference.mjs <repo>/multicam.js
// (the Rust test `tests/pro.rs` compares the native sync with these offsets).
import fs from 'node:fs';
import vm from 'node:vm';
import path from 'node:path';
const here = path.dirname(new URL(import.meta.url).pathname);
const source = fs.readFileSync(process.argv[2], 'utf8');
const window = { Editor: { formatTimecode: s => String(s), subscribe() {} } };
const context = vm.createContext({ window, document: { readyState: 'complete', addEventListener() {} }, console, Math, Number, String, Set, Map, Array, Date });
vm.runInContext(source, context);
const mc = window.SpliceMulticam;
const cases = JSON.parse(fs.readFileSync(path.join(here, 'cases.json'), 'utf8'));
const out = {};
for (const [name, c] of Object.entries(cases)) {
  const project = { fps: c.fps, media: c.items, clips: c.clips || [], markers: c.markers || [] };
  const r = mc.computeAngles(c.items, c.method, project);
  out[name] = r.ok ? { angles: r.angles.map(a => ({ mediaId: a.mediaId, offset: a.offset, in: a.in, duration: a.duration })) } : { error: r.error };
}
fs.writeFileSync(path.join(here, 'expected.json'), JSON.stringify(out, null, 2) + '\n');
console.log(JSON.stringify(out));
