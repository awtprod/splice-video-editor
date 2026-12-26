# Camera RAW

> **This page describes the [reference application](../README.md#the-reference-application), except for the next three sections.** The native editor develops CinemaDNG and ProRes RAW itself, and finds the other makers' decoders in the same places.

## Blackmagic RAW in the native editor (after alpha.1)

**You need Blackmagic's own library, once.** Install Blackmagic RAW, free from [blackmagicdesign.com/support](https://www.blackmagicdesign.com/support/), or DaVinci Resolve. Splice finds it by itself; there is nothing to set. If there are several, it uses the newest that works: the one with the latest interface, then the highest version number, or the latest file date where one of them does not tell its version. **File > RAW decoders…** and `splice raw decoders` say whether it was found, where, and which version. Splice contains nothing of Blackmagic's.

> **Tried with real clips of one camera.** On one Windows 11 computer, with the library 6.0 that DaVinci Resolve installs, clips of a Blackmagic Cinema Camera 6K (1920 × 1080, 4096 × 2160 and 6048 × 3200) opened, played and exported, and every setting was taken. Other cameras, other releases of the library and Linux have only been tested with a stand-in library written for the tests. To try your own computer and one clip in one go, run `splice raw check CLIP.braw --report report.txt`. The report has no paths, names, timecodes or serial numbers in it, so you can attach it to an issue.

**What happens.** Import a `.braw` like any other file; its sound and length are there even without the library. Splice starts a small program of its own (`splice-braw`) for each open clip, which loads the library and develops frames at the quality of the program monitor, and at full size for the export. If the library crashes or hangs, only that program ends: Splice starts another, and if that does not help the monitor says why in words, and an export stops with the reason. It never exports a wrong frame.

**A clip that cannot be read yet.** You can import a clip while it is still being copied, or before the library is there, and put it on the timeline. While such a clip is in the project, Splice looks at its file and at the library every two seconds. When one of them has changed and then stays as it is, Splice reads the clip again: its length, rate and size come into the bin, and the monitors show it. You need not import it again or restart. The clips already on the timeline keep the length you gave them. A clip that keeps changing is opened three times in five seconds at most, and once more when it has been left alone for a second; until then the monitor shows it as it was and says so.

**A library that hangs.** If one of several libraries does not answer, Splice uses one that works after two seconds. It leaves the other alone for ten minutes. Alone, a library has 30 seconds to load.

**Frames the camera dropped.** If the library says that the camera dropped a frame while it recorded, Splice shows the frame before it (at the start of a clip, the next one), in the monitor and in the export, so picture and sound stay together. The monitor says so, and the export's report names the frames, counted from 0 at the start of the file. This is the only case in which one frame stands for another: any other failure stops the export.

**Colour: leave it alone and it looks right.** Without settings of its own, a clip is developed as *Blackmagic Film Gen 5* in *Blackmagic Wide Gamut Gen 5*, and Splice turns that into the timeline's colours. The combinations:

| You want | Colour space and gamma of the clip | Input colour | Input LUT |
|---|---|---|---|
| The normal picture (default) | not set | not set | none |
| Your own LUT made for Blackmagic Film Gen 5 | not set | not set | your LUT; it gets the log picture |
| The library's own finished picture | for example `Rec.709` and `Rec.709` | not set | none |

A project whose clips have RAW settings (made in the reference application) keeps them: ISO, exposure, Kelvin, tint, colour space, gamma and highlight recovery, or the camera's own values where the clip says *Camera Metadata*. A `.sidecar` beside the clip is applied by the library itself and counts as the camera's values. What the library refuses is named: "… can't apply … — exported with camera values".

**Your own choice still wins.** A path set in **File > RAW decoders…**, `SPLICE_BRAW_SDK` or `SPLICE_RAW_DECODERS`, and a `braw-decode` on your `PATH` are used before the installed library, in this order. The path can name a program that speaks [the contract below](#the-splice-raw-decoder-contract), or Blackmagic's library (`BlackmagicRawAPI.dll`, `libBlackmagicRawAPI.so`) or its folder. If what you named does not work, Splice says so and does not quietly take another. If it is not there any more, the window says that, too, and Splice looks by itself. It never looks for the library in the current folder or beside the footage.

**Limits.** Library releases 3.0 to 6.0 are known; older ones are refused with the advice to install the current one. What counts is the interface a library names, not its version, which some releases do not tell ("version unknown"). A library with an interface Splice does not know, or one that turns out to answer in another way than that interface does, is refused in words, because calling it wrongly could crash. Decoding uses the processor, not the graphics card. Pictures more than 16384 pixels wide or high (the 17K cameras) are refused. RAW clips cannot be stabilised. If one does not play smoothly, choose a lower quality for the monitor, or [make a proxy](#raw-proxies-and-thumbnails-in-the-native-editor-after-alpha1). Anamorphic clips are shown as they were recorded, not widened. Clips that play share 384 MB for the pictures they ask for ahead. That is no limit for all of them together: each clip always gets the picture it shows and the next one, 170 MB each at 6K in full size, so nine such clips can take 3 GB (by calculation). Nine 6K clips at half size, with the stand-in library, held 607 MB of pictures at most, and all of Splice took 1.7 GB. Two seconds after you stop, none are held. Windows and Linux only.

## RAW settings in the native editor (after alpha.1)

> **Tried with real Blackmagic RAW clips only**, of one camera: each setting is taken and changes the picture. Nobody has compared the result with DaVinci Resolve's. For the other formats these controls were tested with synthetic CinemaDNG files and mock decoders; for ProRes RAW only the rules were tested, not a picture.

Select a RAW clip. **Camera RAW** is at the top of the **Inspector** (folded) and of the **Colour** page. It says what develops the clip and which camera filmed it, where the file names one.

- **Camera's own** or **This clip's.** With the camera's own look, ISO, exposure, white balance and tint are the camera's. Change one of them and the look becomes this clip's; its other values begin as what the file recorded. **Back to the camera's** takes everything back, a double click on a slider one value. Looking at a clip changes nothing, also where its file has more decimals than the section shows.
- **Drag or type.** The monitor follows a slider while you drag it; letting go is one undo step. A click on a slider's rail goes there (one undo step, also if you undo, save or quit at once); the arrow keys go to the next round value. A number may have its unit or a comma (`3200K`, `1,5`); what is no number is said and changes nothing, and Escape leaves the value as it was. Several selected RAW clips change together, and only in what you changed; a star marks a value that is not the same in all of them. **Paste attributes** has a row for RAW settings.
- **What a decoder cannot do is off**, with the reason. REDline takes no highlight recovery, ARRI's `art-cmd` no exposure and only certain pairs of colour space and gamma, LibRaw no white balance, and ProRes RAW comes without its camera's colour matrix, so it has no choice of colour space and its white balance is relative (5600 K changes nothing). Blackmagic's library only says with a picture whether it took a value: then the value is marked, and you can choose another.
- **Nothing reads the format:** the section says so and leads to **RAW decoders…**. What you set is kept. A decoder installed or set meanwhile is found by itself.
- **Pick a neutral** (CinemaDNG only): click something grey or white on the program monitor, and the white balance and tint that make it so are set. For the other formats only the decoder knows how the camera sees colour, so there is no picker.
- **A locked track:** the section is off and says which track to unlock.
- **A file replaced by another** is noticed within some five seconds; of a CinemaDNG sequence, the first frame is looked at.
- **Quality** is the monitor's. Exports always develop the whole picture.
- RAW settings cannot have keyframes: they are of the whole clip. Use the grade for a change over time.

**Colour.** What you choose under **Colour space** and **Gamma** comes out right: Splice turns it into the sequence's colours before the grade, on the monitor and in the export alike. The switch **Turn into the sequence's colours** is for those who want the log picture itself, for a LUT or a transform of their own. A clip with an input LUT gets the log picture without being asked.

| The clip | What you see |
|---|---|
| Imported into the native editor, any format | Its colour space and gamma turned into the sequence's colours |
| From a project made before, Blackmagic Film Gen 5 through the library | The same |
| From a project made before, any other log | As before: the flat log picture, until you turn the switch on |

In an HDR sequence every colour space and gamma gives greys the same light, and *Linear* gives colours the light the logs do; strong colours differ a little with the *Rec.709* gamma. *BMD Extended Video* is a finished look and is left as it is. In an SDR sequence the brightest parts of a camera's log are rolled off softly, as with an input colour. *ARRI LogC3* is read as at EI 800.

**Things to know.**

- *Estimated* values are not in the file. Once you change any value, all of them are used, so the picture can shift: for a CinemaDNG file that records no colour temperature, from the camera's own white balance to 5600 K. The section says so right under the two buttons, and which values these are.
- The camera's own look of a CinemaDNG or ProRes RAW clip is developed as ISO 800 whatever ISO was recorded (the reference application does the same). A clip filmed at ISO 3200 gets two stops brighter once you change a value; the section says so, and by how much.
- **A proxy** is only shown for the settings it was made with; see the next section. Exports use the original.

## RAW proxies and thumbnails in the native editor (after alpha.1)

> **Tried with clips and proxies of one real camera**, a Blackmagic Cinema Camera 6K. The other formats were tested with synthetic CinemaDNG files and mock decoders.

**Proxies.** Right-click clips in a bin, or the bin itself, then **Create proxies**; or let **Window > Proxies** make them on import. They are made as for other clips: half or quarter size, one at a time, while nothing plays or exports, with pause, cancel and try again, and after a restart Splice goes on where it was. **Proxies** at the program monitor shows them, **Originals** the original files. Exports always develop the original. (One exception: a project of the reference app to which a proxy was attached there still exports that proxy where nothing develops the clip, as that app does.)

**A proxy belongs to the RAW settings it was made with.** So what you see on a proxy is what you export, within the small differences a compressed copy has: on our test pictures at most 1.4 of the screen's 255 steps, and 2.6 in one strong colour of an ARRI LogC3 clip. A grade that lifts the picture lifts these, too. Black stays black.

| You do this | The monitor shows |
|---|---|
| Make a proxy, change nothing | The proxy |
| Change ISO, exposure, white balance, tint, highlight recovery, colour space or gamma | The original again. The **Camera RAW** section says so and has the button **Make a proxy** for the new settings. Going back to the earlier settings brings back their proxy |
| Change the monitor's quality, the input colour, the input LUT, the grade or **Turn into the sequence's colours** | The proxy. These are applied to it as to the original |
| Remove the original, or the program that develops it | The proxy. If there is only one with other settings, that one, and it is said |

If clips of one file have different settings, **Create proxies** makes one for each of the four most used; **Make a proxy** makes the one the selected clip needs. Proxies with settings no clip has any more stay on disk, so that going back to them costs nothing; **Clear…** deletes all proxies. If the file changes while its proxy is made, the list says so and nothing is kept. Two kinds of clip have no proxy, and the list says why: one that nothing here can develop, and one with the gamma *Linear*, whose dark parts would show steps.

**A proxy your camera made.** If a film with the clip's name (`.mp4`, `.mov` or `.mxf`) lies beside the RAW file or in a folder `Proxy` there, Splice offers it: **Attach** in **Window > Proxies** for all of them, or **Attach the camera's proxy** in the clip's menu. **Attach a proxy…** takes any other film. It must have as many pictures as the clip (one more or less is allowed), the same rate and the same shape; if not, Splice says what does not fit. A Blackmagic camera's own proxy of a `.braw` is shown as the clip is. It is always 1920 × 1080, with black above and below a wider picture: the file says so, and Splice takes the black off. It is in the camera's log: Splice turns it into the sequence's colours as it does the clip (where the file names colour science generation 5; an older one is shown as it is). And it may go on for some seconds after the clip's end, if both begin at the same timecode. It shows the camera's own look, so it is only used for clips whose RAW settings you have not changed, and it may look a little different from the export. **Detach the proxy** undoes it; the film stays where it is.

Cards repeat their file names, so Splice does not go by names. It remembers what the clip and the film are (their length and pieces from the start, the middle and the end), and shows the film only while both are the same files:

| You … | What happens |
|---|---|
| Move the card's folder with its `Proxy` folder and relink, or move the whole project, also to another computer | The proxy stays attached |
| Relink the clip to another card's file, or put another card in the same place | The proxy is not shown any more. The **Camera RAW** section and the program monitor say so, and the section offers the film the camera made beside the new file |
| Replace the film, or attach it while the original is away and bring that back | It is not shown until you press **Attach** in the section; length, rate and shape are checked again |
| Move or delete the film | The section says that it is not where it was, and offers what lies beside the clip |

What this cannot notice: a file changed only between those pieces, its length unchanged. Without the original, Splice trusts the name the project has for it. A change on disk is noticed within a few seconds.

**Thumbnails.** RAW clips have them in the bins and on the timeline, with the clip's own settings. They are made one after another while nothing plays or exports, and kept on disk (256 MB at most), so a project opened again has them at once. A clip that could not be read and comes back (its file, or its decoder) gets its thumbnail then, and its proxy if you have them made on import.

**Time and space.** Measured with synthetic CinemaDNG of 6144 × 3456 at 24 pictures a second, on the shared 20-thread test computer without a graphics card. Making a proxy of one minute took 3.4 minutes at half size and 2.5 to 2.9 at quarter size. The files were 81 to 95 MB and 21 to 23 MB a minute, but these pictures were simple: ProRes aims at up to about 700 MB and 170 MB a minute at these sizes, so plan for that. Formats with a decoder of their own maker take as long as that decoder does.

**Why ten bits.** A proxy is ProRes 422 Proxy, never 8-bit H.264. A clip developed into a camera's log curve is turned into the sequence's colours afterwards, and that pulls its steps apart. With Blackmagic Film Gen 5, one step of an 8-bit proxy became 2.7 of the screen's 255 steps at middle grey and 5 two stops above it: bands in a sky. With 10 bits it is 0.7 and 1.2.

## In the reference application

Splice imports camera RAW as RAW: the clip keeps its original file, its real metadata and its own decode settings, and export develops the original at full resolution. What you can do depends on the format:

- **Built in (no install):** CinemaDNG and Apple ProRes RAW.
- **Other cinema RAW:** imports with its sound, timecode and reel without any install. To see and export its picture you need the vendor's decoder (or a bridge program), or you attach a proxy.

> **How much of this has been tested with real camera files?** Not much yet. The built-in CinemaDNG developer was tested with synthetic DNG files. The ProRes RAW path was tested on a Bayer stand-in, because no ProRes RAW sample was available. The vendor decoders (`REDline`, `art-cmd`, `dcraw_emu`, `braw-decode`) were **not run**: their support was tested against mock decoders and against header fixtures laid out as FFmpeg and LibRaw read them. No real `.r3d`, `.ari` or camera `.dng` file has been run through Splice. Treat vendor RAW support as unproven until you have tried your own footage. (The native editor has played real `.braw` clips of one camera: [see above](#blackmagic-raw-in-the-native-editor-after-alpha1).)

## What each format gets

| Format | Without a decoder | Picture | How it was verified |
|---|---|---|---|
| CinemaDNG, uncompressed 8–16-bit | — | Built in (`raw_bayer.py`) | Synthetic 12- and 16-bit sequences: exposure, ISO, white balance and tint direction, highlight recovery, frame accuracy, sidecar WAV, preview against export |
| CinemaDNG, lossless JPEG | — | FFmpeg's TIFF decoder, then the built-in colour pipeline | Synthetic frames through the FFmpeg path. **No real lossless-JPEG DNG** was run (FFmpeg cannot write one) |
| Apple ProRes RAW | Metadata through ffprobe | FFmpeg 8 or later (`prores_raw` decoder) | Pipeline checked on a Bayer stand-in. **No real ProRes RAW sample.** FFmpeg does not expose the camera colour matrix, so primaries stay camera-native |
| Blackmagic RAW `.braw` | Size, frame rate, duration, timecode, reel, camera, sound, `.sidecar` look | `braw-decode` or a contract bridge | Mock decoder only |
| RED `.r3d` | Size, frame rate, frame count, `.RMD` look, timecode and reel | `REDline` (through TIFF) or a contract bridge | Header fixtures only; REDline not run |
| ARRIRAW `.ari` / `.arx` | Size, camera model, frame count for sequences | `art-cmd` or a contract bridge | Header fixtures only; art-cmd not run |
| Canon Cinema RAW Light `.crm`, Nikon N-RAW `.nev` | QuickTime metadata and sound | Contract bridge | Synthetic containers |
| Sony X-OCN, ARRIRAW in MXF | ffprobe metadata | Contract bridge | Detection only. XDCAM and DNxHD MXF are verified to stay ordinary media |
| Still RAW (`.cr2` `.cr3` `.nef` `.arw` `.raf` `.orf` `.rw2`), other compressed DNG | Refused with guidance | LibRaw `dcraw_emu` | Adapter only; dcraw_emu not installed on the test machine |

## Importing

- Link CinemaDNG sequences with **File → Link media in place…**. A sequence (`A001_000001.dng`, …) is listed once, by its first frame, and plays as one clip with its frame rate, timecode and sidecar WAV. A browser upload through **Import media** copies one frame only.
- Other RAW files import through **Link media in place…** or **Import media** like any other media.
- Linking reads metadata only; nothing is decoded then. The clip is in the bin and editable at once, and its proxy is decoded by the background proxy queue like any other proxy ([Editing](editing.md)): in parallel and at low priority, with its progress on the media card, **×** to cancel, **↻** to retry, and it resumes after a restart. Until it is ready every monitor shows its waiting picture.
- If a RAW clip has no decoder, it plays a slate with its real sound, and the Inspector offers **Configure RAW Decoders…** and **Attach Proxy…**.

## Metadata Splice could not read: "estimated"

Splice never invents metadata silently. If a file does not record a value Splice needs (timecode, frame rate, duration, frame size, ISO, white balance, tint or camera model), Splice uses a placeholder and:

- the Inspector says **"Not in the file: …"** and marks the placeholder controls **estimated**;
- the turnover report and the Resolve report list the placeholders.

## The Camera RAW Inspector

Shown automatically for RAW clips, in the Edit and Color workspaces:

- Format and decoder badges.
- **Decode using** Camera Metadata or Clip.
- ISO, Exposure (−4 to +4), White Balance (2000–15000 K), Tint (−100 to +100), Color space and Gamma (choices depend on the format), Highlight recovery.
- **Preview debayer:** Full, Half or Quarter. This affects the preview only.
- **Reset to Camera Metadata.**

Every change is an ordinary clip edit: undoable, and saved with the project. A change queues a proxy with the new settings (the Inspector shows its progress, and **Proxies** lists it); until it is ready the clip shows its previous picture. Changing the settings again cancels the proxy that is not needed any more, unless another clip uses those settings. When a decoder cannot apply a setting, that control is turned off for the clip, and an export lists the settings it could not apply (for example "art-cmd can't apply exposure, gamma, highlight recovery — exported with camera values"). `art-cmd`'s exposure and highlight controls and `dcraw_emu`'s Kelvin and tint are not documented by their vendors, so Splice turns those off rather than guess.

## Export

Before grading, LUTs and delivery, each enabled RAW clip is developed from the original at full resolution in 16-bit RGB with its own settings, into a lossless intermediate. Only the frames the cut uses (plus transition handles) are developed. Cancelling stops every decoder process.

If you attached a proxy, export uses the proxy's picture. The original RAW path is still what interchange and Resolve receive.

RAW clips can be multicam angles, can sit inside nested sequences, and can be subclipped.

## Speed

The built-in CinemaDNG developer is pure Python. On the build machine it took about 0.6 s per 1080p frame at half debayer and 2.4 s at full. Long 4K rolls take a long time to proxy and export.

## Setting up vendor decoders

Splice ships no vendor code. Install the vendor's free tool yourself and point Splice at it in **File → RAW Decoders…**, or with an environment variable:

| Decoder | Environment variable | What Splice looks for |
|---|---|---|
| Blackmagic RAW | `SPLICE_BRAW_SDK` | `braw-decode`, or another program that speaks the contract below. The Blackmagic RAW SDK library on its own is reported but not used: Splice needs a command-line program. |
| RED R3D | `SPLICE_REDLINE` | `REDline`, which comes with REDCINE-X PRO |
| ARRIRAW | `SPLICE_ARRI_CMD` | `art-cmd`, which comes with ARRI Reference Tool |
| Still RAW and compressed DNG | `SPLICE_LIBRAW` | LibRaw's `dcraw_emu` (for example `apt install libraw-bin` or `brew install libraw`) |
| Canon Cinema RAW Light | `SPLICE_CRM_CMD` | A contract bridge. Canon publishes no command-line decoder. |
| Nikon N-RAW | `SPLICE_NRAW_CMD` | A contract bridge. Nikon publishes no command-line decoder. |
| Sony X-OCN | `SPLICE_XOCN_CMD` | A contract bridge. Sony's RAW Viewer is a desktop app. |

`SPLICE_RAW_DECODERS` can set several at once as a JSON object, keyed by decoder id (`braw`, `r3d`, `arriraw`, `libraw`, `canon_crm`, `nraw`, `xocn`), for example:

```sh
export SPLICE_RAW_DECODERS='{"r3d": "/usr/local/bin/REDline", "libraw": "/usr/bin/dcraw_emu"}'
```

Splice also searches `PATH` and the vendors' standard install folders. Paths saved in the dialog go to `raw-decoders.json` in Splice's data folder (`%LOCALAPPDATA%\Splice\raw-decoders.json` on Windows). A saved path must be absolute, must exist, must be executable, and must not contain shell metacharacters. Decoders are run with an argument list, never through a shell.

### The Splice RAW decoder contract

Splice drives `REDline`, `art-cmd` and `dcraw_emu` with their own options. Any other program can be used if it accepts:

```
DECODER --input FILE --pix-fmt rgb48le --width W --height H --start-frame N --frames N
        --decode-using camera|clip --iso ISO --exposure EV --kelvin K --tint T
        --colorspace NAME --gamma NAME --highlight-recovery 0|1
        --quality full|half|quarter|eighth --output -
```

and writes exactly `--frames` frames of W × H 16-bit little-endian RGB to standard output. The contract is documented at the top of [`raw_decode.py`](../raw_decode.py).

## Interchange

FCPXML, FCP 7 XML, EDL and OTIO keep the original RAW path, reel and timecode. Other applications decode the original with their own camera settings, so Splice's RAW overrides do not travel; they are listed in the turnover report and the Resolve report. A frame sequence is referenced by its first frame. Attached proxies are not written to Resolve.

## Known limits

- **Vendor decoders are untested, and so are real camera files** other than the `.braw` clips of one camera in the native editor.
- RAW clips cannot be stabilized yet: export a copy and stabilize that.
- The pure-Python CinemaDNG developer is slow.
- ProRes RAW primaries stay camera-native.
- A CinemaDNG sequence with missing frame numbers plays later frames early; the Inspector says how many are missing.
