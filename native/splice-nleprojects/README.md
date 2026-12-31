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
cargo run -p splice-nleprojects -- import project.drp out.splice.json --index 1   # out must not exist; --replace: an old Splice project may be replaced
cargo run -p splice-nleprojects -- premiere-open --index 0 < project.prproj > project.json
cargo run -p splice-nleprojects -- premiere-save --output project.prproj < project.json
cargo run -p splice-nleprojects -- drp-open --timeline-id ID < project.drp
cargo run -p splice-nleprojects -- library-open "Resolve Projects/Users/guest/Projects/X/Project.db"
cargo run -p splice-nleprojects -- library-list "Resolve Projects"
cargo run -p splice-nleprojects -- resolve-save < request.json        # a new project in a Resolve library
```

Exit status: 0 done, 1 refused (the reason on stderr), 2 usage.

Writing is safe by construction: `import` and `premiere-save --output` write a new file beside the
destination, flush it, check it (the native project parses; the Premiere project reads back) and
rename it into place, so a refusal or failure leaves an existing destination byte for byte as it
was. `import` never replaces an existing file: its output must not exist, unless `--replace` is
given and the file is a Splice project (a JSON object with a schema version and its clips); a file
that appears at the name while the project is written is not replaced either (the new file is
placed with a rename that fails when the name is taken); a replaced file keeps its mode, and its owner and group where permitted. An output that is the input (by any path: `..`, symbolic or hard link, letter case) is
refused, and so is anything a Resolve library is made of (`Project.db`, `-wal`, `-shm`,
`-journal`, an existing SQLite file): `--output` never writes into a Resolve library, and
`resolve-save` (below) only ever adds a new project folder to one. Without
`--output`, `premiere-save` writes to standard output only after the whole save succeeded; do not
redirect it onto an existing project, since the shell empties the file before the save starts.

## What each format carries

| | Premiere `.prproj` | Resolve `.drp` | Resolve library `Project.db` |
|---|---|---|---|
| Import | Every sequence: tracks, clips (video, audio, titles, nested sequences, generators as placeholders), in/out, speed and reverse, time-remap flag, Clip > Enable, links, transitions (dissolve, dip to black, wipe, sound crossfades; others kept as `native` with their match name), Lumetri and Splice brightness, volume and its fades or keyframes, Motion (position, scale, rotation and their keyframes), opacity and keyframes, title text/position/size/font/colours/outline/alignment and grade, sequence markers (note, duration, colour), captions (text, timing, font, size, fill), track lock/sync lock/hidden, audio track gain/pan/mute, start timecode and drop-frame display, bins, media paths, unused media and generators in bins | Timelines (and compound/multicam clips as ordinary tracks), tracks and their names, clips, generators and Fusion titles as placeholders, in points, speed/reverse from the retime map, transform (position x measured; y and zoom approximate), opacity, clip volume in dB, disabled clips, locked/hidden/muted tracks, links, cross dissolves and sound crossfades, timeline markers, media pool entries a timeline uses, bins, frame rate, resolution, start timecode (drop-frame inferred only from a drop-frame hour). For the native editor (`importer::for_native`) also: Color page grades as Splice's colour settings, the Fairlight mixer as the track mixer and master, Text+ titles as titles | The same as `.drp`, read through a private snapshot (opening never reads the library in place; listing reads each `Project.db` in place, read-only and immutable, after its size, header and sidecar checks) |
| Warned, not imported | Track solo, volume keys outside the trim, generators (no preview), anything the reference warns about | Every unsupported item with its timeline, track and timecode (grouped per kind): grades, Fusion compositions, Fairlight clip effects and mixer (for the native editor, what of them it does not show), other Inspector effects, clip markers, unknown flags, offline or foreign media | Same as `.drp` |
| Export | Into the project it came from (`premiereOriginal`), or a new project: see below | Never written back as a `.drp` (nor by the reference): saved as a new library project whose seed the `.drp` is converted into, only with "allow unproven changes" | A new project in the same library, made from a copy of the original (or a template project): see below. The original project is never changed |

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
unknown clip setting, a colour, transform, title (a weight, spacing, shadow, box, line sizes, roll or crawl) or keyframe setting Premiere is not given, media
renames, bin moves, track counts, mixer and caption settings (the captions' look) Premiere does not store, volume on
a picture clip, a caption moved to another track, and any change to a transition the writer does
not author: Premiere's own, read as `native`, or a style it does not know; a clip's own name; a
keyframe that holds or eases, as every key is written linear), where the reference silently drops
them. A clip Premiere does not have (placed, pasted, or the new piece of a cut clip; in a new
project, every clip) is held to the same list: there each such setting must be at its default, so
its boost and effects and its channels are refused by name, while its fades and crossfades are
written. A refusal names the clip (name, track, timecode) and the setting as the application shows
them, and carries `Error::unwritten` (the command line adds "(not ported)").

A linked sound comes in with its picture's transition in Splice and only with its own in Premiere, so
`premiere::sounds` asks the mix's own rule (`splice_audio::follow`) what each sound comes in with: a
crossfade (its picture's dissolve or wipe, or its override) is written on the sound's track, a cut
leaves none there, and a dip, which Premiere has no sound transition for, is refused with the way
out. A dip with no sound before it (a film that comes up from black) only fades in, and is saved as the
one-sided crossfade it sounds like. A clip that comes in as it did when the project was opened keeps what Premiere has.
A new camera clip's own sound is put on a free audio track, where Premiere crossfades it with whatever
comes in with a transition at its end. So its track is chosen by what follows there: beside the sound it
crosses with in the mix, or else apart from others and, when the next picture's transition takes it out,
running on to the end of that transition with a fade out. A dip is a dip where such a sound ends, and is
refused as above; so is a camera sound for which no track is left, or whose own fades are in the way. What is
in the way is named with what takes it out of the way, such as the sound right after it, to be told to Cut.
`tests/premiere_layouts.rs` saves every way two sounds can meet at a cut (`splice-audio/tests/layouts`,
1,173 cases, the cut at one of five frames), opens it again and compares it with the mix: the same, or refused.
`tests/premiere_films.rs` does the same with whole films of 30 shots in six rates, and does what a refusal says until
the film saves. Times are compared to a microsecond (`model::SAME`) and written on the frame's tick: a start and a
length in seconds need not add up to exactly the next start.
All clips that Splice's own checks refuse are named in one message, a line for each reason, at most ten. After a
refused camera clip only what it leads up to is left unjudged, not what starts there on other tracks. (What the
effects writer refuses, such as volume keyframes with fades, comes one at a time.)
`mark_cuts`, which the application calls on an opened project, marks a linked sound that cuts in Premiere under its
picture's transition as told to Cut, so that it does not follow the picture. A sound with a transition only Premiere
knows (its Exponential Fade) does not cut there and is not marked: it would be saved without it. `open_project` marks
none, being the reference's.
`tests/premiere_sounds.rs` reads the saved file's `AudioTransitionTrackItem`s. `tests/premiere_unwritten.rs` sets every field of
the schema's clip, one at a time, on both kinds of clip: it reads back or the save is refused.

Refused with a message (the reference writes these; the native writer does not yet): new
captions and caption text or style edits, title colour and outline-colour edits, media relinks and
bin moves, importing media other than MP4 and MOV movies, one sound stream of a multi-stream file,
retimed fades and dips, subclips.

### Resolve save (`resolve-save`)

The reference's `resolve/save.py` and its writer, ported whole. Standard input holds the dialog's
request (`payload`: library, new name, user, seed, timelines, path mapping, opt-ins, `confirm`),
the kept original the caller found for the seed (`originals.library` / `originals.drp`), Splice's
private folder (`scratch`), the local file of each media URL in the request (`media`), whether a
`.drp` may seed a save (`drpSeed`) and optionally the time new media are stamped with (`now`). The
report goes to standard output; a refusal goes to standard error as JSON naming the reference's
exception class (`PlaceError`, `WriteError`, `ResolveError`, `MediaPoolError`, `ValueError`).

- What it writes: the seed (the original's kept copy, its live `Project.db` if unchanged since it
  was opened, a template project, or a `.drp` converted with a Resolve 21 project of the library
  as the schema donor) is copied, changed in one SQLite transaction and checked; everything Splice
  did not edit carries over row for row. Written: trims, moves, track changes, deletions (clips
  carrying grades, Fusion, effects or markers are kept and reported), new clips from pool media
  or from new files authored from their measured facts (`ffprobe`; the verified kinds only unless
  allowed), a copy of the grade and the Fusion composition for each further piece or copy of a
  clip, links, disabled pictures, clip volume (dB), timeline rename and start timecode, track
  names, and Resolve's 0 dB / +3 dB sound crossfades at 29.97 fps (2 to 16 frames, centred).
  Written only with "allow unproven changes": track lock/hide/mute flags, position X, a `.drp`
  seed. Everything else is reported per clip and not written (keyframes, colour, other
  transforms, titles, fades, picture transitions, new tracks, speed changes on new clips, blur, sharpening, grain...).
  A part of a picture that Splice hides and Resolve will show is a `warning` of its own, shown first.
- Safety, exactly as the reference: the folder must be a disk library Resolve made (a `User.db`
  or a project of Resolve's), with no link below it; the name must be new after Unicode
  normalization and case folding and one Windows and shares can hold. The project is built in
  `Resolve Projects/.splice-staging/build-*` on the projects' file system under an exclusive
  `flock`ed lock of its name, given the modes and owner of the library's projects and moved in
  with one `renameat2(RENAME_NOREPLACE)` (Windows: `MoveFileExW` without
  `MOVEFILE_REPLACE_EXISTING`; elsewhere the name is first claimed with an exclusive `mkdir`), so no
  existing project is ever replaced or changed; a second save of the same name fails cleanly;
  what killed saves left is removed by the next one (only Splice's own, marked entries, never a
  live save's). A check (`confirm` false) runs the same path in the private folder. The
  reference does not detect Resolve having the library open and does not need to: it never
  writes into an existing project, and the new one appears beside the others.
- Verified before it is placed: SQLite's integrity check; the seed's journal mode (rollback),
  page size and encoding kept and no `-journal`/`-wal`/`-shm` left; every row the writer did not
  mean to change identical (compared row by row, the new project id standing for the old); and
  the project read back with Splice's reader, each timeline compared with what was meant
  (tracks, starts, durations, in points, links, disabled clips, transitions per cut). Any
  difference refuses the save and nothing is placed.
- A picture transition is reported as not written, and so is the crossfade or dip of a linked sound
  that follows it.
- New media are measured on this computer: its local time zone comes from the system's zone
  data (`TZ`, `/etc/localtime`; on Windows `GetDynamicTimeZoneInformation` and
  `SystemTimeToTzSpecificLocalTimeEx`, the rules in force at the file's time). A confirmed save
  never places a project that leaves out a clip because its new file could not be measured (an
  unknown time zone, no `ffprobe`, a file that is not linked): it is refused, naming the clips,
  where the reference reports them and saves anyway; a check still lists them.
- `drpSeed` must be the JSON value `true` (the reference has no converter unless its caller passes
  one); anything else refuses a `.drp` seed even with "allow unproven changes".
- The crate's only `unsafe` code is `src/resolve/win.rs`: `MoveFileExW` without
  `MOVEFILE_REPLACE_EXISTING` and the time-zone conversion, each with its safety argument
  (`unsafe_code` is denied everywhere else).

Its refusals are tested with the fault injected at the production step it guards
(`resolve::save::Hooks`; `tests/resolve_save.rs`, whose header maps each of the 13 reference
tests that skip under the native switch to its native counterpart). The `--output` writes go to a
sibling created `0600` whatever the umask; the owner is set on the open file before the final
mode (so set-group-id bits survive), and a temporary copy a killed write left is removed by the
next write to the same file. Unlike `splice_media::place` it does not carry an access list (POSIX
ACL) over, and keeps the mode when the group cannot be kept.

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

`tests/nle_projects.py` routes the reference's `test_premiere.py`, `test_resolve.py` and
`test_resolve_write.py` through this binary when `SPLICE_NLE_PROJECTS` is set;
`tests/nle_conformance.py` runs them, counts the tests that really reached the binary and fails
on any failure not listed with its exact test id and exception, on any unlisted skip, and when
fewer tests reach the binary than it records. Last run: 199 tests, 184 pass, 0 fail, 15 skipped
(2 open tests and 13 save tests that inject faults by patching the reference's own functions,
which a subprocess cannot see); 109 of them reached the binary (75 open, 34 save tests). The other
49 save tests are unit tests of the reference's internals (codecs, path mapping, staging clean-up,
item and media rules) and run against the reference only; their Rust ports have their own tests
here. `tests/nle_premiere_parity.py` checks every Adobe fixture: opening equal to the reference
with the same JSON number types, and saving (unedited and with 12 kinds of edit) byte-identical or
reopening identically. `tests/nle_resolve_write_parity.py` saves 12 edits of the synthetic seed
library (trims, moves, inserts, new media, effects, crossfades, deletions, a check, a template, a
`.drp` seed with and without the opt-in) with both and requires the same report and the same rows
in every table of the written project, random ids masked.
Reading limits the tests lower with `mock.patch` are passed on (`--limit NAME=VALUE`). Resolve
media linking is the caller's callback: the binary reports the paths (`--pending-media`), the
callback runs in Python as in the reference, and its results come back (`--link-results`).
Divergences are listed in `docs/native/architecture.md` ("Premiere and Resolve projects").
