# Known issues

Problems that are known and not fixed yet, and what to do meanwhile. The native editor
(0.2.0-alpha.5, and the older alphas) comes first, then the older [reference application](#the-reference-application).
What is not built at all is listed under [What it lacks](../README.md#what-it-lacks).

## The native editor

### In 0.2.0-alpha.3 and older (fixed in 0.2.0-alpha.5)

- **Two windows with the same project overwrite each other's saves**: the last one to save wins, and nothing is said.
  Meanwhile, keep a project open in one window only. 0.2.0-alpha.5 asks first.
- **Phone films and photos stored on their side or upside down are shown that way.** Meanwhile, turn and scale the clip. In
  0.2.0-alpha.5 they stand, and it marks the clips of older projects for you to look at.
- **A title's start cannot be dragged to an earlier time.** Meanwhile, move the title and drag its end.
- **Every digit typed into a number field is an undo step of its own.** Meanwhile, undo as often as you typed.
- **Escape does not close the small windows** (Models, Proxies and others); it takes the selection away. Meanwhile, use their
  close button.
- **The status line can go on naming something the assistant has put right.** Meanwhile, go by the clip's own row.
- **Resolve projects open without their Color page grades, Fairlight mixer and Fusion titles**, and when a clip is cut in
  Splice, only its first piece has the grade and the Fusion composition in a project saved to a Resolve library. Projects
  opened from Resolve in an older version stay that way: open the Resolve project again in 0.2.0-alpha.5.
- **On Linux, a library with a known fault is inside** (`zbus`,
  [RUSTSEC-2026-0752](https://rustsec.org/advisories/RUSTSEC-2026-0752)): Splice could stop answering a screen reader or
  another program on the same computer. This has not been seen. Meanwhile, start Splice again if it happens.

### In 0.2.0-alpha.2 and older (fixed in 0.2.0-alpha.3)

- **Exports waiting in the render queue are not kept.** Quitting asks first; a crash, or Windows ending the session, drops
  them without asking. 0.2.0-alpha.3 keeps them, and those that failed with the reason, until they are made or you take them
  off. No half-written file takes the place of a finished one.

### In 0.2.0-alpha.1 only (fixed in 0.2.0-alpha.2)

- **`splice export` writes a silent sound track.** The command never gave the encoder the mix.
  Exports from the editor (File > Export…) are not affected. Meanwhile, export from the editor.
- **H.264 and HEVC need an encoder the computer may not have**, and the Export dialog only says so
  after you choose them. 0.2.0-alpha.2 can also use an FFmpeg you installed
  ([H.264 and HEVC](../README.md#h264-and-hevc)). Meanwhile, export ProRes or DNxHR and convert it.
- **A Premiere project saved back on Windows names the media you added in a form other programs may
  not find** (paths that begin with `\\?\`), and an AAF made from such a project can name them
  wrongly too. 0.2.0-alpha.2 writes ordinary paths, and corrects the old ones when it hands work over.
  Meanwhile, relink those clips in Premiere if it says they are offline.

### Going back from 0.2.0-alpha.2 to 0.2.0-alpha.1

- **A part of a picture hidden by a mosaic or a blur is visible in 0.2.0-alpha.1**, which does not know that
  setting. It keeps the setting in the file and shows, and exports, the picture without it.
  Meanwhile, hand over a rendered movie instead of the project.
- **The reference application shows it too**, for the same reason.
- **0.2.0-alpha.1 leaves out what else came later**, and keeps it in the file: secondary corrections, input
  colours, blur, sharpening, grain, noise reduction, moving titles and attached proxies. Log footage looks
  flat there.

### Going back from 0.2.0-alpha.3 to 0.2.0-alpha.2 or older

- **A project with one of the new transitions does not open in 0.2.0-alpha.2 or older**: an iris, a box, a clock or a
  wipe by a picture; a film dissolve, a blur, a zoom, a whip pan or a light leak. One is enough, and the message only says that the
  transition style is invalid. Nothing is damaged: the newer Splice opens the project as before. If you share
  projects, update every copy of Splice first, or change those transitions to a dissolve, a wipe, a push or a slide.
- **Nor does one with a magic mask or a depth mask**, on a clip or as the window of a colour correction, also one that
  is switched off: 0.2.0-alpha.2 says "Invalid mask". Remove those masks, or use drawn ones, before you hand it over.
- **What stands in a 3D scene or is pinned by its corners lies flat in 0.2.0-alpha.2, and separated sound is heard as it
  was recorded.** The project opens and nothing is said. The settings stay in the file for the newer Splice.
- **Titles, pictures and masks that follow a track stand still in 0.2.0-alpha.2**, which leaves the setting in the file.
  Meanwhile, use "Make keyframes" before you hand the project over.
- From 0.2.0-alpha.3 on, a project that Splice cannot read because a newer one made it says so, with both versions.

### Going back from 0.2.0-alpha.5 to 0.2.0-alpha.3 or older

- **Phone films and photos lie on their side or upside down in 0.2.0-alpha.3**, and what was placed or drawn on them, also what hides a
  part of the picture, sits somewhere else. The project opens and nothing is said. Meanwhile, hand over a rendered movie
  instead. A project saved there is marked again when 0.2.0-alpha.5 opens it.
- **Depth and magic masks have to be worked out again there**, and the clicks of a magic mask on such a film are in the
  wrong places.
- **0.2.0-alpha.3 saves over what a window of 0.2.0-alpha.5 has saved**, without asking. The other way round it asks.
- **Exports waiting in the render queue of 0.2.0-alpha.5 are not made there.** They stay for the newer Splice.
- **A project opened from Resolve with its grades and titles, saved to a Resolve library from there**, keeps Resolve's
  originals, but later pieces of a cut clip have no grade, and a trimmed Fusion title keeps its old length. The report
  names both as not written. Meanwhile, save it to the library from 0.2.0-alpha.5.

### In 0.2.0-alpha.5 (some in older ones too)

- **Two windows that save the same project in the same instant can still replace each other's work**: Splice looks at the
  file right before it replaces it, but those are two steps. Meanwhile, keep a project open in one window.
- **Grades and mixer settings from Resolve are close, not exact**, and have not been compared with Resolve on the same
  picture. Meanwhile, finish the grade in Resolve: a save to a Resolve library keeps the original
  ([what comes in](interchange.md#color-page-fairlight-and-fusion)).
- **The copies of a grade and a Fusion composition that cut and copied clips get have not been opened in Resolve yet.**
  Meanwhile, look at each piece there, and at the timing of a composition that moves.
- **A save to a Resolve library can be refused after you cut a clip that has a transition**: the check before the save finds
  another number of transitions than was meant. Nothing is written. Meanwhile, make that cut in Resolve. (Older
  versions do the same.)
- **Depth drifts in long shots, and the magic mask can go over to the wrong thing** without knowing it. Meanwhile, watch the
  whole shot, and keyframe **Far** or click again where it goes wrong ([Effects](effects.md#depth-masks-native-application)).
- **The 3D camera can take something large that moves by itself for the scene.** Meanwhile, look at the last frame, and put
  a mask over what moves or type the focal length in.
- **A blurred background can still be read near the outline**: it is a look, not a way to hide something. Meanwhile, use a
  mosaic, **Hide background** or a drawn window.
- **`splice export` does not see the analyses kept by the window**: it refuses clips with a
  magic or depth mask made there, also with `--lost-agreed`, and needs `--separated DIR` for separated sound. Where a title or
  a corner pin lost its place it only prints a notice. Meanwhile, export from the editor.
- **Camera RAW stored on its side is shown on its side,** and so is a stream that says so only inside its picture data. Meanwhile, turn and scale the clip. (Phone films and photos stand upright.)

- **DPX pictures say their timecode and frame rate; PNG, TIFF and OpenEXR have no place for either**, so exports in those
  say none. Drop-frame timecode is written with its right numbers, but a DPX cannot say that it is drop-frame: where the other
  program asks, choose it there. Above 100 frames a second DPX pictures have no timecode.
- **The multicam viewer shows its angles as they were recorded**, also those of a clip that hides a part of
  its picture, and so do the bins and the source monitor. The program monitor and the export hide it.
- **Under an adjustment clip that hides or blurs, very fine writing can show a coarse pattern on a small
  monitor.** The writing cannot be read in it, and the export does not have it. Meanwhile, make the monitor
  larger to judge the picture, or put the correction on the clip itself.
- **Speech to text gets words wrong, and misses hesitations.** Of a fluent English speaker 92 % of the words were
  right in a small test and 13 of 20 “um”s were found; of a halting one 74 % and 39 of 102. Other languages, music
  under speech and people talking at once have not been measured ([Transcripts](transcripts.md)). Meanwhile, read the
  text, correct what matters, and listen to the cuts.
- **Text says nothing of who speaks.** Two people on one track are one text.
- **Cuts by words next to a title, a logo or another clip's picture take no quiet with them**, only the word:
  Splice cannot know whether what is shown there may be shortened. Meanwhile, trim the pause by hand.
- **Extract refuses where a clip that it cuts or moves is linked to one on a track that stays** (locked, or with its
  sync lock off), since it would pull the two apart. It says which track. (0.2.0-alpha.2 also cut the tracks without
  sync lock.) Meanwhile, turn that sync lock on, unlock the track, or unlink the clips.
- **Sequence markers stay where they are at Extract and at cuts by words**: those after the cut no longer point at
  the same picture. Meanwhile, move the ones that matter. Markers on clips go along.
- **Blackmagic RAW has been tried with one camera's clips only**: a Blackmagic Cinema Camera 6K, on one Windows
  computer, with the library DaVinci Resolve installs. Other cameras and Linux have only seen a stand-in written for
  the tests. If a clip has no picture, words over the monitor say why. `splice raw check CLIP.braw --report report.txt`
  tries your library and one clip and writes a report without paths or serial numbers, which helps if you open
  an issue. Meanwhile, if it does not work, render the clip to ProRes in DaVinci Resolve.
- **Blackmagic RAW larger than 16384 pixels a side** (the 17K cameras) is refused with words, and all of it is
  decoded on the processor: choose a lower quality for the monitor if 6K or 8K does not play smoothly.
- **RAW settings have not been compared with DaVinci Resolve's.** On real Blackmagic RAW clips every one of them is
  taken and changes the picture; whether by the same amount as in Resolve, nobody has checked. For CinemaDNG and
  ProRes RAW they have only been tried with synthetic files. If a value does the wrong thing, "Back to the camera's"
  undoes it; meanwhile use the grade.
- **Changing one RAW value can shift the whole picture** where the file does not record the others, or was
  filmed at another ISO than 800 (CinemaDNG and ProRes RAW). The section names both; set the values you want.
- **A proxy made by a camera can look different from the export.** Nobody but the camera knows how it was
  developed; those of a Blackmagic Cinema Camera 6K come close, others have not been tried. Check colours with
  proxies off, or let Splice make the proxy: that one has the export's colours.
- **The first playback after installing can drop frames.** Seen once, on one Windows computer: 11 frames of a
  plain 1080p clip, and none the next two times Splice was opened. The cause is not known. Exports on that
  computer had every frame. If the first playback is uneven, close Splice and open it again.

### In all of them

- **HEVC on Windows needs graphics hardware that encodes it**, or your own FFmpeg: Windows has no
  software HEVC encoder. 10-bit HEVC does not work through Media Foundation at all.
- **Stabilisation can go wrong** on plain or lamp-lit walls with someone walking past (tripod mode can
  give black frames), on long pans, and on still shots under changing light. Check stabilised
  clips before you export them.
- **`splice export` refuses a clip that was stabilised in the window** when its analysis is not beside the project.
  Meanwhile, export it from the editor. A program that has a clip stabilised over `splice mcp` must stay connected
  until it is analysed.
- **Splice does not recover when the graphics device is lost**, for instance when the driver is updated or restarts
  while Splice is open: pictures fail until Splice is started again. Meanwhile, save, quit and reopen the project.
- **An upgrade on Windows that fails after the old version was removed leaves Splice uninstalled.** Projects and
  settings stay. Run the installer again.
- **Sound may glitch** briefly after the sound device stalls or changes, and may be silent for a
  moment after some seeks.

## The reference application

Problems found and confirmed but not fixed in the Electron and Python application, which is frozen.
Each says what happens, how to see it, and what to do meanwhile.

### Ripple trim of a clip's In point leaves sync-locked clips that start under it

**What happens.** A ripple trim of clip B's In point (trim mode's ripple-in, or Q) moves the clips on other sync-locked tracks that start at or after B's
*old end*, but not those that start under B. A sound or title clip that starts part-way through B
on another sync-locked track keeps its place, so it slips out of sync with B's picture by the
trimmed amount; the clips after B's end stay in sync.

**To see it.** V1: A (0–4 s) and B (4–8 s). A2, sync lock on: a music clip from 6 s. Ripple-trim
B's In point 10 frames later: B's picture after the trim is 10 frames earlier on the timeline,
the music clip still starts at 6 s.

**Why it is not fixed here.** Which clips should move, and what happens to a clip that starts
inside the trimmed-away frames (move it before the cut onto the previous clip's space, trim its
head, or refuse the edit), is a rule to settle for every ripple edit together (ripple trim in and
out, ripple delete, trim mode), not one case. The native rewrite settles it once in the edit
model.

**Meanwhile.** After the trim, move that clip by the trimmed amount (Alt+← / Alt+→ nudge it a
frame at a time).

### A nest's preview inside another nest can show one frame early at 23.976

**What happens.** With a nest inside a nest at 23.976 fps, stepping into the outer nest (one level
deep), the program monitor can show the inner nest's frame one frame early (frame 60 where the
playhead is on frame 61). The playhead, timecode and match frame are right: only the inner nest's
cached *preview render* is shown one frame early in that monitor. At the top level, and at 29.97
fps drop-frame, the frame was right in the same test.

**To see it.** A frame-numbered 23.976 clip, nested twice (Nest → Nest); open the outer nest and
step through it frame by frame, comparing the monitor's frame number with the playhead.

**Why it is not fixed here.** It lies in how the inner preview's frame times are rounded against
the outer preview's 23.976 frame grid; the native rewrite renders nests from the edit model
rather than from cached preview files.

**Meanwhile.** Step into the inner nest to check a frame exactly.
