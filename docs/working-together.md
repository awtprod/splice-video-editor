# Working together

*In the native editor, after 0.2.0-alpha.4.*

Several people and AI agents can edit one project at the same time. Everybody sees a change as soon as it is made, and each has a playhead, a selection, an open sequence and an undo history of their own.

![Two people and Claude Code in one project: the members with their colours, what the agent has taken on, and what was done last](native/img/working-together.png)

## Sharing a project

1. Open it and choose **Window, Work together…**. Set **Your name**, which is what the others see.
2. Press **Share this project**.

The others then join:

- **From another Splice window on the same computer:** the project is listed in the same place there. Press **Join**.
- **AI agents:** see [below](#ai-agents).
- **From another computer:** tick **People on other computers may join**, press **Copy the invitation** and send it to them. They paste it in the same window in their Splice. If you untick it again, nobody more gets in from another computer. Who is in stays in, but cannot come back after losing the connection: leave it ticked while you work with them.

Who is there shows at the right end of the menu bar: a round mark is a person, a square one an AI agent. In the timeline each of them has a colour, for the playhead with their name, for the clips they have selected and for what they have taken on. **Go to** in the window takes you to where somebody is working, also in a nested sequence.

You can work on alone after **Stop sharing**; the others keep a copy of the project as it was then. Closing that window, or opening another project in it, ends the sharing too. What the others have done until that moment is still taken in, and Splice asks whether to save it as it does with your own changes. If they go on while that question is open, it says so. If you cancel, or the other project cannot be opened, everybody goes on. (A voice-over has to be stopped first.)

**Remove** sends one member away for good: neither the connection they had nor the invitation they came with lets them in again. Everybody else stays. An invitation holds until you stop sharing or remove somebody; then copy a new one for whoever is still to come.

## When two do things at once

- Changes to different things both count: one trims a clip while another grades it, and both stay.
- When two change **the same thing**, such as the level of one clip, the one that arrived first stands. The other is told, and has it as it stands.
- A change that is not possible any more (a clip dragged to where somebody has just put another) is not kept, and you are told why. Nothing of anybody else's is lost for it.
- **Undo takes back only what you did**, and leaves what others did since. Where somebody has built on it, it cannot be taken back, and Splice says so.

## Saving

The project is saved where it is shared: in the window that shared it, in its file. **Save** in another window has it saved there. For a copy of your own, leave the project first: what is open stays open, and you can save it. The window that shares it also keeps it for recovery, as always.

If the connection is lost, Splice tries for a minute to get back in, and you can go on working: what you did meanwhile is sent then, step by step. A step that is in the way of what somebody else has done is not kept, nor is what you did on top of it; everything else is. (Of more than 200 steps, all that comes after them counts as one.) If you save while it is lost, that makes a copy in a file of its own, which stays as it was when you are back in. After that minute, or if the project is not shared any more, what you have open is a copy of your own.

If you open another project while something you did has not reached the shared one, you leave the shared one with a copy of your own, and Splice asks whether to save that.

## AI agents

Any program that speaks the [Model Context Protocol](https://modelcontextprotocol.io) can be a member: Claude Code, for example, and several of them at once. It needs no key in Splice, for the agent has its own model.

Set it up once: **Copy the command for Claude Code** and run it in a terminal, or **Copy the settings for another agent** into its list of MCP servers. After that every session of it joins the project you share at the time, and leaves when it ends. It is a member with a name, a colour and an undo of its own, and has all the [tools of the assistant](assistant.md#working-with-it) but opening another project and saving into a Premiere project.

What keeps several of them, and you, out of each other's way:

- **They say what they take on.** An agent can claim clips or a stretch of the timeline, with a word on what it will do there. You see it on the timeline and in the window. Another agent's change to these clips, or to what lies in that stretch, is refused, and so is removing the nested sequence they are in or putting something else in its place. A claim is about clips: captions, markers, the tracks' switches and faders and the sequence's settings stay open to all. **You can change everything, always.** A claim ends when the agent releases it or leaves, when nothing has been heard of it for ten minutes, or when it has lost the connection and is not back within two.
- **They hear what others did.** Each answer an agent gets ends with what has changed since the last one. If it is about to change something that somebody else has changed, it is stopped until it has read that very thing again. That is so too where it does not know that it would, such as with a clip that it puts down over a title you have just made, or a cut through a nested sequence where that title is inside. It is told where to read it. (What only comes earlier or later because of a cut before it is left as you made it, and does not stop it.)
- **You can end it.** **Remove** sends an agent away, and it does not come back by itself. Untick **AI agents may join** to have none.

One session is one member. Subagents that share a session's connection count as one too, and share its undo; for members of their own, start several sessions, or add the server several times with names of their own (`--as Colour`, `--as Sound`).

```
splice mcp --join [NAME or INVITATION] [--as NAME] [--pictures]
```

(or `splice-app --mcp-join`) is what an agent starts. `NAME` is needed only when several projects are shared on the computer. An invitation can also be given in the environment variable `SPLICE_INVITATION`, so that others on the computer do not see it among the running programs. `--pictures` lets the agent see frames of the project: they go to that program and the service it uses.

The [assistant in the panel](assistant.md) works in a shared project as you: what it does is yours to undo.

What an agent is told of a project (names, captions, what was said in it) may have been written by somebody else. A model can take that for instructions. Share with agents only what you would let them work on by themselves, and keep a saved version.

## On other computers

- **They need the media.** Only the project goes over the line, not the footage. A file has to be at the same path there, such as on a shared drive with the same letter (or, where the project names its files from its own folder, that folder at the same path); otherwise the clip shows as offline. Do not relink it there: that changes it for everybody.
- **They need the same version of Splice.**
- **They have to reach your computer.** On one network that works once your firewall lets Splice in. Over the internet both need the same private network (a VPN such as Tailscale or WireGuard); Splice has no server of its own that would connect you.
- An invitation is a key: **whoever has it can change the project**, and learns the names and places of its files. Send it as you would a password. The line is encrypted, and the invitation makes sure that it leads to your Splice.
- **Everybody's Splice opens the files that the project names**, wherever they are, as it does with a project you are sent. On Windows a name can also lead to another computer (`\\server\folder`), which then learns that yours has asked. Work only with people you would open a project from.

Unless you tick the box, Splice can be reached only from your own computer.

## Limits

- Up to 32 members in one project.
- Sharing begins from a window. There is no server that keeps a project shared while nobody has it open.
- Saving back into a Premiere project is done by the one who shares it.
- Preferences, looks, transcripts, proxies and the chats with the assistant stay each member's own.
- An export runs where it was started, with the project as it was when it was added to the queue.
