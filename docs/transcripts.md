# Transcripts: editing by what is said

The native editor turns speech into text on your computer, and lets you edit by it. No sound leaves the computer, and nothing is fetched before you press **Fetch**. The panel is **Text** (Window menu).

## Making one

1. Put clips with sound on the timeline, or open one in the source monitor, and press **Transcribe**.
2. The first time, choose a speech model. It is fetched once, from the publisher of whisper.cpp at huggingface.co:

   | Model | Size | For |
   |---|---:|---|
   | English | 190 MB | English; the usual one |
   | Many languages | 190 MB | 99 languages, found out by itself |
   | Quick | 148 MB | 99 languages, three times as fast, with more mistakes |
   | Best | 574 MB | 99 languages; hears halting speech best, but takes about five times as long as English, and 1 GB of memory |

It works on the processor (one with AVX2 and FMA: nearly all since 2013 to 2015) while you go on editing. It goes on when you open another project: the text is kept for the file. **Cancel** keeps what was finished. While a large model is still being read from the disk, stopping can take a few seconds.

**A computer without internet:** fetch a model on another one and choose it with **Choose a file…**. Only the official files of whisper.cpp are taken (`ggml-tiny` to `ggml-large-v3-turbo`, also the `.en` and `-q5`/`-q8` ones), and only if every byte is right. A model of your own making is refused: the file is read by a C++ library that was not made for files nobody has checked.

## How good it is

Measured on two recordings of real meetings with close microphones, 2.5 minutes each, against transcripts made by people. One person speaks fluently; the other halts at every third word.

| Model | Words right, fluent / halting | “Um” and “uh” found, fluent / halting |
|---|---|---|
| English | 92 % / 74 % | 13 of 20 / 39 of 102 |
| Many languages | 89 % / 73 % | 16 of 20 / 36 of 102 |
| Quick | 88 % / 71 % | 15 of 20 / 54 of 102 |
| Best | 91 % / 80 % | 14 of 20 / 57 of 102 |

So **read before you cut**:

- With a halting speaker about a quarter of the words are wrong or missing, with Best a fifth.
- **It misses hesitations**: about a third in fluent speech, and in halting speech six in ten with English, nearly half with Best. “Remove fillers” takes out what was found, never all.
- Where words begin is right to about a twentieth of a second with the fluent speaker (one in ten is off by more than a sixth). With the halting one a fifth are off by more than 0.3 seconds. Listen to each cut.
- Two recordings are a small test, both in English. Other languages, music under speech, people talking at once and distant microphones have not been measured; expect worse.

Double-click a word to correct it. The sound stays as it is, and the word stays corrected when you transcribe again.

## Cutting by words

- **Select words and press Delete**: they go from the timeline and the gap closes, with the captions, as one step for Undo. As with every ripple edit, locked tracks and tracks whose sync lock is off stay as they are, unless the words are on them. **A selection across a pause takes the pause**, however long, and whatever is heard in it. Where a track that stays has a clip that is linked to one that would be cut or moved, nothing is cut, and Splice says which track it is.
- **Clean up** lists hesitations, repeats and long pauses, each with the times from which to which it is cut, and the clips and transitions that would be gone entirely. Only what is ticked is cut. What is better looked at first is not ticked, and says why when you point at it: words that may be meant (“you know”, “very very”), a word of somebody else that would lose a part, a voice under the word that nobody has transcribed, a pause in which something is heard or shown, or one of more than 10 seconds. What you tick decides which tracks go along, so this is worked out again at each tick: an item you have ticked stays ticked, and the reason shows beside it before you press **Remove**.
- **A cut stays inside the clip the words are in.** It takes at most half a second of quiet along with each word, and only quiet that a transcript knows of; less than 0.15 seconds that would be left of the clip go too. Beside the words no gap, no clip without a transcript, no title or picture of its own, and no transition is cut into. A word or a pause under a transition is not ticked, as the transition would go; words you select take it with them, and Splice says so. Two hesitations next to each other go in one cut only when no more than half a second lies between them, and nothing is heard and no other picture begins or ends in it; otherwise they are cut one by one, and what lies between them stays.
- **What follows something goes on following it**: a title on a tracked balloon is where the balloon is after the cut too. On a track that stays as it is, it can end up over other footage; it stands still there, and Splice says from when to when.
- **A subclip has the words of its part of the file**, by its edges as they are now, without a transcript of its own.
- **Captions…** writes what is said as captions.

The [assistant](assistant.md) can do all of this too ("take out the ums"), and then what is said is sent to the model you chose. It asks before it cuts, unless you told it not to: words you named are in the question, and the hesitations and pauses it took out are in its answer, each with its time. What it transcribes, and a word it corrects, is not undone with its cuts; a word that was corrected already it leaves alone unless told otherwise. Transcripts are yours to delete, not its.

## What is kept, and how to delete it

Transcripts are kept on this computer, apart from the project, so that they are there in every project that uses the file. In Splice's settings folder (`~/.config/splice` on Linux, `%APPDATA%\Splice` on Windows):

| Folder | What is in it |
|---|---|
| `transcripts` | A file for each media file: its words with their times, and what you corrected. `places.json`: where each of these media files was (up to 5,000) |
| `speech` | The speech models |

- On Linux only your user can open the transcripts. On Windows they are in your user's own folder. They are **not encrypted**.
- They stay until you delete them, also when the project or the media file is gone. Nothing deletes them by itself.
- **Delete this transcript…** (Text panel, with **Source** chosen, under **More**) deletes that of the clip in the source monitor, also of what its file said before it was changed. (If a file was changed and then moved, Splice may not know that it is the same one; its older transcript then goes with **Delete all**.) **Delete all transcripts…** deletes all of them, whatever file they were of, with the list of places. Corrections go too, and Undo does not bring them back.
- To be rid of a model, delete its file in `speech`.
- A media file that has changed since it was transcribed asks to be transcribed again. That is told by its size, the time it was written and 64 samples through the whole file, so a change made with a tool that sets the old time again can go unnoticed.
- Two windows of Splice share the transcripts: words corrected in each are put together.
- A project opened on another computer has to have its media transcribed there.
