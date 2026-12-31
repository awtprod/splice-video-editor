## New since Splice 0.2.0-alpha.3

- **A save no longer replaces what another window has saved.** When the project's file was changed by another Splice window, or another program, since you opened it, Splice asks: save under another name, replace it, or cancel. Opening a project that another window has open mostly says so. Recovered work asks too.
- **A title can be dragged to begin earlier**, by its left edge or by the cut before it, as a still can.
- **A typed number is one step to undo**, not one for each digit.
- **Escape closes the small window in front** (Models, Proxies, sound, speech, the voice-over recorder) and keeps your selection. It never stops a recording.
- What the status line said is taken back when the assistant has put it right.
- **Phone films and photos stand upright.** Splice now turns a film or photo the way its file says, in the monitors, the bins and timeline pictures, masks, tracking, stabilising, proxies and exports. Before, they lay on their side.
- **Projects you already have:** a clip that lay on its side stands now, so what you placed or drew on it (position, size, masks, blurs, crop, tracks) may sit somewhere else. Splice marks each such clip on the timeline and asks before an export, also for exports left in the render queue. When you have looked at one, right-click it and choose "Right as it stands". A sequence keeps its size. An export whose file was not there when you added it asks once the file is back. `splice export` refuses until you add `--lost-agreed`, and `splice render-frame` warns.
- If you had turned such a clip by hand, set its rotation back to 0.
- Stabilising and the 3D camera of such a clip have to be worked out again, and every depth mask and magic mask made with alpha.3, of any clip. The clicks of a magic mask still count: they go along with the picture.
- A camera's own proxy that stands upright is not shown for camera RAW, which Splice shows as it lies in its file.
- Timelines written for Premiere and Final Cut give such a film or photo the size it stands in, so its scale is right there.
- Not yet: camera RAW that is stored on its side (ProRes RAW, BRAW), and streams that say it only inside the picture data (some recorded streams; phones' own files are fine). Both show as before.
- **Several people and AI agents can work in one project at the same time.** Window, **Work together…** shares the open project; other windows, other computers and programs such as Claude Code join it, and everybody sees a change as soon as it is made. Each has a playhead, a selection and an undo of their own. Agents say which clips or stretch they take on, and leave each other's alone. Nothing can be reached from outside your computer unless you tick **People on other computers may join**. [How it works](https://github.com/awtprod/splice-video-editor/blob/main/docs/working-together.md)
