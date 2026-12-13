# Native application reference

[← README](../README.md) · [Browser and embedding guide](../integration.md)

Configuration, model connections, tools, runtime behavior and testing for the
native Lethetic application. Start with the [native quick start](../README.md#native-application).

## Browser controller

Expose the same chat to a browser with `--rc` (or `-rc`):

```bash
lethetic --rc                     # interactive: pick address, port, auth, files, surface
lethetic --rc 127.0.0.1           # this machine only, default port 11223, private token URL
lethetic --rc brainiac:9443       # a lowercase host name or IP owned by this machine
lethetic --rc 10.0.0.5 --rc-open  # no token: everyone who can reach the address gets control
lethetic --rc brainiac --rc-files # also share the launch directory read-only (Linux)
lethetic --rc brainiac --rc-only  # browser only, never enters the terminal UI
```

You can also start it later from **Ctrl+P → Remote Control: start**, which asks the same questions in a dialog and keeps the running session. Bare `--rc` lists this machine's loopback, interface, and host-name identities and asks how to bind; it prints the equivalent flags before starting. Every form uses exact-identity HTTPS with a generated certificate whose sole SAN is the chosen IP or DNS name, and by default a fresh process token protects the browser controller. Verify the printed fingerprint and keep the capability URL private. The first Enter acknowledges the displayed controller information and activates the browser-side actor while the terminal remains ordinary; press Enter later to enter the TUI of the same running actor.

`--rc-only` requires `--rc`, conflicts with `--command`, and runs as a browser-only foreground process rather than daemonizing. Once started it ignores Unix SIGHUP and keeps running with zero browser clients. `--rc-open` keeps HTTPS but **does not authenticate the controller**: Lethetic prints a pre-bind warning and requires an Enter acknowledgement; restrict every printed address with host firewall and VPN ACLs. `--rc-files` shares only the fixed launch directory and its descendants read-only; protected control/credential files, links, mounts and special files are excluded, and in `--rc-open` mode every reachable peer can view them. The Files pane's **Changes** tab shows a git diff against `HEAD` in Monaco, side by side or inline, with `+added −removed` counts beside every changed file and folder. Bring your own TLS with `--rc-tls-cert`/`--rc-tls-key` plus `--rc-token-file` or `--rc-open`.

The long spellings still work: `--wfe-remote-control <HTTPS_URL>`, `--wfe-files localonly`, `--wfe-disable-authtoken`, `--service`, `--wfe-tls-cert`, `--wfe-tls-key`, `--wfe-auth-token-file`. See [`docs/web-remote-control.md`](web-remote-control.md) for the complete flag matrix, threat model, protocol, build, and recovery details.

The protocol-v6 browser UI uses canonical `H`/`T`/`C`/`D` palette accelerators from its noneditable command list, a persistent wide right-hand Debugger or focus-trapped narrow drawer, bounded browser-safe operational diagnostics, and complete application/transport status in two horizontally scrollable bottom rows. Podman status includes only validated retained or active-transient operational names—never raw container/image IDs. Exact loss metadata explains filtering, redaction, fixed-size truncation, and invalid-source replacement without inferring loss from displayed text.

---

## Native .NET-only mode

Use `lethetic --dotnet-only` for a persistent C# runspace inside rootless Podman using the Python-only isolated policy, with no host .NET SDK dependency. It works in the terminal, headless commands, and the same remote controller (`lethetic -rc 127.0.0.1 --dotnet-only`). See [setup, namespaces, files, limits, and container isolation](dotnet-native.md).

## Model servers

Lethetic is a client: it does not install or run model servers. Point `model_servers` in `config.yml` at anything it speaks:

- **OpenAI-compatible chat completions**: llama.cpp `llama-server` (or a router in front of several), vLLM, OpenRouter, Azure, and similar.
- **Anthropic Messages via `claude-code-proxy`**: Codex/ChatGPT subscription models such as gpt-5.6-sol and gpt-6-astra (see below).

Each entry picks its `parser` dialect and `kind`; the model picker lists every configured connection and shows unreachable ones as offline.

---

## Configuration

### Location priority

Lethetic selects its primary model configuration from:

1. `./config.yml` (checked first)
2. `~/.config/lethetic/config.yml`

A sibling `config.local.yml` overlays the selected file for machine-specific endpoints or keys (entries merge by `name`). Lethetic also keeps two small state files it writes itself, so the hand-edited config is never rewritten:

- `.lethetic/last_model.json` in each working directory: the model last selected there, re-activated at startup.
- `~/.config/lethetic/saved_models.yml`: models added from the model picker's catalog scan, plus their catalog list prices, merged into each connection's `models` list at startup.

Python-mode settings use separate managed sidecars so the TUI never rewrites model configuration or secrets:

1. `~/.config/lethetic/python-mode.yml`
2. `<workspace>/.lethetic/python-mode.yml` (overrides global)
3. A one-time in-memory selection (current chat only)
4. A literal Python CLI flag (immutable for this process; overrides all above)

### Example `config.yml`

```yaml
server_url: http://brainiac-nvidia:7210/v1/responses
model: Gemma-4-26B-TurboQuant-262k
context_size: 262144
theme: Default
tool_calls: single        # or sequential: several tool calls per model turn
background_tasks: notify  # or poll / off
provider_retries: 2       # automatic retries of a failed model request; 0 disables

model_servers:
  - id: local-gemma
    name: Gemma 4 26B
    kind: open_ai_chat_completions
    url: http://brainiac-nvidia:7210/v1/responses
    model: Gemma-4-26B-TurboQuant-262k
    parser: gemma4

  - id: local-qwen
    name: Qwen3 27B
    kind: open_ai_chat_completions
    url: http://brainiac-nvidia:7211/v1/responses
    model: Qwen3-27B-Q5
    parser: qwen3
    provider_retries: 4       # this server restarts often; overrides the global count

  - id: local-claude-code-proxy
    name: Claude Code Proxy (Local)
    kind: claude_code_proxy
    url: http://127.0.0.1:18765
    model: gpt-5.6-sol
    parser: default
    api_key: claudecodex-local # non-secret placeholder
    context_size: 262144 # legacy fallback for unlisted discovered models
    context_limits:
      applies_to_models: [gpt-5.6-sol]
      total_context_tokens: 1050000
      maximum_input_tokens: 922000
      maximum_output_tokens: 128000
      request_output_tokens: 24576
      lethetic_input_budget_tokens: 900000
    thinking: true
    extra_body:
      output_config:
        effort: max
```

`auto_approve: true` (default false; honored only in the trusted global config, never from a project config) approves tool calls without a prompt, except calls that match a built-in heuristic deny-list, which still ask: `sudo`/`rpm-ostree`/`dnf`, `systemctl`, destructive git (`reset --hard`, `clean`, `push`, `rebase`, ...), `podman`/`docker` state changes (`rm`, `rmi`, `system`, ... but not `run --rm`), `rm -r` with a target outside the project, disk tools, `kill`/`pkill`, recursive `chmod`/`chown`, `curl | sh`, any mention of `.ssh`, `.config`, `.bashrc`, `nextcuda`, `/etc/` etc., and file-writing tools aimed outside the project. `auto_approve_deny: [regex, ...]` adds your own patterns. This is a heuristic, not a sandbox; use isolation profiles for containment.

`record_tokens: true` (default false) records every streamed delta, with its timestamp and kind, to the session's `tokens.jsonl` for the `playback` diagnostic (see "Diagnostic tools"). Lines are buffered and written at most every 2 s and once when the reply ends, never per token. While a reply streams, the whole session is checkpointed at most every 5 s.

`auto_continue: true|false` (default: on when `auto_approve` is on or lethetic runs with `--agentmode`, off otherwise) and `auto_continue_max: 3` (default 3; 0 turns it off) handle a model that stops mid-task: a turn ends with no tool call, a pending or in-progress todo is still open, and the visible reply (thinking excluded) is empty, ends with `:` or `…`/`...`, or is short (<= 400 characters) with a sentence starting "Let me", "Now I'll", "Next,", "Continuing", "Now rebuild", "I'll now", "Running", "Rebuilding", "Proceeding" and similar. lethetic then appends one user message starting with `[lethetic auto-continue] (n/max)` ("You stopped without calling a tool. Continue with the next step now by calling the appropriate tool. If you are finished, give the final answer in the required format.") and asks again. It never continues a reply that ends with `?`, a final answer containing `Changed:`/`Verified:`, a turn with any tool call (including `ask_the_user`/`restate_task`), or a turn the user cancelled. A reply cut off by the loop detector is continued too (open todos, same limit), with a message telling the model not to repeat its plan. A turn with tool calls and every new user prompt reset the count; after `auto_continue_max` continuations in a row lethetic stops normally and says so (TUI stop reason, a transcript line, and the `auto_continue_gave_up` event). The message is only appended (the announcement stays as the model sent it), so the prompt cache keeps the whole history. Both the TUI/agentmode loop and headless runs (`--command`, sub-agents) use it; headless runs have no agentmode, so there it is on only with `auto_approve` or `auto_continue: true`.

### Verified steps

A todo item can carry a `check`: a shell command that exits 0 only when the item is done. When the model marks the item `completed`, lethetic runs the check itself (in the working directory, at most `check_timeout_secs`, default 1800). On exit 0 the item becomes `verified`; otherwise it goes back to `in_progress` and the model gets the output. `completed` without a check stays what it is: a claim.

Rules the model cannot get around through `todowrite`: only lethetic sets `verified`; a check is fixed once work on its item has started (also when the item is moved back to pending); an unfinished item with a check can be cancelled but not left out; a check that always succeeds (`true`, `... || true`, a plain `echo`) is refused. Checks are screened by `auto_approve_deny` like shell commands. What this does not cover: a model that edits the script its check runs. That is the reviewer's job.

`review_step(todo_id)` gives a started or completed item to an independent reviewer: a separate agent with read-only tools (read, list, search) that sees the confirmed contract, what the user said, the item with its notes, the check output and the diff since the item was started, but not the conversation. Its last line decides: `VERDICT: PASS` makes the item `verified`, `VERDICT: FAIL` reopens it with the findings, no verdict leaves it unverified. A failing check is reported without asking the reviewer. `review_model: ID` (and `review_server: ID`, a configured model server) selects another model; default is the session's own.

Steps that change the screen: "it compiles" or a passing test does not verify them. An item counts as one when the model set `visual` on it or when files that draw something changed since it was started (`.css`, `.html`, `.tsx`, ..., or source files with a word like `ui`, `view`, `screen`, `widget` in the path; tests and docs excluded). When it is completed, lethetic runs its check, then starts the review by itself. The item must name `screenshots` (up to 6 image files); each has to be readable and newer than the last change to those files. The reviewer gets the pictures with its first message and can open them again with `process_image`. If the app cannot be run, `no_screenshots` holds the reason, which the reviewer judges and the proof line repeats. After three rejections the item is no longer reviewed automatically and stays unverified. `review_screen_steps: false` turns this off.

`notes` are required (at least 100 characters) to finish an item while others are open and `fresh_session_per_step` is on: the next session sees only them.

`fresh_session_per_step: true|false` (default true): when an item becomes `verified` and others are open, the next one starts in a new session. Its first message starts with `[lethetic step handoff]` and holds the user's messages, the finished items with proof and `notes`, the files changed, the places looked up outside the project in earlier steps (library sources; the last 40, each with the first line found) and the next item. The system prompt with the confirmed contract is unchanged, so the server's prompt cache still covers it. The old session is saved and can be resumed. It is skipped while a background task runs. If the new session cannot be created, work goes on in the old one.

### Repeated calls

When the same tool call (ignoring `description`, `tool_call_id`, `todo_id`) returned the same result three times in a row and nothing has happened since that could change it (a successful edit, or a command with a new result), the next one is not run: the model gets the known result and is told so. Durations in the output are ignored when comparing. After three refusals with no other tool run in between, the turn ends and `repeat_stopped` is sent. Never refused: `background_task`, commands containing `sleep`, `wait` or `watch`, and calls whose last run is over 2 minutes ago. A new user prompt starts the count again. Sub-agents and `--command` runs follow the same rule; there a stop is an error.

`compact_at_percent: 80` (10-100, default 100) is the history budget: when history reaches that percent of the context window (applies to `context_size` and `context_limits` budgets) it is compacted. `compact_target_percent: 55` (10-95, default 55; kept below 90% of the budget) is where a compaction brings it down to. Between the two marks nothing already sent is ever rewritten, so a local server with a prefix cache (nextcuda, llama.cpp) reuses the whole processed prompt and reads only the new tail; each compaction costs one full re-read, once per (budget - target) of growth.

`replay_thinking: true|false` (default: on for servers with `parser: qwen3`, off otherwise; Chat Completions only) sends the model's earlier reasoning back as `reasoning_content`. Without it a model that reasons before each tool call does not see what it decided one call ago and works it out again. Reasoning may take a quarter of the history budget; beyond that the oldest is left out, down to half of it at once, so the prompt prefix changes rarely. The server must render `reasoning_content` of past turns (nextcuda does for Qwen).

A compaction, in order: omits old images; shortens tool results older than the newest six to their first and last 20 lines (in the stored transcript, once); and, if history is still above the target, drops whole old turns (cut only at a user message, so a tool call is never separated from its result; the latest user turn is never dropped), leaving one system note `[lethetic compaction] N earlier messages were dropped ...`. A resumed session above the target is compacted once on load.

Cached files (`<latest_files>`, `<active_file>`), the todo list and background tasks change from request to request, so they are sent in one trailing user message, `<working_context>`, after the last real message; the user's own messages are sent as typed. At most 16 KiB of cached file text is repeated there, because that message is never in the server's prompt cache; a larger file is only named, with a hint to use `read_file_lines`. A working-directory change is sent in place as a `[System note]` user message instead of being added to the system message.

Each request appends a line to the session's `cache.jsonl` (`prompt_tokens`, `cached_tokens` as reported by the server, `estimated_tokens`, and `common_prefix` / `previous_history` / `prefix_stable` / `first_changed` / `prefix_hash`: whether every message of the previous request reappeared byte for byte). `prefix_stable: false` outside a compaction means something rewrote old messages and the server had to re-read them.

`context_size` remains the backward-compatible input/history budget for models without exact metadata. `context_limits` applies only to an exact listed model ID; discovered models that are not listed use the legacy fallback instead of inheriting Sol's limits. Lethetic re-trims the active conversation immediately when switching to a smaller input budget.

`extra_body` may contain provider extension fields such as `output_config`, but it must be an object and cannot override host-owned request fields: `model`, `messages`, `system`, `max_tokens`, `max_completion_tokens`, `stream`, `stream_options`, `tools`, `tool_choice`, `parallel_tool_calls`, `functions`, `function_call`, `mcp_servers`, `n`, or `thinking`. Lethetic rejects these keys in both the active config and every model-server entry before provider I/O.

### `parser` dialect

Each `model_servers` entry has a `parser` field that controls two things:

| `parser` | Initial state | Tool call format |
|---|---|---|
| `gemma4` (default) | Thought block | `<\|"\|>string<\|"\|>` asymmetric markers |
| `qwen3` / `default` | Text | Standard JSON strings |

The system prompt's **Tool call format** section is automatically tailored to the active model — Qwen3 receives plain JSON instructions; Gemma4 receives the asymmetric marker instructions. Switching models via the palette reloads the parser and context.

### Connection kinds

`kind` is independent from the model/parser and defaults to `open_ai_chat_completions` for old configuration files.

| `kind` | Protocol | Tool behavior |
|---|---|---|
| `open_ai_chat_completions` | OpenAI Chat Completions through `gemma-chat` | Existing structured or marker-based calls |
| `claude_code_proxy` | Native Anthropic Messages at `/v1/messages` | Native `tool_use`/`tool_result`, signed thinking replay |

Stable `id` values distinguish connections even when they share a URL. Legacy entries fall back to `name`.

### Attaching to `claude-code-proxy`

Lethetic connects to an already-running proxy; it never starts, stops, authorizes, or reads OAuth credentials from it. For the bundled local entry:

- Listener: `http://127.0.0.1:18765`
- Model discovery: `GET /v1/models`
- Messages: `POST /v1/messages`
- Default model: `gpt-5.6-sol`
- Official limits: 1,050,000 total context, 922,000 maximum input, 128,000 maximum output
- Lethetic request output: 24,576; conservative input/history budget: 900,000
- Placeholder bearer token: `claudecodex-local` (not an OAuth secret)

Start and authorize `claude-code-proxy` separately, then choose **Ctrl+P → Models → Claude Code Proxy**. Connection errors remain visibly offline instead of silently switching providers.

### Cost: reported charges and estimates

When a provider reports the actual charge (OpenRouter sends `usage.cost` on every response), Lethetic shows it as **cost** and uses it for turn and session totals. Otherwise it estimates from a price table:

- a connection's structured `pricing` block for the exact model, or
- the list price captured when you scan that connection's catalog in the model picker (OpenRouter publishes per-token prices).

Estimates are labelled **EST API-eq**. Structured `pricing` is scoped to exact model IDs. The bundled `gpt-5.6-sol` entry uses the rates effective 2026-08-25 (promotional validity currently documented through 2026-11-21): uncached input `$4.00/M`, cached-read input `$0.40/M`, cache creation/write `$5.00/M`, and output `$20.00/M`. Each provider request above 272,000 input tokens is priced with input ×2 and output ×1.5 before requests are summed. Lethetic preserves provider cache categories, records every tool continuation idempotently, and shows latest logical-turn plus cumulative chat-session estimates. `*` marks incomplete/unpriced usage and `†` marks stale pricing. These are API-equivalent estimates only—not actual OAuth/Codex subscription, credit, or invoice charges.

---

## Image attachments

Attach images to the next prompt (the model must have vision, e.g. nextcuda with its projector):

- **TUI:** `/image <path>` attaches a file; **Ctrl+V** (or `/paste-image`) attaches the host clipboard image via `wl-paste --type image/png` or `xclip -selection clipboard -t image/png -o` (a terminal cannot deliver image bytes; without either tool a message says so). The status line shows `[image: WxH] attached`.
- **Browser (WFE):** the composer has an **Attach** button, accepts a pasted image (Ctrl+V) and drag-and-drop, shows a removable thumbnail chip, and uploads via `POST /upload-image` (same origin + session cookie as the WebSocket; 10 MB cap; png/jpeg/webp/gif).

Images are resized (long edge <= 1024), stored as PNG under `.lethetic/images/` and referenced in the message text by `[[lethetic-image:<path>|<w>x<h>]]` (not inline base64 in the transcript). Requests send them as OpenAI `image_url` data URIs. The context estimator counts `ceil(w/32)*ceil(h/32)` tokens per image, and when the history must shrink old images are replaced with `[image omitted]` before any message is dropped.

## Watchers

A watcher streams lethetic's activity to an external command (for example to
publish progress to a message bus). Watchers are configured in the trusted
global `~/.config/lethetic/config.yml` only; a project `config.yml` cannot define
them because a watcher runs a command.

```yaml
watchers:
  - name: bus
    events: [turn_start, turn_end, tool_call, tool_result, error]  # omit for all (also: auto_continue, auto_continue_gave_up, approval_needed, approval_reminder, question, question_reminder, repeat_stopped, step_session)
    command: ["~/.config/lethetic/watchers/bus.sh"]               # argv, no shell
    timeout_secs: 10                                               # default 10
```

Each event is written as one JSON line to the command's stdin, for example
`{"event":"tool_call","ts":1765000000,"data":{"name":"shell","args":"{\"command\":\"ls\"}"}}`.

| Event | `data` |
|---|---|
| `turn_start` | `model` |
| `turn_end` | `stop_reason`, `completion_tokens`, `prompt_tokens`, `cached_tokens`, `prefix_stable`, `tool_calls`, `secs`, `summary` (first ~200 chars of the reply) |
| `tool_call` | `name`, `args` (truncated; keys containing token/secret/password/api_key are redacted) |
| `tool_result` | `name`, `ok`, `bytes` (and a short `excerpt` on error only) |
| `error` | `message` (truncated) |
| `auto_continue` | `count`, `max`, `reason` (`unfinished_stop`, `intent_text` or `loop_cut`), `text` (the reply that stopped, ~300 chars): an automatic follow-up was sent |
| `auto_continue_gave_up` | `count`, `max`, `reason`, `text`: still no tool call after `max` follow-ups; the prompt ends normally |
| `approval_needed` | `tool`, `command` (in full, not redacted; the arguments for other tools), `rule` (why it was not approved automatically), `waiting_secs` |
| `approval_reminder` | the same, every `approval_reminder_secs` (default 300; 0 = off) until it is answered |
| `question`, `question_reminder` | `question`, `waiting_secs` |
| `repeat_stopped` | `tool`, `command`, `refusals`: the turn was ended because the model kept repeating one call |
| `step_session` | `step` (verified item), `session_id`, `previous_session_id` |

Delivery never blocks lethetic: each watcher has its own bounded queue and worker
thread, events are dropped when the queue is full, a command running longer than
`timeout_secs` is killed, and failures are ignored. Streaming tokens are not
emitted individually.

## Python-only Mode

See [`docs/python-isolation.md`](python-isolation.md) for the complete isolation, notebook-audit, todo-module, lifecycle, and troubleshooting reference.

Python-only mode is a tool profile, not a model connection. It works with either OpenAI-compatible servers or `claude-code-proxy`; General mode remains unchanged and does not expose Python.

The model receives exactly one tool:

| Tool | Behavior |
|---|---|
| `python` | Executes one notebook-style cell. Imports, variables, `_`, and `os.chdir()` persist for the active worker. Captures stdout/stderr, the final expression `repr`, and tracebacks. |

Task state remains host-backed at the `todos.json` record in `.lethetic/lethetic.db`, but Python-only mode accesses it through `import lethetic_todo` and the module's revision-checked `get()` / `set(...)` API. General mode may continue to use the legacy `todowrite` model tool.

For a resolved Python-only policy, Lethetic appends noneditable effective-policy guidance after the selected prompt template. It declares `python` as the only model tool; `lethetic_todo` is an imported host module and `lethetic-pkg` is an in-Python subprocess helper, not another model tool. Package-helper instructions appear only for the exact valid retained Podman/Nonlocal/read-write/session-package/no-extra-grant route. Every other or invalid policy explicitly advertises no Lethetic-managed package path. Operational runtime/container identities are never added to model context.

The built-in worker requires `python3` but not Jupyter/IPython. It has no interactive stdin or rich MIME display. Globals reset on a new/loaded chat, cancellation of an executing cell, worker crash, or policy/backend change; model switching preserves them.

Open **Ctrl+P → Agent Mode** to choose:

- **Host** — Python has the same files, environment, network, and subprocess rights as Lethetic. Each cell still uses the normal approval dialog.
- **Bubblewrap** — Linux namespace sandbox around the host Python installation.
- **Podman** — rootless container sandbox. None/Full use a transient read-only container; Public-packages mode uses the trusted local retained runtime image.

Sandbox setup explicitly chooses:

- Network **None**, **Public packages only; blocks host/LAN**, or **Full**. Full includes reachable localhost, LAN, VPN/local routes, and the Internet.
- Workspace **read-only** or **read/write**.
- Extra files/directories through a path picker, each **RO** or **RW**. Ordinary YAML/TUI-managed Public-packages mode forbids extra grants and requires a Lethetic-managed read/write workspace; the literal Nonlocal flag instead uses the externally owned launch cwd described below.
- Persistence: one-time, project sidecar, or global sidecar. Repository policy cannot enable the privileged retained package runtime.

Backends are probed with a real smoke launch. Missing or unusable runtimes fail closed with a reason: there is no Host/backend/network fallback and no automatic runtime installation. A Distrobox `podman` compatibility symlink is supported when it forwards to verified rootless host Podman. Podman container creation always uses `--pull=never`; an image pull is a separate explicit TUI action with its own confirmation.

For trust-boundary safety, a repository-controlled project policy cannot activate unrestricted Host execution or select the host Python executable. Use a one-time TUI choice or trusted global policy for Host; project policies may select sandboxed Python or General mode. Project sandbox policies inherit the trusted global/default executable.

Three mutually exclusive literal flags provide invocation-locked, non-persisted Podman profiles. Each shares the canonical launch cwd read/write at the same path and hides the real host `.lethetic` control directory behind an inaccessible nested tmpfs:

| Flag | Network | Lethetic-managed package path | Lifetime |
|---|---|---|---|
| `--python-only` / `--python-only isolated` | None | Unavailable | Transient |
| `--python-only nonlocal` | Constrained public HTTP(S) broker; direct network disabled | Explicit `lethetic-pkg`; per-chat layer | Retained, 14-day TTL |
| `--python-only permissive` | Full host/localhost/LAN/VPN/Internet reachability | Unavailable; no automatic install | Transient |

`--sandbox-python-only` is an alias of `--python-only`; the long spellings `--python-fully-isolated`, `--python-isolated-with-nonlocal-network`, and `--python-isolated-permissive` still work.

A literal flag is an immutable process-scoped constraint with higher precedence than chat, project, global, and model-server policy. It remains active across New Session, Resume/load, active-session replacement, context clearing, and model switching; chat transitions still detach the worker and reset notebook globals. TUI/WFE Agent Mode controls report the `cli_locked` source and cannot weaken the profile. Restart Lethetic without the literal flag to choose another Agent Mode.

Ordinary YAML/TUI-selected Nonlocal continues to use a Lethetic-owned managed workspace. See the full guide for exact mount identity, cleanup, and residual-risk semantics.

Every recognized Python attempt is audit-checkpointed in a standard nbformat 4.5 `python.ipynb` before approval or execution. Durable chats use `.lethetic/sessions/<session-id>/python.ipynb`; non-durable runs use `.lethetic/python-sessions/<run-uuid>/python.ipynb`. The notebook retains exact source and can contain secrets, so review it before sharing.

### Retained public-package mode

`--python-only nonlocal` is the literal invocation-locked CLI selection for the strict retained Podman route. The container still runs with `--network=none`; public HTTP/HTTPS package traffic crosses a typed Unix-socket broker that resolves and validates destinations outside the container. Direct public egress, host addresses, localhost, RFC1918/LAN, CGNAT and route-visible VPN/local routes, link-local, metadata, multicast, documentation/benchmark, transition, and reserved ranges are denied. Broker/DNS/route failures deny traffic rather than weakening the backend. A public service can still relay requests, and public-address VPN or NAT-hairpin destinations may be indistinguishable from ordinary public services.

The immutable OCI image is never pulled, committed, pushed, or replaced automatically. Each chat owns one named rootless Podman container and its writable native COW layer. The container is **stopped while detached**; installed packages survive Lethetic restart/resume, but Python globals reset. Successful resume/use refreshes a 14-day TTL. Startup and hourly in-process maintenance removes expired exact manifest-bound containers; there is no daemon, timer, `podman prune`, prefix deletion, or label-wide deletion. Runtime manifests record an explicit broker-layout attestation profile: schema-v2 containers are imported only after one complete frozen layout matches, and the superseded runtime-local layout is delete-only. **Ctrl+P → Delete Python runtime/packages** removes only the package layer and keeps source; deleting/wiping a chat removes its exact runtime first. WFE status may show the validated canonical retained name while active or inactive, or an active canonical transient name; Host/Bubblewrap, malformed/mismatched identities, inactive transients, and raw container/image IDs remain absent.

Model Python remains the invoking unprivileged UID with no capabilities. Missing distro packages can be requested only from Python through:

```text
lethetic-pkg refresh
lethetic-pkg install NAME...
```

The helper accepts strict package names and fixed `apt-get` arguments; options, URLs, paths, repository changes, and shell syntax are rejected. Existing None/Full modes do not gain automatic package installation. Signed repository packages may run maintainer scripts as namespaced container-root and can mutate that chat’s retained container layer.

A managed policy is a complete, versioned snapshot. For example:

```yaml
version: 2
tool_profile: python_only
python_runtime:
  target: sandbox
  python_executable: python3
  sandbox:
    backend: bubblewrap
    network: none
    workspace_access: read_write
    package_access: disabled
    grants:
      - path: /data/reference
        access: read_only
    podman_image: docker.io/library/python:3.13-slim
```

> The sandbox applies to the Python process, not Lethetic’s LLM HTTP transport. `lethetic_todo` uses only a typed host capability for the `todos.json` record in `.lethetic/lethetic.db`; it is not a filesystem, command, or network bridge. Namespace/container restrictions are not a VM and do not guarantee CPU, memory, time, or kernel isolation. Broad path grants and Full network reduce isolation.

Headless `--command` cannot open the policy wizard. Any effective retained Nonlocal policy, including a YAML/global selection, must choose one exact durable identity before provider work and use a positive timeout:

```bash
# Create; put --command last so the remaining text is the prompt.
lethetic --python-only nonlocal --new-session \
  --timeout-seconds 1800 --command "Build the project"

# Resume the printed UUID. Packages persist; Python globals start fresh.
lethetic --python-only nonlocal \
  --session-id 01234567-89ab-4def-8123-456789abcdef \
  --timeout-seconds 1800 --command "Continue"
```

Headless output prints the session, managed workspace, runtime, exact container, and audit identities plus latest-turn and cumulative-session **API-equivalent estimates**. A timeout exits nonzero. Estimates are not actual OAuth/Codex subscription or credit charges.

---

## Model Switcher

**Ctrl+P → Models** opens a panel that queries `/v1/models` through each configured connection kind and shows a combined list. Set `discover_models: false` on a `model_servers` entry to skip that probe and list only its configured `model`, or set `models: [id, …]` to keep only those IDs from discovery (the connection still shows as offline when the probe fails). Use these for catalog endpoints such as OpenRouter or the proxy's long model list. The active entry is matched by stable connection ID plus model ID and marked `▶`. Selecting a new entry:

- Switches the complete connection/model settings atomically
- Resets the stream parser to the new dialect
- Preserves the active Python runspace because the chat session did not change
- Updates the status bar with connection and model identity
- Remembers the choice for this working directory (`.lethetic/last_model.json`)

Press **s** on a row to scan that connection's full catalog: type to filter (several words must all match), Enter adds the model to the picker. Additions are stored in `~/.config/lethetic/saved_models.yml`; a scan also records catalog list prices for the models already in the picker.

For codex, one `claude_code_proxy` entry per reasoning effort (`extra_body.output_config.effort: max | high | medium`, each with its own `id`) gives effort choices in the same picker.

---

## Architecture

### gemma-chat library (`gemma-chat/`)

Standalone Rust library for OpenAI-compatible streaming over llama.cpp:

- **SSE parser** — `data:` line parsing from HTTP server-sent events
- **Stream parser** — converts raw SSE to typed events: `ReasoningDelta`, `TextDelta`, `ToolCallComplete`, `Done`
- **Client** — `stream_chat()` and `complete()` over `/v1/chat/completions`; model, token limit, key, thinking, and extra-body settings are grouped in `gemma_chat::ChatOptions`

```bash
cargo test -p gemma-chat -- --nocapture
```

### Provider transport (`src/transport/`)

Lethetic converts context and tool definitions into provider-neutral messages, then dispatches by `ConnectionKind`:

- `openai.rs` preserves the existing `gemma-chat` request/stream behavior.
- `anthropic.rs` implements native Messages requests, byte-safe SSE parsing, image blocks, native tool schemas, errors, usage, thinking/signature blocks, and `/v1/models` discovery for `claude-code-proxy`.

Provider-native assistant blocks are persisted in session JSON and replayed unchanged before a matching tool result, including signed/redacted thinking. Lethetic never logs proxy authorization headers.

### Stream parser (`src/parser.rs`)

Stateful chunk parser. Mode controls initial state and which token markers are recognised:

- **Gemma4**: starts in `Thought`; markers: `<|channel>thought`, `<channel|>`, `<|tool_call>`, `<|channel>text`
- **Qwen3 / default**: starts in `Text`; markers: `<think>`, `</think>`, `<tool_call>`

---

## Context Management

### Two-tier file cache

Files read or written during a session are tracked in two tiers:

- **active_files** — accessed ≤3 turns ago; injected as `<active_file>` immediately before the model turn (highest attention)
- **latest_files** — older; injected as `<latest_files>` before the system prompt (background context)

Files are always re-read from disk at context-build time. If a file was deleted or moved, the context shows `⚠ File was deleted or no longer exists on disk.`

### Token budget

Files are evicted (oldest first) when the total file token budget exceeds 35% of `context_size`. The prompt order is:

```
latest_files → system_prompt → messages → active_file → [model turn]
```

### Tool-call ids

Models that pick their own `tool_call_id` sometimes reuse one many turns later. Strict providers such as OpenRouter reject a conversation with two calls under one id, so a reused id is sent as `commit_fix-2`, `commit_fix-3`, … on both the call and its result. The saved transcript keeps the original ids, and the renaming is deterministic.

### Large tool output

Tool outputs > 20,000 chars are saved to `.lethetic/tool_responses/<id>.txt` and replaced in context with a truncation message and navigation hint. `read_file` is exempt — file content always goes into the cache regardless of size (up to 500k chars).

---

## Tools

All tools accept `tool_call_id` (unique string identifier) and `description` (short action summary).

### File System

| Tool | Description |
|---|---|
| `read_file` | Read a complete file with line numbers. Always placed in file cache — no truncation. |
| `read_file_lines` | Read a line range (start–end, inclusive). |
| `read_folder` | List files and subdirectories (non-recursive). |
| `write_file` | Create or overwrite a file. Parent dirs created automatically. |
| `edit` | Fuzzy-match file edit: tolerates whitespace drift. Three-tier matching: exact → normalized → similarity-scored. |
| `replace_text` | Replace an exact string occurrence. `replace_all: true` to replace every match. Error includes line numbers on multi-match. |
| `apply_patch` | Block-level replace via `old_content`/`new_content`. Uses `diffy` to generate a deterministic diff. |
| `glob` | ripgrep-based file pattern search (`**/*.ts`). Results sorted by mtime, capped at 200. |
| `search_text` | Regex search across files. Prefers `rg`; excludes `target/`, `.git/`, `node_modules/`. |

### Code Intelligence

| Tool | Description |
|---|---|
| `find_symbol` | Definition, references, or all-symbols scan via `rg` patterns. |
| `lsp` | Language Server Protocol: `goToDefinition`, `findReferences`, `hover`, `documentSymbol`, `workspaceSymbol`. Auto-installs missing server on first use. Falls back to `find_symbol` if unavailable. Supported: Rust (rust-analyzer), TypeScript (typescript-language-server), Python (pyright), Go (gopls), C/C++ (clangd), C# (csharp-ls), Lua. |

### Shell & Math

| Tool | Description |
|---|---|
| `run_shell_command` | Execute a bash command; output streamed to UI in real time. Requires approval. |
| `calculate` | Evaluate math: `sin(pi/2)`, `sqrt(9)`, `2^10`, `log(100,10)`. Powered by `meval`. |

### Python-only profile

| Tool | Description |
|---|---|
| `python` | Persistent notebook-style Python cell execution. Available only in Python-only mode; import `lethetic_todo` for revision-checked task state. |

All other model-originated tool names are rejected at dispatch in Python-only mode, even if a stale session or malformed prompt tries to call one.

### Web

| Tool | Description |
|---|---|
| `fetch_url` | Fetch a URL and convert to Markdown (default), plain text, or raw HTML. |
| `web_search` | DuckDuckGo search. `num_results` param (1–20, default 10). |

### Project & Tasks

| Tool | Description |
|---|---|
| `repo_overview` | Ecosystem detection, 2-level dir tree, README preview, entry points. |
| `todowrite` | Write a structured todo list (status + priority) to the `todos.json` record in `.lethetic/lethetic.db`. F9 shows it live in a right-hand pane. |
| `background_task` | Run a long command in the background and keep working: `start` returns an id (`bg1`…); `status`, `wait`, `output`, `stop`, `list` follow it. Progress comes from percentages in the output, a `progress_pattern` regex, or a growing `watch_path` (with optional `expected_bytes`). Full output is logged to `.lethetic/background/`. Not offered to headless sub-agents. |
| `skill` | Load an enabled skill's instructions by name (offered only when a skill is enabled). |
| `task` | Spawn an autonomous sub-agent with all tools except `task` and `ask_the_user`. 5-minute timeout; sub-agent progress streamed to parent UI. |

### Document & Vision *(requires `enable_image_processing_tool: true`)*

| Tool | Description |
|---|---|
| `get_pdf_text` | Extract full text layer from a PDF. |
| `process_image` | Analyze an image with vision. |
| `process_pdf_image` | Render a PDF page to image and analyze it. |

### Interaction

| Tool | Description |
|---|---|
| `ask_the_user` | Pause and ask the user a question. Response is injected back into context. |
| `summarize_content` | LLM summarization of a file or text. `prompt` required. |

---

## Engine Reliability

### Loop detection

Combined NGram + phrase-frequency watchdog (the default). Only model text/thought output is checked — tool results (compiler errors, stack traces) are excluded to prevent false positives. Block length is not capped by default, because long legitimate reasoning tripped a pure size limit; the **Combined + block limit** mode (Ctrl+P → Loop Detection cycles modes) adds a 10,000-character cap back.

- NGram window: 128 chars, threshold: 4 occurrences
- Phrase frequency: tracks self-correction phrases (`"Actually,"`, `"Wait,"`, etc.); 10 within the last 2,000 characters count as a loop
- On detection: auto-injects correction prompt; on persistent loop: hands control to user

### Background tasks

`background_task` starts a shell command in its own process group and returns at once. Each task records its elapsed time and when it last showed activity (output or watched-file growth), so a stalled task is visible; one idle for a minute is flagged "may be stalled".

- **Where you see them.** A status line lists running and recently finished tasks with a small progress bar. **F8** opens a right-hand pane with a full bar, the last output line, and the command. The browser shows the same tasks as progress cards above the status row and toasts when one finishes.
- **Who is told when one finishes.** Each task has a `notify` target. `model` (the default) starts a model turn with the finish notice once the agent is idle; while it is busy, running and unreviewed tasks travel with the latest message as a `<background_tasks>` block. `user` adds a note to the transcript only. `none` means the model polls with `status` or `wait`.
- **Turning it off.** `background_tasks: notify | poll | off` in `config.yml` sets the default, and **Ctrl+P → Background Tasks** cycles it at runtime. `poll` keeps the tool but never wakes the model. `off` removes the tool.

Running tasks are stopped (SIGTERM, then SIGKILL) when Lethetic exits.

### Skills

A skill is a folder with a `SKILL.md` whose frontmatter gives a `name` and a `description`, in the Agent Skills format that Claude Code uses, so its skills work unchanged. Lethetic looks in this order, and the first skill with a given name wins:

1. `.lethetic/skills/` in the project
2. `~/.config/lethetic/skills/`
3. `.claude/skills/` in the project
4. `~/.claude/skills/`

Skills in Lethetic's folders start enabled. Skills found in Claude's folders start disabled, because another tool put them there. **Ctrl+P → Skills** (terminal and browser) turns any skill on or off; choices are saved in `~/.config/lethetic/skills.yml`.

Only enabled skills reach the model: the `skill` tool lists their names and descriptions, and calling it returns the skill's instructions, its folder, and its file list. The menu also lists a small catalog from [Anthropic's skills repository](https://github.com/anthropics/skills) (`skill-creator`, `mcp-builder`, `webapp-testing`, `frontend-design`, `doc-coauthoring`, `pdf`, `docx`, `xlsx`, `pptx`). Each entry links to its folder; installing downloads it into `~/.config/lethetic/skills/`, enabled. The `pdf`, `docx`, `xlsx` and `pptx` skills carry Anthropic's proprietary license; read it before relying on them.

### Automatic retries

When a model request fails for a transient reason, Lethetic discards any partial reply and sends the same request again after 3 s, then 6 s, 12 s, and so on up to 30 s. Transient means the connection failed or dropped, the server returned 5xx or 429, or the reply ended without finishing (for example when a local llama.cpp server crashes mid-reply). A 4xx rejection, an invalid tool call, or a request-policy error is reported at once. The transcript shows each failure and the countdown; Esc Esc during the wait cancels the retry.

`provider_retries` sets the count (default 2, `0` disables); the same key on a model server overrides it for that connection. Sub-agents and `--command` runs retry the same way.

### Plan tracking

Every tool call except `todowrite` carries a required `todo_id` naming the todo item it serves. After each call the harness checks the `todos.json` record in `.lethetic/lethetic.db` and appends a **HARNESS WARNING** to the tool result when the id is missing, unknown, or already completed/cancelled, so the model keeps its plan accurate. `todowrite` items need ids (missing ones are assigned `t1`, `t2`, …). The current list travels with the latest message as a `<todos>` block that names each item's id, so the model can reference items even after compaction, and F9 shows it. Sub-agents see the same list.

### Timing

Each thinking block shows how long the engine thought, each model reply shows how long the whole turn took from request to finish, and each tool result shows how long the call took (`⏱ engine thought for 1m 05s`, `⏱ model turn took 8.4s`, `⏱ tool call took 3.2s`), in the terminal and the browser. When the model's turn ends in a tool call, its line sits under that call.

### Several tool calls per turn

`tool_calls: single | sequential` in `config.yml` sets how many tool calls one model turn may carry, and **Ctrl+P → Tool Calls** switches it at runtime. `sequential` is the default (changed from `single`); `single` asks providers for one call; a turn that still carries several is rejected with an explanation to the model. `sequential` asks providers to allow several and runs them one after another, each with its own approval, and asks the model again only when every call has a result. Harness warnings raised mid-batch wait until the batch ends. Stopping mid-batch gives each unrun call a "not run" result. Python-only mode always uses `single`.

The system prompt states the rule in one line of its tool-call format section: "Call at most one tool per assistant turn" in `single`, or, in `sequential`, that the model may call several independent tools in one turn, which run in order with all results returned together. Custom prompt templates get this line only if they keep the `[TOOL_CALL_FORMAT]` placeholder.

### Duplicate tool call detection

Same tool + same key parameters called repeatedly:
- `edit` / `replace_text`: warns at 2nd identical call
- `run_shell_command` with `rm`/`mv`/`unlink`: warns at 2nd call
- All others: warns at 3rd call

If an `edit`/`replace_text` was already applied earlier in the session and the model tries it again (with the same `old_string`), it receives: *"EDIT ALREADY APPLIED — move on to the next issue."*

### Intent-text detection

If the model responds with a short text describing what it's about to do (without calling a tool), lethetic re-prompts: *"You described an action but did not call a tool. Please call the appropriate tool now."* This works without `auto_continue`; when `auto_continue` applies (see Configuration), its marked `[lethetic auto-continue]` message is used instead. Both share one counter, so at most `auto_continue_max` (default 3) automatic follow-ups are sent in a row.

### TUI stop-reason status area

The status area grows to as many rows as its items need at the current width, and shows memory use and the size of the working directory's `.lethetic` state (refreshed every ~20 s), a **Tool use** line counting this session's calls (e.g. `87 shell commands, 10 edits, 5 line reads, 4 file writes`), where this session's time went (`EngTime: 33m | ToolTime: 2m | IdleTime: 3h 05m`: model working, tools running, and waiting for you; saved with the session at least once a minute, and carried into a compacted session unchanged), connection/model identity, the active General or Python execution profile (backend, network, workspace access, grant count, and policy source), and why the engine stopped:
- `Response complete (N tokens)` / `Response complete (N tokens, context X% full)`
- `→ Tool dispatched: <tool>` / `→ Loop #N detected — auto-correcting`
- `⚠ Context saturated` / `⚠ Persistent loop terminated` / `⚠ Minimal response`
- `⏸ Waiting for your answer: <question>` / `⏸ Awaiting approval: <tool>`
- `✗ Server error: <msg>` / `Cancelled by user`

---

## TUI hotkeys

These keys describe the terminal UI. Browser palette accelerators, editable-target guards, Debugger layout, and Escape precedence are documented in [`docs/web-remote-control.md`](web-remote-control.md).

| Key | Action |
|---|---|
| **TAB** | Switch focus: Input ↔ Output |
| **Up / Down** (at input boundary) | Scroll output line by line |
| **Alt + Up / Down** | Scroll output at any time |
| **Page Up / Down** | Scroll output 20 lines |
| **Ctrl+P** (or Esc when idle) | Command Palette: type to fuzzy-filter (ranked by match), ↑↓ to move, Enter to run, Esc to close |
| **F1** | Hotkeys reference (also Ctrl+P → Hotkeys) |
| **Esc Esc** (within 0.8 s) | Stop the active response or tool; a single Esc only arms it |
| **F12** | Toggle debugger pane |
| **F10** | Toggle mouse capture: off lets you select and copy text with the mouse; on (default) makes the wheel scroll the output. Shift+drag also selects in most terminals |
| **F8** | Toggle the background tasks pane: progress bars, last output and activity for each task |
| **F9** | Toggle the todo list pane: the model's remaining todos on the right, stacked above the debugger when both are open |
| **Ctrl+O** | Hide or show thinking blocks (persisted per session) |
| **Click 󰇻** | Copy a block's content to the clipboard via `wl-copy` |
| **Ctrl+C** | State-aware cancel/exit: cancel active provider, tool, initial Python backend probe, Python policy validation, image pull/setup, or LSP work and wait for containment; otherwise exit gracefully (including pending approval/question) |

### Command Palette items

| Item | Action |
|---|---|
| Hotkeys | Show key reference |
| Themes | Pick from 30 built-in themes |
| Input History | Browse and restore previous prompts (shared across sessions of a project via the `history.json` record in `.lethetic/lethetic.db`) |
| Loop Detection | Cycle detection mode (Off / Block limit only / NGram / Phrase / Combined / Combined + block limit) |
| System Prompt | Edit or switch prompt template |
| Clear UI (Keep Context) | Clear display, keep context |
| Clear All Context | Clear display and context, start fresh after confirmation |
| Toggle Debugger | Show/hide debug log pane |
| Toggle Todo List | Show/hide the model's todo list pane (F9) |
| Toggle Background Tasks | Show/hide the background tasks pane (F8) |
| Skills | Turn found skills on or off, or install catalog skills from Anthropic's skills repository |
| Tool Calls: one per turn / several per turn | Switch between one tool call per model turn and several run in order |
| Background Tasks: notify / poll only / off | Cycle whether the model may start background tasks and whether their finishes wake it |
| Sessions | Load, resume, compact, or delete sessions. Each entry shows its model, Agent Mode and remote control on a second line; resuming restores those settings (launch flags still win). If the session had remote control and none is running, a prompt shows its address, access mode and file sharing and asks whether to start it again: **Enter/y** starts it (a new token is issued), **e** opens the setup with those settings filled in, **Esc/n** skips. **C** compacts the selected session: pick any configured model, the log is summarised in parallel windows with a streaming merge, and the result is saved as a new resumable session that inherits the source's model, prompt, theme, history, cost, Agent Mode, loop-detection mode, tool-use counts and remote-control settings, and opens with the current todo list |
| Name/Rename Session | Set display-only durable session metadata without changing its UUID or path |
| Latest Files | View and manage file context cache |
| Models | Switch between configured model servers |
| LSP Servers | View install status; Enter installs only when a safe installer is configured, otherwise shows manual guidance (no fallback installer) |
| Agent Mode | Choose General or Python-only and configure Host/sandbox policy step by step |
| Agent Mode: General tools | Preset: back to the General tool set, confirm and go |
| Python-only: isolated | Preset: rootless Podman, launch cwd read/write, no network, no package installs |
| Python-only: nonlocal packages | Preset: retained Podman with the public HTTP(S) broker and `lethetic-pkg` |
| Python-only: permissive network | Preset: rootless Podman with full host/LAN/VPN/Internet reachability |
| Remote Control: start / stop | Serve this session to a browser without restarting: choose address, port, token or open access, and file sharing; the private URL appears in a popup (`c` copies it). Disabled when `--rc` set it at launch |
| Delete Python runtime/packages | Remove this chat’s retained package layer; keep source/session |
| Quit | Exit after confirmation |

---

## Testing

### Deterministic unit and lifecycle tests

These do not require a model server, provider credentials, or a container runtime:

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo clippy -p lethetic-wasm --target wasm32-unknown-unknown --locked -- -D warnings
python3 scripts/test_rust.py
cargo test --test test_service_signals -- --nocapture
```

`scripts/test_rust.py` runs workspace unit tests and every integration target except `live`, with a temporary state directory, two compiler jobs, and four parallel test cases by default. Set `CARGO_BUILD_JOBS` or `RUST_TEST_THREADS` to override concurrency. Test builds retain line information for backtraces without full debug symbols. Tests marked `#[ignore]` remain opt-in.

The Linux PTY lifecycle suite covers the browser-first and optional-TUI gates (including a WSS snapshot command before the second Enter), foreground service signals, interactive signals (including inherited ignored SIGHUP), terminal-input loss before and after TUI entry, terminal restoration, zero-client persistence, and the absence of TUI control sequences in service/browser-only phases.

### Live integration tests

The non-ignored live tests run on a hosted connection, OpenRouter by default, so they never touch local GPU servers. They read `~/.config/lethetic/config.yml` (override with `LETHETIC_LIVE_CONFIG`) and the connection id `openrouter` (override with `LETHETIC_LIVE_SERVER`). Tests that need a local llama.cpp server, Azure, or the codex proxy are ignored unless you pass `--ignored`. Tests are serialized via the `llm` named lock.

```bash
# Hosted live tests
cargo test --test live -- --nocapture

# One module/filter
cargo test --test live test_live_qwen3 -- --nocapture
cargo test --test live test_live_azure -- --nocapture

# Explicit ignored claude-code-proxy text + Python roundtrips
cargo test --test live test_claude_proxy -- --ignored --nocapture --test-threads=1

# Conditional ignored sandbox tests (never install, pull, or fall back)
cargo test --test test_python_sandbox -- --ignored --nocapture --test-threads=1
```

### Diagnostic tools

```bash
# Replay a session's token stream through the parser (needs `record_tokens: true`)
cargo run --bin playback -- .lethetic/sessions/<session>/tokens.jsonl
```
