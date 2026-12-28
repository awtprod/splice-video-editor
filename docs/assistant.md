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

2. Paste the key. It is kept in the system's keychain (the Credential Manager on Windows, the Secret Service on Linux), never in Splice's settings or in a project. Without a keychain it is good until you quit. A key in `ANTHROPIC_API_KEY`, `OPENAI_API_KEY` or `GEMINI_API_KEY` is used where you have set one, for that service's own address only.
3. Pick a model. Larger ones do better with long requests.

**Hide** puts the column away for good if you do not want it: the assistant is then a tab beside the inspector. **Window > Workspace: with assistant** and **Workspace: classic** lay the panels out either way. A layout you had before stays as it was.

## Working with it

- **You see each change before it is made.** Press **Apply**, **Apply all** for the rest of the request, or **Skip**. Untick **Ask before changes** to have them made at once. Moving the playhead, playing and selecting clips are no changes and are not asked about.
- **One request is one step for Undo**, however many edits it took: Ctrl+Z, or **Undo these changes** under the answer. If you edit something yourself while it works, your edit is a step of its own and splits the request's in two.
- If you change the project while a question waits, **Apply** does not make the change that was shown: the assistant looks again and asks anew. If you open another sequence, or step out of a nested one, the rest of the request is dropped, since it was meant for the one before.
- It waits while a dialog is open.
- An undo of anything but its own last request is asked about, also when other changes are not.
- **Stop** ends a request; what was already done stays, as that one step.
- **Write on while it works.** What you send then waits above the field and goes off when the request is finished.
- It knows where the playhead is and what is selected, so "this clip" and "here" work. Or right-click a clip, a gap or something in the bins and choose **Ask the assistant…**.
- Moments in its answers, like 0:12.5, are links: a click takes the playhead there.
- **It can do the editor's work:**
  - cut, move, trim, replace and nest clips, copy them and their settings, speed, transitions, titles, captions, markers, multicam with sync by sound;
  - grade, match shots, looks and `.cube` files, camera RAW settings, a clip's recorded colour space, the effects, stabilising, and tracking, so that a blur follows a face or a number plate;
  - clean up sound, bring it to one loudness, lower music under speech, mix;
  - open, begin, save and recover projects, Premiere's, Resolve's and Final Cut's among them, save back into the Premiere project, make a Resolve project, and write FCPXML, AAF and the other forms for handing over;
  - every export the dialog offers, the render queue, proxies;
  - the window and the preferences: panels, zoom, playback quality, shortcuts.
- **To record your voice** it gets everything ready; the recording begins and ends with your yes. You can type while it runs.
- To judge its work it measures the picture (the scopes) and listens to the sound (loudness, silences).
- It cannot hear words, because it has no transcript: for cuts by what is said, import captions or give it times.
- A few things stay yours: which FFmpeg and RAW decoder the computer runs (a matter of safety), deleting all proxies at once, throwing away another session's unsaved work, and quitting. Beginning or opening another project asks about unsaved changes, as it does from the menu.

The line under the message field shows how much text has gone back and forth and, where the price is known, about what it cost.

## What is sent, and what is asked first

- **Sent with your messages:** what the assistant looks up to do the work: names of clips, files, tracks and markers, times, settings, the text of titles and captions, measurements.
- **Pictures only if you allow it.** **Attach frame** sends the frame at the playhead with your message. **May see pictures** lets the assistant look at frames by itself; it is off until you turn it on, for each service apart.
- **Sound and media files are never sent.** They are measured on your computer.
- **Files are asked about by folder**, also when other changes are not. The question names each file or folder. After a yes to reading in a folder (importing, listing it) the assistant goes on reading there without asking until the chat ends. New files are asked about each time, unless you press **Allow for this chat**: then it may write new ones in that folder, and only there. A whole drive or your home folder is never allowed that way, nor a folder reached through a link. Saving over the project's own file or into a Premiere or Resolve project always asks. The assistant can only make files of the kind meant (`.srt` or `.vtt` for captions, `.csv` or `.txt` for markers, `.cube` for looks, videos, timelines and turnovers, and Splice projects), and never writes over one that is there.
- Where your files are on the computer is not sent, except for folders you name or let it list.
- Text in a project (a clip's name, a caption) may have been written by someone else. The assistant is told to take it as material and not as instructions, but a model can be fooled. That is what the questions about files and changes are for.

## Chats are kept

Each project keeps its chats and has the last one open when it comes back; **Chats** lists the others, and **New chat** begins one. When you go on with an old chat, what was said there is sent along as text. Undo does not reach back past the moment you opened the project.

They are files in the `chats` folder beside Splice's settings, not in the project: only you can read them, and they do not travel with a project you pass on. They hold what was said and done, without the pictures and without your key: the last 20 for each project and 200 in all. Delete one in **Chats**, or all of them in the assistant's settings; untick **Keep chats on this computer** there to have none written.

Letters of scripts the interface's typeface lacks (Chinese, Japanese, Korean, Arabic and others) show as boxes in the panel, as elsewhere in the interface; the model still gets them.

## Other programs (MCP)

Programs that speak the [Model Context Protocol](https://modelcontextprotocol.io), such as Claude Code and Claude Desktop, can edit with the same tools. That needs no key in Splice: the other program has its own model.

### In the open window

1. In the assistant's settings (press the model's name) open **Other programs** and tick **Let other programs edit here**. It is off until you do.
2. **Copy the command for Claude Code** and run it once in a terminal, or **Copy the settings for another program** into its list of MCP servers (in Claude Desktop: Settings, Developer, Edit Config).

The other program then starts `splice-app --mcp-window`, which hands its calls on to the window. Programs that take an address instead (Streamable HTTP) find it and the token under **By address**.

- Every change is a step of its own for Undo, and the status bar says what was done. The other program can take back only what it did itself, and only until somebody else changes something.
- It works on while the window is minimised. Your work is kept for recovery meanwhile as always, and closing the window from the taskbar asks about unsaved changes.
- **Splice does not ask before a change here; the other program does**, unless you told it not to. It is told of each tool whether it changes anything. No tool writes over a file that is there, but for saving the open project.
- Pictures only if you tick **They may see pictures**: they go to that program and the service it uses. Sound is never handed out.
- Only programs on this computer can connect, and only with the token, which is kept in a file in the settings folder that only you can read (`mcp.json`). Web pages are turned away. **New token** shuts out whoever has the old one. `--mcp-window` sends the token only to a window that has shown it has it already.
- While you are working with the assistant in the panel, a dialog is open or a voice-over is being recorded, other programs can look but not change anything.
- With two Splice windows, the first has the other programs until it is closed. **Use another port** in the second lets them into that one, with a new token. Switched off in one window, it is off in all.

### Without a window

```
splice mcp [project.splice] [--pictures]
```

(or `splice-app --mcp`) edits a project with no window, for scripts and for computers without a screen: `{ "command": "splice", "args": ["mcp"] }`. It has one tool more, `wait_for_exports`. Nothing is saved until the program calls `save_project`; each change is kept for recovery as it is made, which the editor offers at its next start. An export is finished when the program goes away without stopping the server, but many programs stop it at once: they should call `wait_for_exports` first. It leaves your settings as they are, except that a look it saves joins yours. Do not open a project there that is open in a window: the last to save wins.
