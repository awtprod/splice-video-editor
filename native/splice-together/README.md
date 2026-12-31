# splice-together

One Splice project that several people, and AI agents, edit at the same time. What it is like to use is in [Working together](../../docs/working-together.md). This crate has no interface in it: `splice-app/src/together` puts it into the editor.

One Splice window shares its project and runs the **hub**; everybody, that window too, has a **seat**. Each has the whole project and changes their own copy at once, without waiting.

| Module | Does |
|---|---|
| `hub` | The state that counts. It takes the changes in the order they come, lays each onto that state, passes on those that fit and refuses the others with the reason. It also knows who is in, where they are, what they have claimed and what was done last. A plain state machine: it is given messages and says who is to hear what |
| `seat` | A member's side: what is on its way to the hub, and how what others did is laid under it. When the hub refuses a change, the seat takes back that one and what rests on it |
| `words` | The messages, and what a change did in plain words, from the project before and after |
| `line` | The line: length-framed JSON over TLS 1.3, and the invitation to it |
| `session` | A hub at work, on a thread of its own, with a thread for each line; and joining one |

What a change is (`Change::between` two projects), when it goes onto another project and what it clashes with, is `splice_model::change`'s; `Editor::absorb` lays one under a member's undo history.

## Why like this

- **Changes to things, not operations.** A change holds, for each thing (a clip, a media item, a track, a field of the sequence), what it was and what it is. So every edit there is now or will be works together without code of its own, and an undo is a change like any other.
- **One order.** Copies that each settle clashes by themselves (as CRDTs do) end up the same, but not always as a timeline that is allowed: two clips in one place, a transition between clips that no longer touch. The hub validates every state, so what everybody has can always be opened and saved.
- **No server.** The window that shares it is one. Nothing leaves the computers of those who work together.

## The line

- The host makes a key pair each time a project is shared (a bare public key, no certificate). The invitation (`splice://…`) holds the addresses, the port, the public key and a secret. Who joins takes that key and no other, and says the secret inside the encrypted line. The secret is another one after somebody was removed.
- Who is in gets a **pass** of their own, their number sealed with a key only the hub has. After a lost line they come back with that, not with the invitation: so a new secret keeps out who was removed and nobody else. For two minutes what they have taken on is kept, and the hub says which of their changes it has, so that none counts twice.
- The door is open to this computer only (`127.0.0.1`) until the user lets in others.
- Everything read is bounded: 4 kB until the secret was right, 16 who are greeted at once with 10 seconds in all for each, 32 members, 64 MB for a message from a member, 512 MB for the project. Names and texts are cut to length and to one line.
- A member that does not keep up (4,096 messages or 256 MB waiting), or is silent for 45 seconds has lost the line. It comes back by itself and lays what it did onto what it finds, step by step: a step that is in somebody's way goes, with what rests on it, and the others stay. One that asks for the whole project more than 8 times in a minute is let go for good.
- The host can **hold** the others for a moment (`Ask::Hold`): what they say waits in the hub, and nobody hears that it counts. That is for when the window is about to close the project or open another one. If it does, the sharing ends and nothing is lost that somebody was told is kept; if it does not (the other project cannot be opened, the user cancels), what waited is taken in order.
- Both sides have to be the same version of Splice: a project has fields that an older one would drop.

## Tests

`tests/keeping_up.rs` plays random sessions of several members who edit, undo and are cut off, and compares everybody's project with the hub's. `tests/hub.rs` is about who may do what, `tests/lines.rs` about real lines: who gets in, who is kept out, a large project. In the editor, `splice-app/tests/together.rs` does the same with whole windows and with agents over MCP (`SPLICE_TOGETHER_SEEDS=500` has it play more random sessions), `together_lost.rs` is about lines that are lost and projects that are shared no more, and `together_unread.rs` about what an agent has not read.
