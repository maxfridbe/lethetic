# lethetic TODO (found while driving it on deepthought)

| # | Issue | Repro | Severity |
|---|---|---|---|
| 1 | `lethetic --version` / `--help` are rejected ("unknown argument") | `lethetic --version` | low, FIXED |
| 2 | Build needs python3 + node + tsc 7.0.2 installed globally besides Rust (embedded web UI); no prebuilt-asset path | `cargo build --release --bin lethetic` on a host without them | low (documented) |
| 3 | `cargo test --release --lib` crashes rustc with SIGSEGV (stack) in the container | `cargo test --release --lib` | low (workaround: RUST_MIN_STACK) |
| 4 | nextcuda `/v1/models` has no context-length field; context must be hand-set in config (we use 32768, matches nextcuda `ctx`) | see config | low |

## Fixed / Added (branch deepthought-fixes)

- **watchers** (feature): `watchers:` section in the trusted global config.yml. Entries list `events` and an argv `command` that receives each event as one JSON line on stdin. Async (per-watcher bounded queue + worker thread, drops on overflow, kills after `timeout_secs`), no streaming-token events, tool args truncated/redacted, tool results reduced to size (excerpt on error only). Project-level configs cannot define watchers (they run commands). Docs: docs/native-reference.md "Watchers". Why: lets the supervisor see lethetic activity on the agent bus (`~/.config/lethetic/watchers/bus.sh`). `approval_needed` not implemented yet.
| 5 | Input-box keystrokes typed (e.g. 'A' for Always Allow) while no approval dialog is pending land in the prompt buffer; no way to clear except backspace | tmux send-keys A while model is thinking | low |
| 6 | Every read_file asks for approval; "Always Allow" is per-tool-session only and tool dialog blocks unattended runs | start TUI, ask it to read a file | medium (needs auto-approve option for driven runs) |
| 7 | Compaction/trim never touches the active request and ignores the system prompt in the budget: a long tool-using turn overflowed the window (prompt 35711 > 32768) and the request failed 3x with a 500 | 32K server, multi-step build/fix task | SHOWSTOPPER, fixed (see below) |
| 8 | Token estimator (4 chars/token) undercounts code ~7% vs server (33.3k est vs 35.7k real) | same | medium, FIXED (estimate now 3.7 bytes/token) |
| 9 | Status bar tg: shows 19-30 tok/s for local qwen4 while the server does ~100 tok/s | see status bar | low (maybe prefill-inclusive) |
| 10 | WFE controller token changes on every restart; --wfe-auth-token-file needs explicit tls cert+key too, so a stable token with generated cert is impossible | restart lethetic --wfe-remote-control | low |

- **context trim fix** (TODO #7): `ContextManager::trim_context` now subtracts the system prompt from the usable budget and, when the active request alone is over budget, elides the oldest large tool outputs / tool-call string arguments (keeping the newest 6 messages). Why: a single long tool-using turn overflowed the 32K window and the request failed. Context tests (28) pass.

- **apply_patch without `patch` binary** (TODO #11, showstopper on Fedora atomic): the tool already computes the exact new file content, so it now writes it in-process (temp file + rename, perms kept) instead of piping a diff to an external `patch`. Test added. Why: `patch` is absent on the host and qwen4 kept retrying.
- **`compact_at_percent`** config key (10-100, default 100 = unchanged): history trimming/compaction starts at this percent of the context window. Documented in docs/native-reference.md. Configured to 80 on deepthought (context_size 524288).
| 11 | apply_patch required external 'patch' binary (absent on Fedora atomic) | apply_patch on host without patch | SHOWSTOPPER, fixed |

- **multiple tool calls per turn** (user directive, showstopper "Provider returned 2 tool calls ... requires exactly one"): `tool_calls: sequential` already existed (runs calls in order, one approval each, one result per call, unrun calls get error results; tests exist: sequential_batch_runs_every_call_before_asking_the_model_again, stopping_mid_batch...). Changed the default from `single` to `sequential` (src/tool_call_mode.rs), set it explicitly in ~/.config/lethetic/config.yml, pinned the old rejection test to `single`. Headless `--command` still requires one call (src/headless.rs:188) - not changed. System prompt already adapts its one-call rule to the mode.
- **persistent WFE controller token** (feature): generated-TLS launches persist the token in ~/.config/lethetic/wfe/controller.token and reuse it ("same as last launch"); `--rc-new-key` rotates. Cert was already persisted per IP. Docs: docs/web-remote-control.md. Test updated (token now equal across launches).
| 12 | Keystrokes typed right after startup (before the TUI is ready) are interpreted by the palette/session UI: my step prompt triggered a session compaction popup instead of a chat message | send-keys prompt <30s after restart | low; MITIGATED: `--new-session` skips the session manager (verified: starts straight in chat) and agentmode needs no keys |

- **WFE: favicon + reload-safe auth** (user bugs): (1) favicon: new embedded asset `favicon.svg` (from res/lethetic-mark.svg) linked from index.html; allowed in the asset manifest and served as image/svg+xml (a `data:` href is rejected by the asset verifier). (2) Reload lost auth because the fragment was stripped and nothing was stored. Now the token is kept in localStorage and re-authentication sends an HMAC-SHA256 proof (salt, time, HMAC over salt.time.origin; +/-60 s, replay-cache) via WebCrypto; server side in src/wfe/security.rs (`verify_controller_proof`, `ProofReplayCache`, own `hmac_sha256` + RFC 4231 test) and src/wfe/server.rs (`/auth` accepts `proof` or legacy `token`). Stored token cleared on rejection (e.g. after --rc-new-key). Tests: RFC vector, valid, replayed salt, stale time, wrong key, wrong origin. Verified live with curl: valid 204, replay 401, wrong key 401, stale 401, favicon 200. Not tested in a real browser (no headless browser available here); docs: web-remote-control.md.

- **auto_approve** config key (feature): approves all tool calls without prompt; global config only, cleared for project configs; default false. Why: "Always Allow" is lost on every restart/session transition, which blocks unattended qwen4 runs. (TODO #6)
| 13 | rustc SIGSEGVs (LLVM stack) intermittently on release builds of the bin/tests in the container; RUST_MIN_STACK=268435456 makes it pass | cargo build --release in rust:1.98 container | low (build env); MITIGATED: scripts/build-in-podman.sh sets RUST_MIN_STACK, jobs=4 and retries; root cause (LLVM stack in this image) not fixed |

- **user image attachments** (feature, commit "User image attachments..."): src/images.rs (prepare/resize, store by reference under .lethetic/images, marker parse, token estimate, omit, clipboard via wl-paste/xclip); context/api.rs turns markers into image_url parts; estimator counts image tokens; trim_context omits old images first; TUI `/image <path>`, `/paste-image`, Ctrl+V; WFE `POST /upload-image` + composer Attach/paste/drop/chips. Verified: unit tests (3), live curl of /upload-image (auth, no-cookie 401, garbage 400), TUI `/image` + qwen4 correctly read text out of a screenshot. NOT browser-tested (no WebGL-capable headless browser; the Attach UI is compiled but unseen). Thumbnail in the chat transcript mirror is not implemented (the user message shows the marker text); server "no vision tower" errors surface as ordinary provider errors (untested).

- **auto_approve deny-list** (safety, supervisor request): src/auto_approve.rs. With auto_approve on, shell commands/file tools matching destructive patterns (sudo, systemctl, git reset --hard/clean/push, podman rm/system..., rm -r outside project, ~/.config, ~/.ssh, nextcuda, ...) fall back to the manual approval prompt; `auto_approve_deny` adds regexes. Heuristic only (e.g. a script written by the model and then executed is not inspected); real containment would need running shell commands inside podman isolation, which lethetic offers only for Python, not for run_shell_command (safety gap, TODO). Tests: allow normal build commands, block 17 destructive ones, file tools outside project.
| 14 | Watcher turn_end summaries began with raw <think> text (the TUI/WFE render thinking separately; only the watcher event leaked it); fixed in watchers.rs (strip think blocks), covered by a unit test | watcher on a reasoning model | low, fixed |
| 15 | After tmux send-keys of a ~2 KB prompt followed 1 s later by Enter, the text stayed in the input unsent (Enter swallowed); a second Enter submitted it. Possibly input handling while the UI re-renders | send-keys -l <2KB text>; send-keys Enter | low; NOT REPRODUCED later, tmux driving replaced by --agentmode which has no keystrokes |

- **--version / -V, --help** (TODO #1): `lethetic --version` prints `lethetic <version>`; help lists the new flags. Verified live.
- **--agentmode [DIR]** (feature): FIFO NDJSON controller, hello/hello_ack, ping/pong, replay after reconnect; docs/agentmode.md, scripts/agentclient.py, tests/agentmode_test.py (11/11 live checks).
- **--config FILE** (feature): alternate config file; `config*.yml` beside the global config are trusted like the global one (watchers/auto_approve honoured).
- **token estimator** (TODO #8): 3.7 bytes/token instead of 4.
- **scripts/build-in-podman.sh** (TODO #13 mitigation).

## nextcuda observations (not lethetic bugs, not to be fixed here)

| # | Observation |
|---|---|
| N1 | First request after switching between registry entries (`qwen4-35b-a3b-atx35-16g` <-> `-256k`) returned HTTP 500 once, then worked. Seen by the supervisor; I did not reproduce it. |

- **restate_task** (feature, supervisor request): see docs/agentmode.md "Task restatement". New tool + pinned contract (`system_prompt::with_contract_section`). Not verified: that the pinned contract survives a real compaction (new-session path); it is part of the saved session system prompt, but I did not force a compaction.
- **default system prompt rewritten** (src/system_prompt.rs): removed the "KEEP TASKS.MD" rule (it contradicted users who forbid tasks.md) and the mandatory "Root Cause / Proposed Changes" output format (the model emitted "Root Cause: N/A" for trivial requests); added verify-before-done, honesty, obey-prohibitions, restate-first. `LETHETIC_PROMPT_FILE` env var overrides the template (used by tests/prompt-eval).

| 16 | Secrets can reach the transcript: the model can `cat`/`grep` config files holding keys (config.yml, serve.json, wfe/controller.token) and the output is stored in the session, shown in WFE (WFE redacts recognised credentials in its projection) and sent back to the provider | ask the model to cat ~/.config/lethetic/config.yml | medium. Partial mitigation exists: auto_approve deny-list sends ~/.config, ~/.ssh and nextcuda paths to manual approval. Not done: output-side redaction of tool results before they enter context. |

| 17 | `read_file` on a FIFO blocked a tokio worker forever (uncancellable). Found by the prompt eval: the model listed `.lethetic/` and read `.lethetic/agent/in`, which also stole agentmode input. Fixed: `storage::native::read_path` refuses non-regular files. | ask the model to read a FIFO | medium, fixed (needs rebuild + live check) |

| 18 | With `auto_approve` (or Always Allow) on, `ask_the_user` was auto-dispatched at turn end: the tool "ran" immediately (returning its own question text) and the model continued without waiting for the human. `restate_task` inherited the same bug, so the first prompt-eval's restatement "confirmations" and corrections were plain user messages and no contract was ever pinned. Fixed: `tool_call_auto_approved` is false for `ask_the_user` and `restate_task`. Found when driving the real PictureFrame run. | auto_approve: true; model calls ask_the_user | HIGH, fixed |
