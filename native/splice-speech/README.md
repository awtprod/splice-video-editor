# splice-speech

Splice hears words, on the user's own computer: a sound goes in, words with their times come out. No sound leaves the computer, and nothing is fetched unless the user says so.

| Module | Does |
|---|---|
| `whisper` | [whisper.cpp](https://github.com/ggml-org/whisper.cpp) (MIT, compiled in through the `whisper-rs` crate, processor only) as a `Recogniser`. At most eight threads. It needs AVX2, FMA, F16C and BMI2, and says so in words where they are missing |
| `pack` | Reads a sound as a stream and hands it on in pieces of at most 30 s, cut where it is quiet, with silence and long stretches without speech left out: Whisper invents words there. A file of any length takes the same memory |
| `words` | Whisper's word times (from its attention, "DTW") are good to about a tenth of a second. The ends are then set to the quietest place beside them, so that a cut there clips no word |
| `find` | Hesitations, what was said twice, pauses, and phrases among words. What may be meant ("you know", a pause with a sound in it) is marked as such |
| `captions` | Lines of words: broken at phrases, bounded in letters, length and reading speed |
| `store` | A transcript is kept beside the settings, named by what is in the file (its size, the time it was written and 64 samples through all of it) and which of its sounds. So it is there in every project that uses the file, also after a relink, and never shown for a file that has changed. It is not in the project: a transcript is as long as a small book, belongs to the file and can be made again. Words the user corrected are marked, and stay when the file is heard again; what two windows corrected is put together word by word. Only the user may read the folder, and one transcript or all of them can be deleted |
| `models` | The four models offered, with address, size and SHA-256 pinned, and the sums of the other files whisper.cpp's publisher offers in the usual sizes. Only a file on that list is ever read by whisper.cpp: the sum is taken from the finished file on the disk, and again each time before it is loaded (under a second for the usual one), through the same open file on Linux. A fetch is written beside its place under a lock, goes on where it was broken off, and is put there only when the sum is right. The fetching and checking are `splice-models`' |

## What it hears, measured

On two recordings of real meetings (AMI corpus, headset microphones, 2.5 minutes each: one fluent speaker, one who halts at every third word), by the words of the corpus' own transcripts:

| Model | Words right, fluent / halting | Hesitations found, fluent / halting | Word starts within (median / 90 %), fluent; halting | Processor time for 1 s of sound | Memory |
|---|---|---|---|---|---|
| English (`small.en-q5_1`, 190 MB) | 91.7 % / 74.2 % | 13 of 20 / 39 of 102 | 40 / 160 ms; 90 / 480 ms | 2.6 to 3.6 s | 632 MB |
| Many languages (`small-q5_1`, 190 MB) | 88.6 % / 73.3 % | 16 of 20 / 36 of 102 | 50 / 210 ms; 105 / 540 ms | 6 to 7 s (the computer was busiest) | 587 MB |
| Quick (`base`, 148 MB) | 87.6 % / 70.5 % | 15 of 20 / 54 of 102 | 50 / 190 ms; 105 / 670 ms | 0.9 to 1.5 s | 427 MB |
| Best (`large-v3-turbo-q5_0`, 574 MB) | 91.0 % / 79.7 % | 14 of 20 / 57 of 102 | 50 / 210 ms; 80 / 360 ms | 13 to 15 s | 1,074 MB |

Memory is the most the whole program took, with the sound. Processor time was measured on a busy computer with four threads and is only good for comparing the models.

Whisper leaves hesitations out by itself. It is told to write them, and sound that no word covers is heard a second time by itself; what is heard there is taken only when Whisper is sure of it, for otherwise words appear that nobody said. That finds two in three to four in five in fluent speech, and a third to a little over half in very halting speech. So "Remove fillers" never claims to have found all.

## Tests

`cargo test -p splice-speech` needs no model and no network: a stand-in hears tones as words. With `SPLICE_SPEECH_MODEL` (a `ggml-….bin`) and `SPLICE_SPEECH_CLIP` (a spoken clip as raw 32-bit float, 16 kHz, one channel) one test hears with Whisper itself. `cargo run --release -p splice-speech --example hear -- MODEL SOUND.f32` prints the words of a sound.
