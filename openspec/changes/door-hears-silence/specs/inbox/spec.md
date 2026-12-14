## ADDED Requirements

### Requirement: A connection that goes silent is given up

The door SHALL NOT wait without limit on Slack: the request for a connection, the connect, the
handshakes, and each read and write on the connection MUST time out. When the connection has
carried no frame from Slack for 25 seconds the door MUST send a ping, and when a further 25
seconds carry no frame it MUST give the connection up and reconnect as it does after any lost
connection. A frame of any kind, a pong included, counts as word from Slack.

#### Scenario: The other end is gone and nothing says so

- **WHEN** the door's connection stays open but carries no frame, and its ping goes unanswered
- **THEN** within a minute the door logs the connection as lost and opens a new one, and what was said meanwhile is caught up

#### Scenario: A quiet channel

- **WHEN** nobody speaks for an hour and Slack answers each ping
- **THEN** the door keeps the connection
