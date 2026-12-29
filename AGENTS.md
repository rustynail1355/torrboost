# TorrServer Boost: for AI agents

**Installing, configuring or repairing the server?** Start with [rust/docs/llms.txt](rust/docs/llms.txt), then read the manual: [English](rust/docs/manual.md), [Russian](rust/docs/manual.ru.md). An installed server carries the same text for its own version: `http://SERVER:8090/llms.txt`, `http://SERVER:8090/manual.md`, or `torrserver --manual` when it does not start.

**Changing the code?** Read [rust/README.md](rust/README.md) (in Russian): layout, build, tests, rules.

- A new or changed setting is not finished until both manuals in `rust/docs` describe it: the test `manual_is_true` in `rust/crates/conf` fails otherwise. The machine-written line under each heading is produced by `MANUAL_FIX=1 cargo test -p ts-conf manual`.
- `rust/docs/manual.md`, `rust/docs/manual.ru.md` and `rust/docs/llms.txt` are the only source of the manual: the web page, the server addresses and GitHub show these same files.
