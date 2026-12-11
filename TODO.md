# lethetic TODO (found while driving it on deepthought)

| # | Issue | Repro | Severity |
|---|---|---|---|
| 1 | `lethetic --version` / `--help` are rejected ("unknown argument") | `lethetic --version` | low |
| 2 | Build needs python3 + node + tsc 7.0.2 installed globally besides Rust (embedded web UI); no prebuilt-asset path | `cargo build --release --bin lethetic` on a host without them | low (documented) |
| 3 | `cargo test --release --lib` crashes rustc with SIGSEGV (stack) in the container | `cargo test --release --lib` | low (workaround: RUST_MIN_STACK) |
| 4 | nextcuda `/v1/models` has no context-length field; context must be hand-set in config (we use 32768, matches nextcuda `ctx`) | see config | low |

## Fixed / Added (branch deepthought-fixes)

- **watchers** (feature): `watchers:` section in the trusted global config.yml. Entries list `events` and an argv `command` that receives each event as one JSON line on stdin. Async (per-watcher bounded queue + worker thread, drops on overflow, kills after `timeout_secs`), no streaming-token events, tool args truncated/redacted, tool results reduced to size (excerpt on error only). Project-level configs cannot define watchers (they run commands). Docs: docs/native-reference.md "Watchers". Why: lets the supervisor see lethetic activity on the agent bus (`~/.config/lethetic/watchers/bus.sh`). `approval_needed` not implemented yet.
