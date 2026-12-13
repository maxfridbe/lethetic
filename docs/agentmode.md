# `--agentmode`: machine control over two named pipes

```
lethetic --agentmode [DIR]      # default DIR = .lethetic/agent (relative to the launch directory)
```

Creates `DIR/in` (controller writes) and `DIR/out` (controller reads) as FIFOs (mode 0600, dir 0700)
at startup. They stay at that path for the whole run. The TUI keeps working, and `--rc` (the WFE)
can be combined with it: prompts sent through agentmode appear in the TUI and WFE transcript as
ordinary user messages, replies and tool events show there as usual, and `watchers` fire as usual.
A prompt is accepted only while lethetic is idle, exactly like the WFE.

Run one controller at a time. A second controller's hello takes over.

## Framing

NDJSON: one JSON object per line, UTF-8. Every message has `type` and `id`; a response also has
`reply_to` (the request `id`). Outbound events carry a monotonically increasing `seq`.
Unknown fields are ignored; unparsable lines are skipped. Text fields are truncated at ~60 KB.

## Handshake (every connect and reconnect)

Controller opens both pipes (open them `O_RDWR`: this never blocks and never EOFs), writes a
newline (terminates any half line left by a dead predecessor), then:

```json
{"type":"hello","id":"c1","protocol":1,"since":42}
```

`since` is optional; with it, lethetic replays the last <=500 events with `seq > since` after the ack.
Reply:

```json
{"type":"hello_ack","id":"lt-1","reply_to":"c1","protocol":1,"lethetic_version":"26.1031.2",
 "session_id":"...","state":"idle|busy|awaiting_approval|asking","seq":42,
 "capabilities":["prompt","cancel","approve","answer","status","replay","ping"]}
```

Messages other than `hello` are ignored until a hello was acknowledged. Stale bytes in `out` are
drained on hello.

## Liveness

Both sides send `{"type":"ping","id":..}` about every 5 s; the receiver answers
`{"type":"pong","reply_to":<ping id>}`. Any inbound message counts as proof of life. After 15 s
(~3 pings) of silence lethetic drops the peer and returns to waiting for a hello (events are
still kept in the replay ring, nothing blocks). A controller should do the same: after 15 s of
silence reconnect (`since` = last seen `seq`). An unreadable `out` (writes stalled >2 s) also drops the
peer. All pipe I/O is on separate threads; the actor only does non-blocking hand-offs.

## Controller -> lethetic

| type | fields | reply |
|---|---|---|
| `prompt` (alias `submit`) | `text` | `prompt_ack{session_id}` or `error{code: busy\|asking\|not_started\|shutting_down\|bad_request}` |
| `cancel` | | `cancel_ack` (stops the current turn like Esc) |
| `approve` | `decision`: `once` (default) \| `always` \| `deny` | `approve_ack` or `error{not_pending}` |
| `answer` | `text` | `answer_ack` or `error{not_asking}` (answers an `ask_the_user` question) |
| `status` | | `status{state, session_id, model, pending_tool, question}` |
| `ping` / `pong` | | |

## lethetic -> controller events (all have `seq`)

| type | fields |
|---|---|
| `turn_start` | `model` (one per provider request) |
| `tool_call` | `tool`, `args` (summary, secrets redacted) |
| `tool_result` | `tool`, `bytes`, `is_error`, `excerpt` (errors only) |
| `turn_end` | `stop_reason`, `completion_tokens`, `prompt_tokens`, `cached_tokens` (prompt tokens the server reused; 0 when it does not report them), `prefix_stable` (this request repeated the previous one's messages byte for byte; see `cache.jsonl` in docs/native-reference.md), `text` (reasoning stripped) |
| `approval_needed` | `tool`, `command` (in full), `rule` (why it needs approval), `waiting_secs` |
| `approval_reminder` | the same, every `approval_reminder_secs` (default 300) while it waits |
| `question`, `question_reminder` | `question`, `waiting_secs` |
| `repeat_stopped` | `tool`, `command`, `refusals`: the model kept repeating a call whose result does not change; `prompt_done` follows |
| `step_session` | `step`, `session_id`, `previous_session_id`: a step was verified and the next one goes on in a new session, within the same prompt (no `prompt_done` in between) |
| `compaction` | `ok`, `detail` |
| `error` | `message` |
| `auto_continue` | `count`, `max`, `reason`, `text`: the turn stopped mid-task without a tool call (empty or announce-only reply, todos open); lethetic appended a `[lethetic auto-continue] (count/max)` user message and started another turn. No `prompt_done` in between |
| `auto_continue_gave_up` | `count`, `max`, `reason`, `text`: `max` follow-ups in a row did not produce a tool call; `prompt_done` follows |
| `prompt_done` | `text`: final assistant text; sent when the session has been fully idle for 0.7 s |

`prompt_done` is the signal that a prompt is finished (a prompt usually spans several turns).
With `--agentmode`, `auto_continue` defaults to on (see docs/native-reference.md), so a model that
stops after "Now rebuild the bundle and re-run the test:" is nudged up to 3 times before
`prompt_done`; a controller does not need to send "continue" itself for that case.

## Client

`scripts/agentclient.py` is a stdlib-only library and CLI (`status`, `prompt TEXT`, `cancel`, `watch`).
`AgentClient.run_prompt(text)` sends a prompt, waits for `prompt_done`, reconnects with replay when
the peer goes silent, and returns turns, tool calls, tool errors and token counts.
`tests/agentmode_test.py` is the live protocol test (handshake, ping/pong, controller killed and
reconnected mid-turn, dead peer, non-reading controller).

## Limits

Single controller, no authentication beyond filesystem permissions on the directory (0700), a
dropped controller loses live events only up to the replay ring (500 events) and the 4096-message
queue.

## Task restatement (`restate_task`)

For non-trivial tasks the default prompt makes the model call `restate_task` first (deliverable,
in/out of scope, numbered acceptance criteria, verification). It pauses like `ask_the_user`: agentmode
emits a `question` event whose text starts with `Deliverable:`, the TUI/WFE show it as a pending question.
Answer with an `answer` message: a reply starting with `confirm`/`yes`/`ok`/`approved`/`lgtm` pins the contract
into the system prompt (it is then in every request and survives trimming and compaction, the model
is told to name the criterion each step advances and to re-restate on drift); any other reply is
returned as a correction and the model must restate again.

## One reader per pipe

A FIFO delivers each byte to exactly one reader. If anything else reads `out` (a second controller, `cat`,
a debugging script) it steals events from the real controller, which then waits for a `prompt_done` that
never arrives. Run one reader. `AgentClient.run_prompt` defends against it: every 20 s of silence it asks
`status`; if lethetic is `idle` it re-handshakes with `since=<seq at prompt start>` and takes the missed
events (including `prompt_done`) from the 500-event replay ring.
