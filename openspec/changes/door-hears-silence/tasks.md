# Tasks

## 1. The socket (`door`)

- [x] 1.1 Dial the WebSocket's TCP connection with connect, read and write timeouts, and time out the connection-URL request (A connection that goes silent is given up)
- [x] 1.2 On a read that times out, ping once; on a second in a row, give the connection up; tests against a local WebSocket server that never answers, and one that answers each ping (A connection that goes silent is given up)
