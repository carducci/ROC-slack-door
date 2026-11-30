# Explore transcript: inbox-catch-up

## Intent

On 2026-11-29 Tamariz was offline for nine hours, and when it came back the door spent minutes
failing TLS. David replied in his Save-button thread (mago#1668) at 14:55Z, and nobody saw it:
Socket Mode drops whatever is sent while the door is disconnected, and a disconnected door read as
an empty inbox, so Dax stayed quiet. Michael asked to plug the leak and keep it from happening
again. This change is the door's half of that answer: catch up from each channel's history after
every reconnect, and say "unreachable" instead of "empty" while away. The third half, alarms that
don't depend on Slack, shipped separately in ikigraph PR 505.

Written by Pax outside a pax-explore session, then repaired into one story on 2026-11-30 (Michael:
"I want everything to go through openspec apply"). The turns below are the ones about this change;
Michael's words are verbatim, Pax's replies are its text without tool output. Questions the
builder has mid-flow go to Dax, who answers from this transcript, the proposal and the design.

## Transcript

**Michael** (2026-11-29 22:41Z):

So david posted on slack while the team was temporarily offline. It doesn't look like dax saw it. There might be a hole there. Also, fix the stale hand-backs and plug the leak

**Pax** (2026-11-29 22:54Z):

Stories on that ledger come from an OpenSpec change in the door's repo, so I'll write the change first. I'm reading an existing change to match its shape.

**Pax** (2026-11-29 22:55Z):

I'm writing the OpenSpec change `inbox-catch-up` now: proposal, design, the spec changes and the tasks.

**Pax** (2026-11-29 22:57Z):

Strict validation wants the long requirement split. I'm splitting it into three: the catch-up itself, the watermark, and what happens when Slack throttles a catch-up.

**Pax** (2026-11-29 23:01Z):

David's missed post has been found. It was a reply in his Save-button thread (mago#1668) at 14:55Z, "That was just part of the test", answering Dax's 03:08Z question. The peer session is passing it to Dax on that item. No other David post went missing: no new top-level message landed in either channel during the outage, and his other two threads have nothing new since 03:08Z. CI is still running on both PRs.

**Michael** (2026-11-29 23:03Z):

how do we keep the slack issue for happening again?

**Pax** (2026-11-29 23:03Z):

Three things, in order of how much they matter. The first two are in the spec PR; the third isn't built yet.

1. **The door catches up when it reconnects** ([ROC-slack-door PR 165](https://github.com/carducci/ROC-slack-door/pull/165)). This fixes the actual loss. Slack's Socket Mode drops anything sent while the door is disconnected, so the door will read each channel's history after every reconnect. That covers new posts and replies in older threads, back to the last message it saw. However long Tamariz is off, nothing said in Slack is lost; it arrives late instead. It reaches back at most 7 days.

2. **A disconnected door reads as broken, not empty** (also PR 165). Today an unreachable door looks like an empty inbox, so Dax sees `inbox 0` and stays quiet. After two minutes without a connection, the door will refuse inbox reads, and Dax's tick will then report `inbox unreadable`.

3. **Alarms that don't depend on Slack** (not built). This is the hole the first two leave. Every alarm the tick raises goes to the dax-alerts thread in Slack, including "Dax failed 3 times" and an unreadable inbox. When Slack is what's broken, the alarm can't arrive. It needs a second route: if the inbox has been unreadable for, say, 15 minutes, Dax opens a ledger item on your Waiting on Michael page. That works whenever the ledger does, and your phone sees it. Separately, my drain watcher could check the door's connection every 5 minutes, so I'd notice even if Dax didn't.

None of this stops it happening while the laptop is actually offline in a bag. With these three, nothing gets lost, and when it's down someone hears about it outside Slack.

Two things wait on you. The CI watch is still running, and I'll pass both PRs on once they're green:
- [PR 165](https://github.com/carducci/ROC-slack-door/pull/165): merge to accept the spec. Then I file its tasks for the ikigai-slack builders.
- [ikigraph PR 503](https://github.com/carducci/ikigraph/pull/503), the stale hand-back guard: merge it, then I install it and update Dax's kickoff.

Should I add the third piece too? That's the ledger alarm in the tick, plus the door check in my watcher.

**Pax** (2026-11-29 23:06Z):

[ikigraph PR 503](https://github.com/carducci/ikigraph/pull/503), the stale hand-back guard, is ready for your merge: green on all four checks at head 52847965 and mergeable. Dax filed carducci#1930 to track it while its CI was red. CI is green now, so that item should close itself once the PR merges.

The door spec PR ([PR 165](https://github.com/carducci/ROC-slack-door/pull/165)) failed a repo check that each task names exactly one requirement. I split the tasks and pushed the fix, and the check passes locally. GitHub hasn't picked up the new commit yet, so I'm waiting on CI there. Also new on the agenda: carducci#1927 (a Slack @ for #fixme requests waiting on you), which is the peer session's.

**Michael** (2026-11-29 23:07Z):

Merged 503, and yes, add the third piece too

