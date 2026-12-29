# splice-models

The neural nets Splice runs on the user's own computer. None is in the package or in this repository, and none is fetched unasked.

| Module | Does |
|---|---|
| `packs` | What can be fetched: for each its files at one commit of where they are published, with size and SHA-256, and its licence. Only weights that anybody may use for any purpose are listed |
| `files` | A model's file: fetched beside its place under a lock, gone on with where it was broken off, put there only when what is on the disk is right, and checked again before every use, through the same open file. `splice-speech` uses this for Whisper's models |
| `fetch` | What is asked of a server, and which answers are taken. The network itself is the application's |
| `net` | `Net`: runs one, by the names of its inputs and outputs. It is [rten](https://github.com/robertknight/rten) (pure Rust, MIT or Apache-2.0) on the processor, at most eight threads; nothing outside this module knows that. A wrong name, type or shape is an error that says which |
| `depth` | Depth Anything V2 Small: how far away everything in a picture is; `Steady` holds that still from frame to frame, and `crisp` makes its jumps sharp |
| `content` | What tells a media file from others, so that what was worked out from it is found again when it was moved, and not when it was changed |

Features: `net` (on by default) is what runs nets. Without it only the files are looked after.

## Tests

`cargo test -p splice-models` needs no model and no network. Tests with the real nets run when `SPLICE_MODELS` names a folder with a folder for each pack (`voice/deepfilter.onnx`, `stems/htdemucs.onnx`, …), as Splice keeps them in `models` beside its settings.
