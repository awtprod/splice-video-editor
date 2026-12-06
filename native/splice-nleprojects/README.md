# splice-nleprojects

Premiere Pro (`.prproj`) and DaVinci Resolve (`.drp`, disk-library `Project.db`) projects for
the native rewrite (`docs/native/architecture.md`), ported from the reference application:
`premiere.py`, `premiere_effects.py`, the vendored py-premiere, and `resolve/`.

Every format is read into the reference's project shape (a `.splice.json` value), which
`splice_model::migrate::import_reference` turns into the native model (`splice-nleprojects
import`). What a file holds that the reference does not map is listed in
`compatibilityWarnings`, never dropped silently. The command logic is in `src/cli.rs` so the
general `splice` command can take it over.

```sh
cargo test -p splice-nleprojects
cargo run -p splice-nleprojects -- inspect project.prproj            # or .drp, or Project.db
cargo run -p splice-nleprojects -- import project.drp out.splice.json --index 1
cargo run -p splice-nleprojects -- premiere-open --index 0 < project.prproj > project.json
cargo run -p splice-nleprojects -- premiere-save --output project.prproj < project.json
cargo run -p splice-nleprojects -- drp-open --timeline-id ID < project.drp
cargo run -p splice-nleprojects -- library-open "Resolve Projects/Users/guest/Projects/X/Project.db"
cargo run -p splice-nleprojects -- library-list "Resolve Projects"
```

Exit status: 0 done, 1 refused (the reason on stderr), 2 usage.

Writing is safe by construction: `import` and `premiere-save --output` write a new file beside the
destination, flush it, check it (the native project parses; the Premiere project reads back) and
rename it into place, so a refusal or failure leaves an existing destination byte for byte as it
was; a replaced file keeps its mode, and its owner and group where permitted. An output that is the input (by any path: `..`, symbolic or hard link, letter case) is
refused, and so is anything a Resolve library is made of (`Project.db`, `-wal`, `-shm`,
`-journal`, an existing SQLite file): this crate never writes Resolve libraries. Without
`--output`, `premiere-save` writes to standard output only after the whole save succeeded; do not
redirect it onto an existing project, since the shell empties the file before the save starts.

## What each format carries

| | Premiere `.prproj` | Resolve `.drp` | Resolve library `Project.db` |
|---|---|---|---|
| Import | Every sequence: tracks, clips (video, audio, titles, nested sequences, generators as placeholders), in/out, speed and reverse, time-remap flag, Clip > Enable, links, transitions (dissolve, dip to black, wipe, sound crossfades; others kept as `native` with their match name), Lumetri and Splice brightness, volume and its fades or keyframes, Motion (position, scale, rotation and their keyframes), opacity and keyframes, title text/position/size/font/colours/outline/alignment, sequence markers (note, duration, colour), captions (text, timing, font, size, fill), track lock/sync lock/hidden, audio track gain/pan/mute, start timecode and drop-frame display, bins, media paths, unused media and generators in bins | Timelines (and compound/multicam clips as ordinary tracks), tracks and their names, clips, generators and Fusion titles as placeholders, in points, speed/reverse from the retime map, transform (position x measured; y and zoom approximate), opacity, clip volume in dB, disabled clips, locked/hidden/muted tracks, links, cross dissolves and sound crossfades, timeline markers, media pool entries a timeline uses, bins, frame rate, resolution, start timecode (drop-frame inferred only from a drop-frame hour) | The same as `.drp`, read through a private snapshot (opening never reads the library in place; listing reads each `Project.db` in place, read-only and immutable, after its size, header and sidecar checks) |
| Warned, not imported | Track solo, volume keys outside the trim, generators (no preview), anything the reference warns about | Every unsupported item with its timeline, track and timecode (grouped per kind): grades, Fusion compositions, Fairlight clip effects and mixer, other Inspector effects, clip markers, unknown flags, offline or foreign media | Same as `.drp` |
| Export | Into the project it came from (`premiereOriginal`), or a new project: see below | Not exported by the reference | The reference saves into libraries (`resolve/save.py`); not ported here, and refused (see below) |

### Premiere export (`premiere-save`)

A project opened from a `.prproj` is saved by editing its original object graph in place, so
everything Splice does not represent stays as Premiere wrote it. A new project (or a `.prproj`
without a sequence) is built the way py-premiere builds one: an empty project, a sequence from the
1080p25 preset at Splice's rate and size, MP4/MOV media imported from the file's own `moov` box,
clips, linked camera sound on a free audio track, Type-tool titles and transitions. Ported: new clips, titles (text, position, size, font, alignment, outline width) and
transitions (added, replaced, removed), sequence name, start timecode and drop-frame display, track
lock/sync lock/hidden, audio track gain/pan/mute, markers (add, edit, remove, colour), caption
timing and removal, clip start/end/in/out, moving clips between tracks, speed and reverse,
Clip > Enable, deleting clips (and their transitions), links (kept, removed or made), and every
effect `premiere_effects` writes (Lumetri, Splice brightness, volume, Motion, opacity, their
keyframes, clip fades), attaching components from the reference's Adobe-saved templates
(`vendor/splice-effects`).

Malformed input is an error, never an empty timeline (`clips` must be a list of objects; an empty
list is a real empty timeline). Text XML 1.0 cannot carry (control characters) is refused, and every
saved project is parsed again before it is handed out. Every field the writer does not write must
still read as the original does; otherwise the save is refused naming it (a clip's new media, an
unknown clip setting, a colour, transform, title or keyframe setting Premiere is not given, media
renames, bin moves, track counts, mixer and caption settings Premiere does not store, volume on
a picture clip, a caption moved to another track, and any change to a transition the writer does
not author: Premiere's own, read as `native`, or a style it does not know), where the reference
silently drops them.

Refused with a message (the reference writes these; the native writer does not yet): new
captions and caption text or style edits, title colour and outline-colour edits, media relinks and
bin moves, importing media other than MP4 and MOV movies, one sound stream of a multi-stream file,
retimed fades and dips, subclips.

## Untrusted input

- Sizes: `.prproj` 50 MB packed / 250 MB of XML; `.drp` 256 MB, 20,000 members, 128 MB per XML
  member, 384 MB of XML; library 512 MB, 600,000 rows, 384 MB loaded, 32 MB per value; zstd 64 MB
  per blob and 400 MB per project. Each limit is checked while reading, so a bomb stops one byte
  past it (gzip, zip and zstd alike).
- XML: no document type is accepted, so no entity is ever defined or expanded; only the five
  predefined entities and character references resolve; depth, element and attribute counts are
  bounded.
- zstd: one frame, no dictionary, block headers walked first, declared size enforced, window
  bounded (64 MB), checksum verified, decoded a block at a time by `ruzstd` 0.9.1 or later, which
  bounds each block's output at 128 KiB (RUSTSEC-2026-0344; `tests/robustness.rs` refuses a 65 KB
  frame that would expand to 2.6 GB, within a 300 MB memory rise).
- SQLite (bundled 3.54 or later, RUSTSEC-2026-0459): a project with a `-wal` or `-journal` beside
  it is refused as being saved; otherwise a snapshot copied once the file holds still, opened
  read-only and immutable in a private folder (so it never has a sibling log) with a
  deadline, `trusted_schema` off, `quick_check` first.
- Tests: `tests/robustness.rs` (gzip bomb, zip bomb, entity bomb, 10,000-deep nesting, a few
  thousand random damages of the fixtures, the drp sample and zstd frames, none panicking).

## Conformance

`tests/nle_projects.py` routes the reference's `test_premiere.py` and `test_resolve.py` through
this binary when `SPLICE_NLE_PROJECTS` is set; `tests/nle_conformance.py` runs them, counts the
tests that really reached the binary and fails on any failure not listed with its exact test id
and exception, on any unlisted skip, and when fewer tests reach the binary than it records.
`tests/nle_premiere_parity.py` checks every Adobe fixture: opening equal to the reference with the
same JSON number types, and saving (unedited and with 12 kinds of edit) byte-identical or
reopening identically.
Reading limits the tests lower with `mock.patch` are passed on (`--limit NAME=VALUE`). Resolve
media linking is the caller's callback: the binary reports the paths (`--pending-media`), the
callback runs in Python as in the reference, and its results come back (`--link-results`).
Divergences are listed in `docs/native/architecture.md` ("Premiere and Resolve projects").
