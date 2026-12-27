## Decisions

- Decided (Dax, ikigai-slack 501, 2026-12-27): ikigai-core 0.4.2 plans as= only for Meta, so the file source drives select_transreptor itself, as ikigai-sparql's loader does.
- The file source names no type but the one asked: it asks the kernel for any edge from the indexed type, so a later transreptor works without touching it.
