# The door notices when Slack goes silent

## Why

From 2026-12-09T23:37Z to 2026-12-13T22:56Z the door on Tamariz was up, answered every read and
post, and heard nothing. Slack had asked it to reconnect; the machine's address changed about
then, and the new connection's read never returned. `socket.read()` had no timeout, so the door
waited on a dead connection for four days. Every inbox read said "empty", so nothing downstream
could tell silence from no messages, and Michael's questions in #fixme went unanswered until the
service was restarted by hand (Pax session, 2026-12-13).

## What Changes

- **No wait on Slack is unbounded.** The request for a connection URL, the TCP connect, the TLS
  and WebSocket handshakes, and every read and write on the connection time out after 30 seconds.
- **Silence is checked.** After 30 seconds with no frame from Slack the door sends a WebSocket
  ping. Any frame, the pong included, is word from Slack. A second 30 seconds with none and the
  door gives the connection up, logs `connection lost: no word from Slack, and no answer to a
  ping`, and reconnects the way it does after any lost connection, catch-up included.

Not in this change: telling callers how long the door has heard nothing while connected.
