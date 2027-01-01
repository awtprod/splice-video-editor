# The assistant

The native editor has a chat, **Assistant** (the column at the right, or Ctrl+J), where you say what you want done and it is done on your timeline: "cut the pauses out of the interview", "match the close shot to the wide one", "put a title over the first five seconds and fade out at the end".

Whatever you can do in the editor, you can ask for: from bringing the footage in to the finished file, or the handover to a colourist or a sound editor.

![The assistant beside the timeline: it added a title and a dissolve and warmed a shot, and one button takes all of it back](native/img/assistant.png)

It is optional. Splice comes with no model and no account: you choose who runs the model and use your own key. Until you send a message, the assistant sends nothing to anyone but a request for the service's list of models when you set it up.

## Setting it up

1. In the Assistant column choose a service:

   | Service | What it needs |
   |---|---|
   | Claude (Anthropic), OpenAI, Gemini (Google) | A key from their website; the panel links to the page. They bill you, not Splice |
   | Ollama (on this computer) | [Ollama](https://ollama.com) running, and a model that can use tools. Nothing leaves the computer. Give the model 64,000 tokens of context (`OLLAMA_CONTEXT_LENGTH=65536`): the description of what the editor can do takes about half of that |
   | Another service | The address of anything that speaks OpenAI's chat completions, such as LM Studio, llama.cpp's server or OpenRouter |

2. Paste the key. It is kept in the system's keychain (the Credential Manager on Windows, the Secret Service on Linux), never in Splice's settings or in a project. Without a keychain it is good until you quit. If the keychain does not answer within a few seconds, the panel says so: **Try again** asks once more, and an answer that comes late is taken. A key in `ANTHROPIC_API_KEY`, `OPENAI_API_KEY` or `GEMINI_API_KEY` is used where you have set one, for that service's own address only.
3. Pick a model. Larger ones do better with long requests.

**Hide** puts the column away for good if you do not want it: the assistant is then a tab beside the inspector. **Window > Workspace: with assistant** and **Workspace: classic** lay the panels out either way, and **Workspace: as it was before** takes that back. A layout you had before stays as it was.

## Working with it

- **You see each change before it is made.** Press **Apply**, **Apply all** for the rest of the request, or **Skip**. Untick **Ask before changes** to have them made at once. Moving the playhead, playing and selecting clips are no changes and are not asked about.
- **One request is one step for Undo**, however many edits it took: Ctrl+Z, or **Undo these changes** under the answer. If you edit something yourself while it works, your edit is a step of its own and splits the request's in two. Work inside a nested sequence is undone with the sequence around it once that is open again; the button says what it takes back.
- If you change the project while a question waits, **Apply** does not make the change that was shown: the assistant looks again and asks anew. If you open another project or sequence, or step out of a nested one, the rest of the request is dropped, also while it transcribes or a file is being made for it, since it was meant for what was open before. What that file came to is still said, and the chat stays with its project.
- It waits while a dialog is open, and leaves the dialog alone.
- **Some things are always asked about**, also when other changes are not: undoing anything but its own last request, bringing back what you took back, changing a shortcut or the default transition, making or taking off an export that is in the render queue from last time, and what decides what your next key or click does to the film (ripple mode, snapping, linked selection, the razor, a track's sync lock).
- **Stop** ends a request; what was already done stays, as that one step. A project that was being read is not opened any more, and a file that was being made is not written. What was transcribed until then is kept with the [transcripts](transcripts.md), and the chat says how much that is. If it was just being put in its place, Splice finishes that while you go on working: the chat says that it is being finished, and then what came of it.
- **Write on while it works.** What you send then waits above the field and goes off when the request is finished. After **Stop** or **New chat** it is in the field again.
- It knows where the playhead is and what is selected, so "this clip" and "here" work. Or right-click a clip, a gap or something in the bins and choose **Ask the assistant…**.
- Moments in its answers, like 0:12.5, are links: a click takes the playhead there.
- **It can do the editor's work:**
  - cut, move, trim, replace and nest clips, copy them and their settings, make subclips, speed, transitions (irises, a whip pan and a wipe by your own picture among them), titles and their looks, captions, markers, multicam with sync by sound, the sequence's size, rate and timecode;
  - grade, match shots, looks and `.cube` files, camera RAW settings, a clip's recorded colour space, the effects, stabilising, and tracking, so that a blur follows a face or a number plate, a title, a picture or a mask goes along with a thing in another clip, [depth masks](effects.md#depth-masks-native-application) ("make everything behind the speaker black and white"), and a magic mask, which it sets by looking at the picture, clicking and looking again; track the camera of a shot and stand titles, pictures and clips in its scene, or pin the corners of a picture to a screen, a sign or a road and have them follow it;
  - clean up sound, isolate a voice, separate music into voice, drums, bass and the rest, bring it to one loudness, lower music under speech, mix;
  - open, begin, save and recover projects, Premiere's, Resolve's and Final Cut's among them, save back into the Premiere project, make a Resolve project, and write FCPXML, AAF and the other forms for handing over;
  - every export the dialog offers, AV1 and folders of pictures among them, the render queue with what is left in it from last time, proxies;
  - the window and the preferences: panels, zoom, playback quality, shortcuts. Keeping your work less often, and laying the panels out anew, are always asked about.
- **To record your voice** it gets everything ready; the recording begins and ends with your yes. You can type while it runs.
- To judge its work it measures the picture (the scopes) and listens to the sound (loudness, silences).
- **It can work with what is said**: "take out the ums", "cut the sentence about the garden", "make captions from what is said". It has the sound transcribed on your computer (as **Transcribe** in the Text panel does), reads the text, and cuts words, hesitations, repeats and long pauses, puts quotes from several clips together, or writes captions. That needs a speech model, once: 148 to 574 MB from huggingface.co. It always asks before it fetches one, and says into which folder. Its answer says from when to when it cut, names every clip that is gone entirely, and lists what it left for you to judge. Speech to text makes mistakes, and with a halting speaker many (about a quarter of the words), and misses a third to six in ten of the hesitations: listen to the cuts. [Transcripts](transcripts.md)
- Some tools need a model that is not part of Splice. The assistant asks before it fetches one, each time, whatever you said about changes; **Window > Models…** shows them all.
- A few things stay yours: the voice-over's mono or stereo, tracking only between In and Out, which FFmpeg and RAW decoder the computer runs (a matter of safety), deleting all proxies at once or the parts of separated sound, throwing away another session's unsaved work, deleting transcripts, which hold what you corrected, and quitting. Beginning or opening another project asks about unsaved changes, as it does from the menu.

The line under the message field shows how much text has gone back and forth and, where the price is known, about what it cost.

## What is sent, and what is asked first

- **Sent with your messages:** what the assistant looks up to do the work: names of clips, files, tracks and markers, times, settings, the text of titles and captions, measurements.
- **Pictures only if you allow it.** **Attach frame** sends the frame at the playhead with your message. **May see pictures** lets the assistant look at frames by itself; it is off until you turn it on, for each service apart.
- **Sound and media files are never sent.** They are measured and transcribed on your computer.
- **What is said is sent as text when it is read.** Transcribing sends nothing. But when the assistant reads a transcript or looks for words in it, that text goes to the model's service like the rest, also of parts that are not in the cut. If what was said is not for that service, do not ask for cuts by words, or use a model on this computer.
- **Files are asked about by folder**, also when other changes are not. The question names every file and folder it writes, and whatever else you allow with it. After a yes to reading in a folder (importing, listing it) the assistant goes on reading there, and in the folders in it, without asking until the chat ends. New files are asked about each time, unless you press **Allow for this chat**: then it may write new ones in that folder, and only there. Pictures (PNG, TIFF, DPX, OpenEXR) go into a new folder, which is asked about each time by the name it gets. Where a yes would reach too far it is to that one folder, not to those in it, and a yes to listing it is none to the files: a whole drive or share, your home folder and what is around it, and the big folders in it (Documents, Downloads, Desktop, Videos, Movies, Pictures, Music). A folder reached through a link is asked about where it really is. Saving over the project's own file, into a Premiere project or into a Resolve library always asks. The assistant can only make files of the kind meant (`.srt` or `.vtt` for captions, `.csv` or `.txt` for markers, `.cube` for looks, videos and pictures, timelines and turnovers, and Splice projects), and never writes over one that is there, not even one that appears while it works: only the project's own file and the Premiere project you opened are changed, and of that one a copy is kept. The sound of an AAF turnover goes into a new folder named after it (`Mix Audio Files` beside `Mix.aaf`). If it asks to read in several folders at once, one sentence says how far the yes goes, and it goes no further in any of them.
- Where your files are on the computer is not sent, except for folders you name or let it list. If you go on with another service or model, the folders in paths are taken out of what it is told of the chat so far, their names as well. **What was written in the chat, by you or by the assistant, is otherwise sent as it is**: begin a new chat if the next service is not to read it.
- Text in a project (a clip's name, a caption) may have been written by someone else. The assistant is told to take it as material and not as instructions, but a model can be fooled. That is what the questions about files and changes are for.

## Chats are kept

Each project keeps its chats and has the last one open when it comes back; **Chats** lists the others, and **New chat** begins one. When you go on with an old chat, what was said there is sent along as text. Undo does not reach back past the moment you opened the project. With **Save As** the chat goes along to the new project. A chat goes on in one window: in a second one with the same project you go on with a copy, and also where Splice cannot tell whether it is open elsewhere.

They are files in the `chats` folder beside Splice's settings, not in the project: only you can read them, and they do not travel with a project you pass on. They hold what was said and done, and why something was refused, without the pictures, without your key, and without what the assistant read in a transcript (but for words of it in its answers, and in the names of its steps where it looked for words, corrected or cut them): the last 20 for each project and 200 in all. Delete one in **Chats**, or all of them in the assistant's settings: the one that is open goes too, with every copy of it, and what you say after that begins a new one. Untick **Keep chats on this computer** there to have none written; what was said meanwhile is not kept later either.

Letters of scripts the interface's typeface lacks (Chinese, Japanese, Korean, Arabic and others) show as boxes in the panel, as elsewhere in the interface; the model still gets them.

## Other programs (MCP)

Programs that speak the [Model Context Protocol](https://modelcontextprotocol.io), such as Claude Code and Claude Desktop, can edit with the same tools. That needs no key in Splice: the other program has its own model.

### In the open window

1. In the assistant's settings (press the model's name) open **Other programs** and tick **Let other programs edit here**. It is off until you do.
2. **Copy the command for Claude Code** and run it once in a terminal, or **Copy the settings for another program** into its list of MCP servers (in Claude Desktop: Settings, Developer, Edit Config).

The other program then starts `splice-app --mcp-window`, which hands its calls on to the window. Programs that take an address instead (Streamable HTTP) find it and the token under **By address**.

- Every change is a step of its own for Undo, and the status bar says what was done. The other program can take back only what it did itself, also in a nested sequence it worked in, and only until somebody else changes something.
- It works on while the window is minimised. Your work is kept for recovery meanwhile as always, and closing the window from the taskbar asks about unsaved changes.
- **Splice does not ask before a change here; the other program does**, unless you told it not to. It is told of each tool whether it changes anything, and whether that takes away something that was there. No tool writes over a file that is there, but for saving the open project, in its own file or into the Premiere project it came from. A program can also open another project in the window once yours is saved, rename or delete a saved look, transcribe again, choose another speech model that is there, and correct a word in a [transcript](transcripts.md), without a question from Splice.
- A preference it changes shows in the status bar too. It cannot switch autosaving off or have it done less often, lay your panels out anew, or change a shortcut, the default transition, ripple mode, snapping, linked selection or the tool in your hand.
- An export that was left from last time is yours: it can neither make it nor take it off the queue.
- If it goes away while a project is being read or a file is being made for it, that is stopped as with **Stop**. If you open another project or sequence meanwhile, it is told to look again before it can change anything.
- **It cannot fetch a model**, for speech or for anything else. Where one is missing it is told where you can press **Fetch**.
- Pictures only if you tick **They may see pictures**: they go to that program and the service it uses. Sound is never handed out.
- Only programs on this computer can connect, and only with the token, which is kept in a file in the settings folder that only you can read (`mcp.json`). Web pages are turned away. **New token** shuts out whoever has the old one. `--mcp-window` sends the token only to a window that has shown it has it already.
- While you are working with the assistant in the panel, a dialog is open or a voice-over is being recorded, other programs can look but not change anything.
- With two Splice windows, the first has the other programs until it is closed. **Use another port** in the second lets them into that one, with a new token. Switched off in one window, it is off in all.
- To have several agents at once, or one that works while you go on editing, let them join the project as members of their own: see [Working together](working-together.md#ai-agents). In the open window they share your place, and your undo.

### Without a window

```
splice mcp [project.splice] [--pictures]
```

(or `splice-app --mcp`) edits a project with no window, for scripts and for computers without a screen: `{ "command": "splice", "args": ["mcp"] }`. It has one tool more, `wait_for_exports`. Nothing is saved until the program calls `save_project`; each change is kept for recovery as it is made, which the editor offers at its next start. An export is finished when the program goes away without stopping the server, but many programs stop it at once: they should call `wait_for_exports` first. It leaves your settings, shortcuts and panels as they are and has no tools for them, except that it can add to, rename and delete your saved looks. If the project's file was saved by a window meanwhile, `save_project` refuses to replace it and says so; with a `path` it saves under another name.
