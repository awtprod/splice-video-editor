## New since Splice 0.2.0-alpha.1

Still an **alpha**: work on copies of Premiere and Resolve projects, and keep copies of what matters.

### New

- **Editing**: copy, cut, paste, paste insert and duplicate, also between projects; paste attributes; right-click
  menus; freeze frames, reverse and replace; dissolves, dips and a wipe you can drag and retime; sequence settings
  you can change later; files and folders dropped from the file manager.
- **Titles and captions**: any typeface on the computer; outline, shadow and box; titles that move, scale and fade
  like any clip; credit rolls and crawls, also from a text file or a spreadsheet; saved looks with fields to fill
  in; captions burned into an export.
- **Colour**: input colour for camera log, HLG and PQ footage; up to 8 secondary corrections a clip, on a colour
  range, a window or both; tracking for windows and masks; hide a face or a number plate by a blur or a mosaic.
- **Picture**: blur, sharpening and film grain; noise reduction set by measuring the clip.
- **Blackmagic cameras' ProRes films in Film Gen 5** are recognised when you import them, and turned into the
  sequence's colours.
- **Playback**: full, half, quarter or automatic resolution; a full-screen picture; proxies made in the
  background.
- **Sound**: fades by handle; boost, de-noise, gate, EQ and compressor on clips and tracks; volume and pan
  automation; loudness and true peak while you listen.
- **Delivery**: a render queue that works while you edit; presets; quality or bit rate with the size to expect;
  H.264 without a graphics card, by Windows' own encoder or an FFmpeg you installed.
- **Exports** draw, fetch and encode pictures at the same time, which is faster, most of all in 4K on a graphics card.
- **Camera RAW**: Blackmagic RAW with the library you have from DaVinci Resolve or the Blackmagic RAW installer; ISO,
  exposure, white balance, colour space and gamma of a clip; proxies, cameras' own proxies and thumbnails. **Tried with
  real clips of one camera only**, a Blackmagic Cinema Camera 6K on Windows. Please tell us what happens with yours.
- **Long camera files** (H.264 and HEVC in MOV or MP4) open at once the first time, too; before, all of the file was
  read, minutes for a recording of 100 GB. Sound beside large pictures is read without them. A clip's
  sound starts sooner, too: no picture is decoded for it.

### What looks or works differently in your projects

- **Titles in DM Sans are a little narrower**: the typeface is kerned now. A transform or grade that a title already
  had in the file is now applied.
- **A graded title is refused in an HDR master**, with its name. Take the grade off, or deliver SDR.
- **A camera RAW clip imported now is turned from its log into the sequence's colours.** Clips of older projects
  stay as they were.
- **Controls change only what you drag**, and looking at a value no longer changes it. Number fields take commas and
  units.
- **An export stops and names the clip if an original is missing.** It never uses a proxy in its place.
- **Every media file is indexed once more** the first time you open it.
- **"preparing the picture…"** can stand over the monitor for a moment while the graphics card gets ready. It is there
  so that a part you have hidden is never shown uncovered.
- **Save As** keeps your undo steps, and writes portable paths on Windows.
- **Seeking in H.264 with B-frames inside AVI or MXF** takes about two to three times as long as before, and now
  arrives at the right picture.
- **FFmpeg's own messages are off.** Set `SPLICE_FFMPEG_LOG` to see them.

### Fixed

- `splice export` wrote a silent sound track.
- A Premiere project saved back on Windows named added movies by paths beginning with `\\?\`.
- Clip markers could be on the wrong frame in FCPXML, Final Cut Pro 7 XML, OTIO and EDL files.
- A fade, or keyframes for size, rotation, opacity or volume, that you took off a clip stayed in the Premiere project
  you saved back to.
- Saving back to Premiere was refused once you had added a movie from this computer.
- A project opened from a `.drp` could not be saved to a Resolve library. New clips from a Linux or macOS folder were
  given a wrong path there.
- Text you were still typing could be lost.
- Play could hold the picture for as long as the sound of a very large file took to begin.
- Joined DVD files, raw MPEG-2, cut-off MXF and other rarer files show the right picture.

### If you go back to 0.2.0-alpha.1

It opens projects saved by this version and leaves out what it does not know, without a word. **A face or a number
plate you hid is visible there**, in the monitor and in exports. Hand over a rendered movie instead.

### Known limits

- **Noise reduction while playing** works within the frame only, up to 1920 × 1200, and not without a graphics card.
  The paused picture is the exported one, which also uses the frames next to it.
- **Blackmagic RAW** is decoded on the processor: 6K at full size does not play in real time. Files larger than 16384
  pixels a side are refused.
- **Tracking** loses quick movement after a few frames and says so. Check a cover that follows a face to its last
  frame.
- **Exports waiting in the queue** are dropped, after a warning, when you quit.
- The rest is in [known issues](https://github.com/awtprod/splice-video-editor/blob/dev/docs/known-issues.md).
