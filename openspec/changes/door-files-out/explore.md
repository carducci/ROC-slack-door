# Explore: door-files-out

## Intent

- **What Michael is after:** Dax can show people things in a thread (a screenshot of a fix, a mockup, a PDF report) instead of pasting links. He added `files:write` to the Slack app on 2026-11-21 for this (`ikigai-slack#430`).
- **What he decided:** identity by content hash; a generic `file:post` capability in the door, granted to Dax for its own channels only; images and PDF up to 10 MB; bytes from stdin or a file already in the store; a repeat post of the same bytes to the same thread is a no-op; the name is display only, defaulting to the hash.
- **What he rejected:** a file path as a source of bytes, because it widens what the door reads for a `file:post` holder.
- **What he'd hate to see:** duplicate posts from retries; a capability that lets a file poster post text, or the reverse; a renamed executable getting through.
- **Standards that decided it:** the door's `files` spec (kept by content, type from the bytes, separate capabilities), and resource-first design for a `roc` repo.
- **Related, outside this story:** the same session found why Dax couldn't see a screenshot it received (the `ikigai` client refuses binary on stdout) and closed it in Dax's instructions: pipe the file into `urn:file:` under `--files ~/dax-work/files` and Read it.

## Transcript

Michael's four answers came before the transcript's first marker; here they are verbatim, answering Pax's four questions (where it posts, who may post, limits, where the bytes come from):

**Michael** (2026-12-01 01:0xZ):

1. I think content-based identity hash makes some amount of sense here.
2. I think dax should be able to also send files back, this is reasonable as a generic capability in the resource (but configured for own channels only)
3. images and pdf, 10MB, agreed. 
4.  I'll follow your lean.

For the closely related gap, we should close it, clearly.

**Pax** (2026-12-01 01:11Z):

**What this session decides:** ikigai-slack#430 becomes one story in ROC-slack-door, which is a `roc` repo, so it starts by naming the resources. Your four answers set the frame:

- **Identity by content:** a file Dax posts gets the same content-hash address as a file the door receives (`…:file:b3:{hex}`).
- **Who may post:** a generic `…:file:post` capability, granted only for Dax's own channels.
- **Limits:** images and PDF, up to 10 MB, with the type checked from the file's contents.
- **Where the bytes come from:** stdin, or a file already in the door's store, never a file path.

| Set | Name | Kind | How |
|---|---|---|---|
| a thread's files | `urn:slack:channel:{name}:thread:{key}:file` | Sink | new: bytes on stdin. The door stores and checks them, uploads them into the thread, and answers the file's `…:file:b3:{hex}` address |
| channel files | `urn:slack:channel:{name}:file:b3:{hex}` | atom | exists: posting kept bytes is "post this hash to that thread" |
| capability | `urn:cap:slack:channel:{name}:file:post` | grant | new, separate from `file:read` and `file:delete` |

Two questions decide most of the rest:

1. **Posting the same file twice to one thread:** with identity by content, should a second post of identical bytes to the same thread be a no-op that returns the existing address? My lean is yes. It stops a retried tick from posting duplicates, the same reason the ping work keeps a record of what it has already sent.
2. **The file's name in Slack:** the caller passes it (`name=mockup.png`), or the door makes one from the hash and type (`d4cdbfb9.png`)? My lean is an optional `name=`, falling back to the hash, so the address stays the identity and the name is only for display.

**Michael** (2026-12-01 01:12Z):

yes to both, follow your leans

**Pax** (2026-12-01 01:13Z):

Both noted. One thing follows from your answer on limits, so I've folded it in: the outgoing limit has to be separate from a channel's incoming settings. #gonk-chat accepts no files from people, but Dax should still be able to post a mockup there. So outgoing gets its own setting, defaulting to images and PDF up to 10 MB, and a channel's incoming list doesn't constrain it.

Here's the read-back for your final yes.

**Breakdown:** one story. ikigai-slack#430 stays the subject item, and this is a single small change, so I'd file it without a separate feature or epic.

```
door-files-out (story, ROC-slack-door): Dax posts an image or PDF into a thread, by bytes or by a file the door already holds
```

```mermaid
flowchart LR
  main[main] --> s[door-files-out]
  s --> pr[story PR into main]
```

It builds on nothing, so it can run alongside the other work.

**Decided**
- **Where it posts:** you write to the thread's files resource (`sink urn:slack:channel:{name}:thread:{key}:file`) with bytes on stdin. The door stores them by content, checks the real type and size, uploads them into the thread, and answers with the file's `…:file:b3:{hex}` address. This matches how the door already receives files.
- **Posting a file the door already holds:** the same sink with `b3=<hex>` and empty stdin. This is the "file already in the store" route; no file path is ever accepted.
- **Posting the same bytes to the same thread twice:** the second post does nothing and returns the same address, so a retried tick can't post duplicates.
- **The name Slack shows:** an optional `name=`, falling back to `<hash prefix>.<type extension>`. The address is the identity; the name is only for display.
- **Who may post:** a new `urn:cap:slack:channel:{name}:file:post` capability, separate from read and delete. It doesn't let a caller post text, and the text capability doesn't let a caller post files. It's generic in the door; only the grant limits Dax to its own channels.
- **Limits:** images and PDF, 10 MB, checked from the file's contents, in their own outgoing setting with those defaults.
- **A thread that doesn't exist yet:** the first file opens it, the same as a first text post.
- **Text with the file:** none. Dax posts text through the existing thread sink, which keeps one verb per resource.

**Variances:** none.

**Open:** none.

**Out of scope**
- Posting at the top level of a channel, outside a thread.
- Other file types.
- Deleting a posted file from Slack.
- A caption on the upload.
- The "did not answer with a contract" warning, which every `dax-slack` call prints. It's a separate fix to the door's resource descriptions.

**Before it starts:** nothing. `files:write` is already on the Slack app (you added it 11-21).

**After it merges:**
- Pax grants Dax `file:post` on `gonk-chat` and `fixme`.
- Pax adds the posting instructions to Dax's instructions.
- You deploy the door.

**Intent**, which I'll put at the top of the explore transcript:
- **What you're after:** Dax can show people things in the thread, like a screenshot of a fix, a mockup or a PDF report, instead of pasting links.
- **What you rejected:** reading from a file path, because it widens what the door can touch.
- **What you'd hate to see:**
  - duplicate posts from retries;
  - a posting capability that also lets a caller post text, or the reverse;
  - a renamed executable getting through.
- **Standards that decided it:** the door's existing files spec (identity by content, type from the bytes, separate capabilities), and the rule that a `roc` repo names its resources before writing code.

**The image gap:** this goes outside the story, as a change to the "Read each screenshot" step in Dax's #fixme instructions: send the file into `~/dax-work/files`, then open it. Pax applies it now, with you here.

Say yes and I'll write the change to ROC-slack-door, open the spec PR, file the story deferred, and apply the instruction fix.

**Michael** (2026-12-01 01:15Z):

yes, write it and proceed

**Pax** (2026-12-01 01:16Z):
