# Interchange and the Resolve round-trip

Splice exchanges cuts with other applications in six ways:

| Route | Read | Write |
|---|---|---|
| Premiere Pro project (`.prproj`) | Yes (**↥ Open**) | Yes (**▣ Save**, **File → Save Premiere as…**) |
| FCPXML | 1.9–1.11 | 1.10 |
| Final Cut Pro 7 XML (XMEML) | Yes | Yes |
| CMX3600 EDL | Yes | Yes, one per picture track, plus optional sound EDLs |
| OpenTimelineIO (`.otio`) | Yes | Yes |
| DaVinci Resolve | `.drp` files and disk-library projects | New projects in a disk library; no `.drp` export |
| AAF for sound post (Pro Tools, Fairlight, Nuendo) | No | Yes: linked, or consolidated Broadcast WAVs with handles ([below](#aaf-for-sound-post)) |

Whatever the route, **nothing is dropped silently**. Every route produces a report that lists what it could not carry, clip by clip: **File → Project compatibility…** after an import, the export report and turnover package after an export, and **File → Resolve compatibility details…** for Resolve.

## Premiere Pro projects

- Splice reads and writes Premiere's gzip-compressed project graph. Open a multi-sequence project and pick a sequence in the sequence selector.
- When it saves an existing project, Splice keeps the original graph and changes only what you edited. Native objects that Splice cannot edit or render survive the round trip; **File → Project compatibility…** lists the effects and sources it flags.
- The Linux test suite compares timing with Adobe-authored reference data and checks that unchanged native objects survive round trips in projects with multicam, nested sequences, proxies, titles, wipes, audio automation and retiming. The bundled sample project was opened, edited and saved in Premiere Pro 27.0 on macOS, and Splice reopened Adobe's saved copy.
- **The native editor:** media you add in Splice and place can be saved back into the Premiere project when it is an H.264, HEVC or ProRes `.mp4` or `.mov` movie. The Premiere project names the file where it is (as a path relative to the project and an absolute one); Splice writes nothing beside your media and no audio files. Names with spaces, `%`, `#`, `?` or other alphabets are taken as they are. Only the movie's index is read, so a camera original of any size is quick to add. A file Splice cannot add (a sound file, a still, another codec, a movie with several audio streams, or a file that is missing) refuses the save and names the file and the reason; nothing is written. A proxy attached to a clip is never written in place of its original.
- **The reference application:** for newly placed media with several audio streams, choose a stream or the default stereo routing in the source monitor. The Premiere save keeps the camera picture and creates linked 24-bit PCM audio; move that generated audio with the originals.
- Linking media Premiere already has to another file is not saved: the save is refused naming the media. Relink it in Premiere.
- Multicam clips must be flattened before a Premiere save (Splice refuses otherwise). When a Premiere save reports a setting it cannot write, save a Splice working project to keep the edit.

## Exporting a timeline

**File → Export timeline…** writes:

- **FCPXML 1.10** for DaVinci Resolve and Final Cut Pro.
- **Final Cut Pro 7 XML** for Premiere Pro, Resolve and Avid. **For Premiere, use this one**: Premiere does not read FCPXML 1.x.
- **CMX3600 EDLs**, one per picture track, with optional sound EDLs. Picture EDLs carry picture only.
- **OpenTimelineIO.**
- A **turnover package** that zips them together with a report of everything each format could not carry. It can include a rendered reference movie with timecode and clip name burned in.

What each format carries:

| | FCPXML 1.10 | FCP 7 XML | CMX3600 EDL | OTIO |
|---|---|---|---|---|
| Tracks, gaps, record/source ranges | ✅ | ✅ | ✅ one EDL per track | ✅ |
| Source start timecode, reel | ✅ | ✅ | ✅ | ✅ |
| Drop-frame | ✅ | ✅ | ✅ | ✅ |
| Mixed frame rates | ✅ | ✅ | ⚠️ counted at the list's rate; in points rounded (reported) | ✅ |
| Dissolves and audio crossfades, with alignment | ✅ | ✅ | ✅ dissolve start; the cut point moves to it (reported) | ✅ |
| Dip to black, wipe | ⚠️ cross dissolve (reported) | ⚠️ cross dissolve (reported) | wipe; dip as dissolve (reported) | ⚠️ dissolve + kind in metadata |
| Linked picture and sound, J/L cuts | ✅ | ✅ | ✅ separate sound EDLs | ⚠️ separate tracks, link in metadata |
| Constant speed, reverse | ✅ | ✅ | ✅ `M2` | ✅ |
| Disabled clips | ✅ | ✅ | ❌ omitted (reported) | ✅ |
| Clip gain, fades, volume keys | ✅ | ✅ | ❌ reported | ⚠️ metadata only |
| Transform, opacity and their keyframes | ✅ | ⚠️ position approximate | ❌ reported | ⚠️ metadata only |
| Titles | ⚠️ basic title | ⚠️ text generator | ❌ reported | ⚠️ placeholder named after its text |
| Markers: name, note, duration | ✅ (no colour) | ✅ (no colour) | ⚠️ name and colour only | ✅ with colour |
| Clip markers | ⚠️ on the clip; reopen as sequence markers | ✅ on the clip | ⚠️ locators at their timeline position | ✅ on the clip |
| Grades, LUTs, pan, track mixer, captions, nested sequences, effects | ❌ reported per clip | ❌ | ❌ | ❌ |

Markers in detail (the report of each export says the same):

- **FCPXML** has no marker colours and no sequence markers. Sequence markers are written on the clip or gap under them, clip markers on their own clip on the frame where the clip shows them (a sped-up, slowed or reversed clip included), with name, note and duration. Final Cut Pro shows them; Resolve imports few or none from FCPXML. Splice reopens all of them as sequence markers.
- **FCP 7 XML** keeps name, note (the comment) and duration, with clip markers on their clips. It has no marker colours. On a retimed clip FCP 7 XML counts a clip marker in the clip's retimed frames, so on a sped-up clip (200 %) a marker on an odd source frame reopens on the source frame before it, which plays on the same timeline frame.
- **EDL** locators (`* LOC:`) in the first picture EDL keep the position, the name (60 characters) and the colour as the nearest of Avid's eight: purple is written as MAGENTA and orange as YELLOW. Notes and durations are lost, and clip markers become locators at their timeline position. Locators read back with their colour.
- **OTIO** keeps everything: name, colour, note (the comment), duration, and clip markers on their clips.
- A clip marker outside the part of its source the clip shows (in the export range) is not exported; the report names it.
- A **Premiere project** keeps sequence markers with their colour, note and duration; clip markers are not saved there. The save asks first and offers to convert them to sequence markers (see [editing](editing.md)).

Before exporting:

- **Unnest / Decompose in place** nested sequences and **Flatten multicam** clips. The report lists what is left out otherwise, including subclip limits and editorial metadata (camera, scene, take, log note, label, bin). See [Multicam, nesting, subclips and bins](multicam-nesting-bins.md).
- Effects (speed ramps, masks, keys, blend modes, stabilization) are not carried; a speed ramp is written as its average speed. See [Effects](effects.md).
- Camera RAW clips keep the original RAW path, reel and timecode; Splice's RAW settings are listed, not carried. See [Camera RAW](camera-raw.md).

Details that matter in practice:

- **Timecode:** each source starts at its embedded timecode. If a file cannot be read, the export stops and lists it, unless you choose to write 00:00:00:00 and flag the affected clips. Probing is limited to 60 s per export, and the report lists any sources left unprobed. The export starts from the sequence's own start timecode and its In/Out range, Out frame included.
- **EDL timecode** counts at the EDL's frame rate. Sources at other rates are converted and their in points rounded to that rate's frames (reported).
- **EDL dissolves:** an EDL cannot say where inside a dissolve the edit point sat, so a dissolve read back from an EDL starts at the cut. The picture is the same; the cut point may move.
- **Premiere positions:** FCP 7 XML writes scale and position the way Premiere reads them. Scale 100 is the media's own size, so media that Splice fits to the frame is written enlarged (960×540 media in a 1080p sequence is Scale 200). Pixel aspect ratios that FCP 7 XML cannot name are written as square and listed.
- **Path mapping:** one `from folder => to folder` rule per line, both absolute paths. When several rules match, the longest "from" folder wins. The report flags mapped names that Windows cannot hold. The receiving application asks you to locate media whose mapped path does not exist there.
- **Premiere** reads the FCP 7 XML. The `.otio` also imports into Premiere, but clip gain, opacity and scale are not applied from it. Premiere shows its own dialogs for every EDL.
- **Resolve** reads the FCPXML or FCP 7 XML. Resolve conforms EDLs by source timecode only, so sources without embedded timecode, or with overlapping timecode, can link to the wrong file (the report names them). Resolve refuses sound-only EDLs and drops empty tracks.

## AAF for sound post

An AAF is how sound post (Pro Tools, Fairlight, Nuendo) receives the cut. Splice writes it itself, in the Python standard library: the Compound File container, the AAF object model and the AAF Edit Protocol mob chains.

**Where:** the render queue's **Turnover package…** (consolidated or linked, with the reference movie or without one: choose *None (AAF only)*), or **File → Export timeline… → AAF** (linked only).

| Option | Meaning |
|---|---|
| Media: **Consolidated with handles** | One mono 24-bit Broadcast WAV per source channel for every used stretch of each source, widened by the handles where the source has them. Stretches of one source that meet are merged into one file. The WAVs go into `<package> Audio Files/` beside the `.aaf`, which refers to them by relative path; keep the folder with the AAF. In the native editor (**File → AAF turnover for sound…**) a folder of that name with anything else in it stays as it is, and the sound goes into one with a number; only an earlier turnover's own files are replaced, and it asks first. |
| Media: **Linked to the original files** | The AAF points at the camera and recorder files themselves (after path mapping). Pro Tools links WAV and AIFF only: camera files are listed in the report. |
| Handles | Frames each side, default 2 s. At the start or end of a source the handle stops there. |
| Sample rate | 48 kHz or 96 kHz session rate. Consolidated sound is resampled to it when the source differs. |
| Fades | **As fade transitions** (default): a Mono Audio Dissolve to silence against Filler, laid out the way Media Composer and Premiere write fades (and AS-01 describes one); or **in the clip-gain envelope**. Both follow Splice's own linear fade to within 0.2 dB (tested against Splice's render). A fade that cannot be a transition, because it meets a crossfade or the clip's two fades overlap, goes into the clip gain and is listed. |
| Reference movie | H.264 or ProRes Proxy with burnt-in timecode and clip names, in the same package; or none. |
| Picture guide track | A picture track in the AAF that references the reference movie (only with a movie). Pro Tools may show it offline; import the movie with **File → Import → Video**. |

What is in the file, per clip:

- **Tracks:** one mono AAF track per source channel: `A1` for a mono source, `A1 L`/`A1 R` for stereo, `A1 L R C LFE Ls Rs` for 5.1 (SMPTE order, numbered 1–6 as AS-01 asks), `V1 sound L/R` for a picture clip's own sound, `MC sound` for multicam angles that play together. A track's stem name is added to its name.
- **Timing:** clips are placed in samples at the session rate. A sequence frame edge `f` is sample `round(f × rate / fps)`, so clips stay butted at 29.97 and 59.94, where a frame is not a whole number of samples. The source offset is the clip's exact In point in samples (not snapped to a picture frame).
- **Names and timecode:** clip names (master clip names), original file names (master clip comments), the sequence start timecode (with drop-frame) and every source's start timecode (on its physical source), and in consolidated WAVs the original source time in the `bext` TimeReference.
- **Level:** clip volume, clip volume keyframes, track level and track volume automation, multiplied into one clip-gain envelope (Mono Audio Gain: a constant, or linear breakpoints). The DAW's faders stay at 0 dB. **Pan:** clip and track pan on mono sources (Mono Audio Pan): on the track when every clip of the track shares one constant pan (AS-01 asks for track pan), otherwise on each clip (listed).
- **Crossfades** between butted clips are Mono Audio Dissolve transitions with their cut point; one that follows silence becomes a fade-in.
- **Linked multichannel files:** one file source per channel, each describing the whole file (as Resolve writes a 5.1 WAV).
- **Disabled clips** are left out. **Nested sequences** and **multicam clips** are flattened to the source clips they play, keeping the level the nested sequence plays at the edges of the part shown, and taking a nested multicam clip's angle media along (a nested sequence played at another speed is listed instead). **Double-system sound** travels as its own clips; links between picture and sound are not an AAF notion.

What AAF does not carry, listed in the AAF report clip by clip: clip, track and master effects (EQ, compressor, gate, de-noise) and their settings; the levels of separated sound (such a clip has all of its sound); speed changes, reverse and speed ramps (written forward at normal speed from the In point; render such clips to WAV if they must play as edited); stereo balance on stereo sources; stems, 5.1 routing, mute and solo; markers.

### How far AAF is verified

- Every test export is read back by **pyaaf2 1.7.1** (an independent AAF reader) and its container by **olefile 0.47**, both test-only and pinned (`tests/aaf-test-requirements.txt`), never shipped and never imported by Splice. A strict MS-CFB reader in `tests/test_aaf_container.py` also walks every FAT, DIFAT and mini-FAT chain and every directory tree.
- The test media are counter signals, so every consolidated WAV sample names the source sample and channel it came from. The tests check clip placement to the sample, the source offset, handles, `bext` TimeReference, source and sequence timecode, gain, fades, crossfades and pan, at 23.976, 24, 25, 29.97 drop-frame and 59.94 fps, at 48 kHz and 96 kHz, for mono, stereo and 5.1 sources, 220 clips, Unicode names, clips running past the end of their source, zero-length, overlapping and disabled clips, multicam and nested sequences.
- The fade layout is compared with the transitions in Media Composer and Premiere AAF files, and the operation and parameter identifiers with Pro Tools, Media Composer, Premiere and Resolve files. The level a DAW plays from the AAF (clip gain times fade transitions) is compared, sample by sample, with Splice's own render of the timeline: within 0.2 dB above −40 dB, in both fade modes.
- Drop-frame timecode in the tests is computed by the tests themselves, not by Splice's timecode code.
- Injected bugs (a wrong sample offset, no handles, a wrong timecode, wrong drop-frame arithmetic, an invalid UMID length, gain under the wrong parameter, inverted pan, a broken FAT chain) each make the tests fail.
- **Not yet opened in Pro Tools, Fairlight or Nuendo.** A sample package was prepared for that check. Until it is reported, treat AAF as verified by an independent reader, not by a DAW.

Run the AAF tests with the pinned tools: `python3 -m venv /tmp/aaf-venv && /tmp/aaf-venv/bin/pip install --require-hashes -r tests/aaf-test-requirements.txt && /tmp/aaf-venv/bin/python -m unittest tests.test_aaf_export`. Without them, those tests are skipped; `tests.test_aaf_container` needs nothing extra.

## Importing a timeline

**File → Import timeline…** opens FCPXML 1.9–1.11, FCP 7 XML, a CMX3600 EDL or OTIO as a new project.

- Media that is not in Splice arrives offline, ready to relink. Anything not imported is listed under **Project compatibility**, including every clamped transform with its original value; repeated warnings are counted.
- For an EDL, choose its frame rate. The report names the start timecode it assumed.
- Speed ramps arrive at their average speed (with a warning). Compound clips are flattened. Multicam clips, captions, crops, filters and panners are reported by name, not imported.
- A long import can be cancelled.
- **Check the linked-media list before sharing a project.** The import lists every file it linked from this computer, because the timeline file chose those paths.

## Opening DaVinci Resolve projects

- **File → Open Resolve project (.drp)…**, or **File → Open from Resolve library…** and choose the library folder (the one that holds "Resolve Projects"). Network (PostgreSQL) libraries and Blackmagic Cloud are not supported.
- Splice only reads, from a private copy, and never changes the library. You can open a library on a read-only drive or while Resolve has it open. If Resolve is saving at that moment, Splice asks you to try again.
- For a project with several timelines, pick one in the sequence selector. Each timeline keeps your edits while you switch. If Resolve saved the project in the meantime, the timeline you switch to comes from the newer save.
- Media on this computer is linked in place, with nothing copied. When a project opens, Splice looks for its media for at most 45 s and 2,000 files, and only for media some timeline uses. Media from another computer (for example `E:\…` paths) or a missing file opens offline; use **File → Link media in place → Relink offline from folder**, which matches by folder and file name.
- Splice shows times from zero; the Resolve start timecode is kept with the project. Drop-frame is inferred from a drop-frame start hour; otherwise the timeline opens as non-drop.

What comes in:

| Imported exactly | Imported approximately (listed per clip) | Listed, not imported |
|---|---|---|
| Frame rate, resolution, start timecode | Position Y | Fusion compositions on clips; what of a grade or the mixer Splice has no control for (see below) |
| Tracks with names; clips with track, start, duration, source in, name, media | Zoom (even zoom only) | Generators (as placeholders); compound, multicam and nested timelines (as placeholders; also openable as timelines) |
| Linked picture and sound | Opacity | Clip markers, media pool markers, subtitle tracks |
| Disabled clips, disabled/hidden video tracks, muted audio tracks, locked tracks | Speed and reverse (a speed curve comes in at its average speed) | Rotation, anchor, pitch, yaw, flips, crop; pan and other clip audio settings |
| Clip volume (clamped above +6.02 dB) | Timeline markers (confirmed for Resolve 19 only) | Transitions other than cross dissolves, fade-ins and audio crossfades; ResolveFX/OpenFX; composite modes |
| Position X | Drop-frame | Media pool files that no timeline uses |
| Cross dissolves, video fade-in, audio crossfades (0 dB / +3 dB) | Color page grades, the Fairlight mixer and Fusion titles (see below; the native editor only) | Anything that failed to decode, with the reason |

### Color page, Fairlight and Fusion

The native editor opens these as its own settings, which you can change. The Resolve project keeps the originals, and a save back to a Resolve library never writes over them. The reference application lists them as not imported.

- **Color page grades.** The nodes of the version in use, in their order: the first one that does something becomes the clip's color settings, those after it its secondary corrections. The primary wheels (lift, gamma, gain, offset), the luma mix, the custom curves and saturation follow Resolve's formulas. Contrast and pivot, temperature, tint, highlights, shadows, color boost, the gamma of a single channel and a curve with more bends than Splice's 16 points hold are close to Resolve, not exact. A setting past Splice's range opens at the end of it, and is listed. A LUT at the end of a grade is loaded from Resolve's LUT folder on this computer; without it, the report names the file.
- **Left out of a grade, and listed with the number of the node:** a node that corrects a part of the picture (a key, window or magic mask: applied to the whole picture it would be wrong), one that is switched off, HDR and log wheels, the RGB mixer, a hue rotation, the hue against hue or luma curves, noise reduction, ResolveFX and OpenFX, a LUT with corrections after it, and nodes that branch or join (parallel and layer mixers, outside nodes). A grade with keyframes opens with its first values. The grade of a whole timeline is not imported.
- **Fairlight mixer.** For each track the fader, pan, solo and mute, the EQ, and the compressor, expander or gate, and limiter; for the main bus, its EQ and dynamics on Splice's master. A bus's fader is added to the tracks that go to it. The dynamics are close to Resolve's, not exact. Plug-ins are listed by name. Splice cannot see whether the mixer has automation, and says so.
- **Fusion titles.** A title made with Text+ opens as a Splice title with its text, font, size, place and color; its animation and other tools are not shown. Titles made without Text+ stay placeholders.
- **Fusion compositions on clips** are listed with the names of their tools and their text. Splice shows the clip without them.
- **Splice projects made from a Resolve project by an earlier version** stay as they are: open the Resolve project again to have its grades, mixer and titles.

**File → Resolve compatibility details…** shows what an import left out, clip by clip. The native editor shows that list when it opens the project.

## Saving to a Resolve library

**File → Save to Resolve library…** writes your cut as **a new project** in a Resolve disk library, for the colorist to open from Resolve's Project Manager. There is no `.drp` export; use FCPXML to reach other editors.

A project opened from a `.drp` is saved from a private copy of the `.drp` that Splice keeps when you open it (in Splice's settings folder, readable by you alone; a copy no recent project refers to goes after 30 days, and the folder is held under 2 GB, as for library projects). That way of saving is not proven against Resolve yet, so **Check** and **Save new project** need **Allow changes not yet proven against Resolve** ticked, and the library must hold one Resolve 21 project to take the database layout from. If the copy is gone or is not the version you opened, open the `.drp` again.

Safety rules (each has a test):

- **An existing project is never modified or replaced.** The name must be new (compared the way Windows compares names) and valid on Windows.
- The library must be one Resolve created. The project is built in a staging folder inside the library and moved in with one rename that never replaces anything.
- If anything fails, nothing is left in the library. A save that is killed half-way is cleaned up by the next save or the next server start.
- Before the move, Splice reads the project back with its own reader and compares every written timeline with what it meant to write. Any difference aborts the save and shows it.

What is written:

| Written | Written only if you allow it (reported) | Reported, not written |
|---|---|---|
| Trims, moves, reorders, deletions; inserted clips from pool media; picture–sound links | New media of kinds Resolve has not been verified to take (**Allow media kinds Resolve has not been verified to take**) | Titles and other Splice-only clips; copies of Resolve generators, titles, compound and multicam clips |
| New media of verified kinds: H.264 MP4 with PCM, 24-bit WAV, ProRes 422 HQ, RGBA PNG, MP3 44.1 kHz | Track lock / hide / mute, Position X, and a project converted from a `.drp` (**Allow changes not yet proven against Resolve**) | Speed changes, ramps, reverse, keyframes, Splice grades and LUTs, zoom, Y, rotation, opacity, clip fades, clip pan, effects |
| Disabled picture clips; clip volume in dB | | Picture transitions and fades; sound crossfades outside the tested range |
| Sound crossfades: Cross Fade 0 dB / +3 dB, centred, 2–16 frames, at 29.97 fps | | New tracks; markers; captions; resolution and frame-rate changes; In/Out marks; track gain, pan and solo; renames of clips and media |
| For the pieces of a clip that is cut or copied in Splice: a copy of its grade and its Fusion composition | | Changes to grades, the mixer and Fusion titles made in Splice (Resolve keeps its own) |
| Timeline and track renames; start timecode | | Deleting a clip that carries Resolve work (grade, Fusion, effects, markers): the clip is kept and reported |
| Media paths through the path mapping | | Any field the writer does not know |

The report groups each kind into one line with a count and up to five places; **Show all** lists every place.

### How far the Resolve round trip is verified

- The reader was checked against a collection of real Resolve projects: an untouched re-save through the writer reproduced 84 timelines and 51,521 database rows exactly (apart from the intended new project id and name).
- Projects made by an earlier version of the writer (copies, trims, re-cuts with inserted and reordered linked clips, new media-pool rows, sound crossfades) were opened in Resolve and confirmed. The current writer writes the same rows.
- **Projects written by the current writer itself had not yet been opened in Resolve** when it merged (PR #12). A set of test projects was prepared for that check; until it is reported, treat Resolve write as verified by Splice's own reader and the row comparison, not by Resolve.

## Known limits

- AAF: not yet opened in Pro Tools, Fairlight or Nuendo. Pro Tools links WAV and AIFF only, so a linked AAF to camera files needs a consolidated AAF instead. No embedded-media AAF and no AAF import.
- Premiere: reversed linked pairs arrive unlinked (a Premiere limit, reported per clip). Sub-frame in points are read at the whole frame by Premiere (reported). Premiere graphics import into Splice as plain titles (text only).
- FCP 7 XML positions for anamorphic media, and rotation sign, are untested in Premiere. The latest position/scale evidence had not been re-imported into Premiere when the interchange PR merged.
- FCPXML from mixed-rate timelines has not been tried in Resolve. Resolve's OTIO import failed on an early file ("Operation canceled", then a crash); the `.otio` was changed afterwards and has not been rechecked in Resolve.
- No format carries titles exactly; each receiving application makes its own generator or placeholder.
- Resolve: grades have been compared with published measurements of Resolve's controls, not side by side with Resolve on the same picture. The copies of a grade and a Fusion composition that cut pieces get have not been opened in Resolve yet; the composition of a cut piece starts where the whole clip's does, so check the timing of one that moves.
- Resolve: network libraries, Blackmagic Cloud and `.drp` export are not supported. Clip markers are not imported (their unit is not settled).
- A path check on a hung network mount is abandoned when its time runs out, not interrupted.
