# The assistant

The native editor has a panel, **Assistant** (Ctrl+J, or the Window menu), where you say what you want done and it is done on your timeline: "cut the pauses out of the interview", "match the close shot to the wide one", "put a title over the first five seconds and fade out at the end".

![The assistant beside the timeline: it placed three clips, measured the sound, and asks before cutting two pauses out](native/img/assistant.png)

It is optional. Splice comes with no model and no account: you choose who runs the model and use your own key. Until you send a message, the assistant sends nothing to anyone but a request for the service's list of models when you set it up.

## Setting it up

1. Open the panel and choose a service:

   | Service | What it needs |
   |---|---|
   | Claude (Anthropic), OpenAI, Gemini (Google) | A key from their website; the panel links to the page. They bill you, not Splice |
   | Ollama (on this computer) | [Ollama](https://ollama.com) running, and a model that can use tools. Nothing leaves the computer. Give the model at least 32,000 tokens of context (`OLLAMA_CONTEXT_LENGTH=32768`): the description of what the editor can do takes most of that |
   | Another service | The address of anything that speaks OpenAI's chat completions, such as LM Studio, llama.cpp's server or OpenRouter |

2. Paste the key. It is kept in the system's keychain (the Credential Manager on Windows, the Secret Service on Linux), never in Splice's settings or in a project. Without a keychain it is good until you quit. A key in `ANTHROPIC_API_KEY`, `OPENAI_API_KEY` or `GEMINI_API_KEY` is used where you have set one, for that service's own address only.
3. Pick a model. Larger ones do better with long requests.

## Working with it

- **You see each change before it is made.** Press **Apply**, **Apply all** for the rest of the request, or **Skip**. Untick **Ask before changes** to have them made at once. Moving the playhead, playing and selecting clips are no changes and are not asked about.
- **One request is one step for Undo**, however many edits it took: Ctrl+Z, or **Undo these changes** under the answer. If you edit something yourself while it works, your edit is a step of its own and splits the request's in two.
- If you change the project while a question waits, **Apply** does not make the change that was shown: the assistant looks again and asks anew. If you open another sequence, or step out of a nested one, the rest of the request is dropped, since it was meant for the one before.
- It waits while a dialog is open or a voice-over is being recorded.
- An undo of anything but its own last step is asked about, also when other changes are not.
- **Stop** ends a request; what was already done stays, as that one step.
- It knows where the playhead is and what is selected, so "this clip" and "here" work.
- It can cut, move, trim and place clips, set speed, transitions, titles, captions and markers, grade, use the picture and sound effects, bring clips to one loudness, lower music under speech, mix, and export through the render queue. To judge its work it measures the picture (the scopes) and listens to the sound (loudness, silences).
- It can cut by what is said. It has the sound transcribed on your computer (as **Transcribe** in the Text panel does), reads the text, and takes out words, hesitations, repeats and long pauses, puts quotes from several clips together, or writes captions. That needs a speech model, once: 148 to 574 MB from huggingface.co, and it asks before it fetches one. Its answer says from when to when it cut, names every clip that is gone entirely, and lists what it left for you to judge. Speech to text makes mistakes, and with a halting speaker many (about a quarter of the words), and leaves a third to six in ten of the hesitations out: listen to the cuts. [Transcripts](transcripts.md)
- Camera RAW settings, a clip's recorded colour space, motion tracking, recording your voice and handing over to other programs stay yours to do in the window.

The line under the message field shows how much text has gone back and forth and, where the price is known, about what it cost.

## What is sent, and what is asked first

- **Sent with your messages:** what the assistant looks up to do the work: names of clips, files, tracks and markers, times, settings, the text of titles and captions, measurements.
- **Pictures only if you allow it.** **Attach frame** sends the frame at the playhead with your message. **May see pictures** lets the assistant look at frames by itself; it is off until you turn it on, for each service apart.
- **Sound and media files are never sent.** They are measured and transcribed on your computer.
- **What is said is sent as text when it is read.** Transcribing sends nothing. But when the assistant reads a transcript or looks for words in it, that text goes to the model's service like the rest, also of parts that are not in the cut. If what was said is not for that service, do not ask for cuts by words, or use a model on this computer.
- **Files are always asked about**, also when other changes are not: importing, saving, exporting, looking into a folder. The question names each folder that is touched. The assistant can only make files of the kind meant (`.srt` or `.vtt` for captions, `.csv` or `.txt` for markers, `.cube` for looks, videos, and Splice projects), and never writes over one that is there.
- Where your files are on the computer is not sent, except for folders you name or let it list.
- Text in a project (a clip's name, a caption) may have been written by someone else. The assistant is told to take it as material and not as instructions, but a model can be fooled. That is what the questions about files and changes are for.

The chat is not saved: **New chat** or quitting ends it. Letters of scripts the interface's typeface lacks (Chinese, Japanese, Korean, Arabic and others) show as boxes in the panel, as elsewhere in the interface; the model still gets them.

## Other programs (MCP)

Programs that speak the [Model Context Protocol](https://modelcontextprotocol.io), such as Claude Code and Claude Desktop, can edit with the same tools. That needs no key in Splice: the other program has its own model.

### In the open window

1. In the assistant's settings (press the model's name) open **Other programs** and tick **Let other programs edit here**. It is off until you do.
2. **Copy the command for Claude Code** and run it once in a terminal, or **Copy the settings for another program** into its list of MCP servers (in Claude Desktop: Settings, Developer, Edit Config).

The other program then starts `splice-app --mcp-window`, which hands its calls on to the window. Programs that take an address instead (Streamable HTTP) find it and the token under **By address**.

- Every change is a step of its own for Undo, and the status bar says what was done. The other program can take back only what it did itself, and only until somebody else changes something.
- It works on while the window is minimised. Your work is kept for recovery meanwhile as always, and closing the window from the taskbar asks about unsaved changes.
- **Splice does not ask before a change here; the other program does**, unless you told it not to. It is told of each tool whether it changes anything. No tool writes over a file that is there, but for saving the open project, and transcribing again or correcting a word, which change the [transcript](transcripts.md) Splice keeps.
- **It cannot fetch a speech model.** Asked to transcribe without one, it is told where you can press **Fetch**.
- Pictures only if you tick **They may see pictures**: they go to that program and the service it uses. Sound is never handed out.
- Only programs on this computer can connect, and only with the token, which is kept in a file in the settings folder that only you can read (`mcp.json`). Web pages are turned away. **New token** shuts out whoever has the old one. `--mcp-window` sends the token only to a window that has shown it has it already.
- While you are working with the assistant in the panel, a dialog is open or a voice-over is being recorded, other programs can look but not change anything.
- With two Splice windows, the first has the other programs until it is closed. **Use another port** in the second lets them into that one, with a new token. Switched off in one window, it is off in all.

### Without a window

```
splice mcp [project.splice] [--pictures]
```

(or `splice-app --mcp`) edits a project with no window, for scripts and for computers without a screen: `{ "command": "splice", "args": ["mcp"] }`. It has two tools more, `open_project` and `wait_for_exports`. Nothing is saved until the program calls `save_project`; each change is kept for recovery as it is made, which the editor offers at its next start. An export is finished when the program goes away without stopping the server, but many programs stop it at once: they should call `wait_for_exports` first. It leaves your settings as they are, except that a look it saves joins yours. Do not open a project there that is open in a window: the last to save wins.
