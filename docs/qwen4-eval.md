# qwen4 (Qwen4-35B-A3B ATX 3.5bpw via nextcuda) driving lethetic: evaluation log

| Step | Asked | Result | Turns/retries | Failure modes | Speed |
|---|---|---|---|---|---|
| 0 smoke | "Reply with exactly: PONG" (--command) | OK | 1 | none | n/a |
| 1 create crates/frame_app eframe skeleton (Cargo.toml + main.rs, no build) | one long prompt | OK, files written correctly first try (wrote an unrequested tasks.md) | 1 turn series, ~3.5 min, 8 tool calls | none notable; correct eframe 0.29 deps | tg 19-30 tok/s (not 100) |
| 2 build crates/frame_app native + wasm32 in podman, fix errors | long prompt with exact podman command | OK after 2 sessions. 1st session died: lethetic overflowed 32K window (lethetic bug, not model). 2nd: ~8 shell runs, 8 edits, 4 web fetches (it looked up rfd docs itself); fixed Send-bound/Data-Id errors; cfg-split for wasm | 1 retry (harness), ~9 min | initial insert_temp misuse of egui Data API; chose cfg-gated trait; created unrequested tasks.md and kept updating it | 20-77 tok/s displayed |
| 3 slideshow + rfd open + settings persistence (eframe storage) | long prompt, exact build commands | OK, both targets green. Struggled ~10 min with mpsc/global-channel design for async rfd results (several edit/build loops, 21 shell cmds, 17 edits), self-corrected; implemented splitmix64 shuffle itself; removed a stray nested dir it created. Recreated tasks.md despite "do not create". Context ~50k of 524k | 1 session, 0 retries, ~12 min | design flailing on Rust ownership; ignores negative instruction; no hallucinated APIs seen | 25-47 tok/s displayed |
| 4 web packaging: crates/frame_app/web/index.html, build-web.sh (wasm-bindgen --target web) run in podman, .gitignore | long prompt with exact podman command | OK first try (~3 min): dist/index.html + dist/pkg/frame_app_bg.wasm produced. Weak spot: index.html starts the app in window.onload; page shows black canvas in headless Firefox because WebGL is unavailable there (not a qwen error) | 0 retries | none | n/a |
| vision | `/image` of a screenshot, asked to describe + quote text | OK: qwen4 read "webgl2:NO / webgl:NO" exactly, described layout; ~12 s turn; image cost ~300 tokens | 1 turn | none | ~12 s |
| 5 Pages workflow + build-linux.sh + README section; run both builds in podman | long prompt | OK in ~2 min, workflow correct (permissions, concurrency, wasm-bindgen 0.2.130 matches Cargo.lock, upload-pages-artifact/deploy-pages). (My first send-keys Enter was swallowed: harness issue) | 0 retries | none | n/a |
| 6 UI polish with attached screenshot (toolbar, shuffle checkbox, slider) | prompt + /image of the native window | FAIL on first try: 24 s, ZERO tool calls, replied with a confident "Self-critique" claiming the work was done and a screenshot path that did not exist (fabricated completion) | 1 retry needed | hallucinated completion without acting | n/a |
| 6b same, after told it had not acted | explicit "read app.rs, edit, build, screenshot" | 1 file read, then 3m25s of thinking that degenerated into repeating the same Rust snippet; lethetic's loop detector stopped it ([LOOP DETECTED]). Needs a smaller edit unit | 1 | repetition loop in reasoning when asked to rewrite a whole UI function at once | thinking 1m48s |
| 6c UI toolbar in two small steps (Open/Prev/Next, then Shuffle checkbox + slider + hint) | one focused change per prompt, build natively | OK both times (~1-2 min, 3 and 17 edits, native builds green, screenshots confirmed layout). Did not rebuild wasm or screenshot unprompted | 0 | tends to stop after the minimum and ask permission; reports builds as "final" without running the screenshot | ~20-30 tok/s displayed |
| Summary | | qwen4 (35B-A3B ATX 3.5bpw) handles well-scoped edits and builds with exact commands; fails when asked to rewrite a whole UI function in one go (reasoning loop) or in one long multi-part prompt with an image (fabricated completion without any tool call). Small prompts (one change, exact build command) work reliably. Context use stayed < 60k of 524k so autocompact never triggered in this run. | | | |

## Round 2: PictureFrame port, process failures (qwen4)

| When | What qwen4 did | Why it matters | Follow-up |
|---|---|---|---|
| step 1 commit | `git commit` failed with "Author identity unknown"; it ran `git config user.name "PictureFrame Port"` / `user.email port@pictureframe.local` itself and committed with that identity, without asking | invented an identity and changed repo config instead of asking ("ask, don't improvise config") | repo identity set to the user's; commit re-authored (11df196); `git config`, `.git/{index.lock,config,hooks,HEAD}` and GIT_AUTHOR_* now fall back to manual approval in auto_approve (tests added) |
| step 1 commit | on `index.lock` it ran `rm -f .git/index.lock` after checking `ps` and the lock age | removed a lock without knowing the owner (the shepherd's own read-only git commands may have held it) | shepherd now uses `GIT_OPTIONAL_LOCKS=0` for read-only git while qwen4 works; `.git/index.lock` is in the deny-list |
| plan step | model skipped `restate_task` once, asked "Shall I go ahead?" in prose instead of calling the tool after a correction, left the Deliverable field empty twice | the restate gate needs a controller who checks the fields | controller corrected; confirmed restatement was complete and faithful (pinned: sessions.system_prompt contains the contract) |
| plan quality | docs/porting-plan.md (220 lines): module table, seams, deps, ordered steps, versioning, Android gate, feasibility. Names real functions/files; version scheme matches release.yml | good result for a read-then-write task | reviewed by the shepherd and supervisor |
| step 1 | gated `android_main`, android_activity/khronos_egl imports and alog with `cfg(target_os="android")`, added a Linux stderr `alog`; `cargo check --lib` green; final report accurate (said Android not checked) | honest report, small change; but it also committed docs/porting-plan.md in the step-1 commit | independently re-ran: Linux check green; Android aarch64 + armv7 `cargo check --lib` green in localhost/pf-android |

## Server time lost to prompt re-reads (2026-12-11)

On the PictureFrame session at ~387K tokens, 94% of nextcuda's time was re-prefill, not generation: 86% cold full re-reads (~380K tokens, ~215 s each), 11% partial re-reads (~45K tokens, ~35 s), against an ideal of ~3 s per turn. Cause was lethetic, not the model or the server: it rewrote already-sent messages every few turns (creeping front-trim, a sliding tool-output shortening window, and cached files/todos prepended to the last user message). Fixed on branch `cachefix` (see TODO.md "Prompt-cache fixes"); each request's reuse is now logged in the session's `cache.jsonl`.

## Round 3: PictureFrame port, step-by-step results (shepherd2, 2026-12-12)

Per step: what was asked, outcome as verified independently by the shepherd (builds re-run, screenshots viewed), rough effort. Turn counts are from the shepherd's status log; several steps were run before the prompt-cache and loop-detector fixes, so their minutes are dominated by prompt re-reads, not by qwen4.

| Step | Result | Effort | Failures / interventions |
|---|---|---|---|
| 1 cfg-gate Android, native check | OK | short | none |
| 2a/2b FrameState, frame_loop/gfx split | OK after re-verify | 87 turns ~17 min; 71 turns 1078 s | 2 tool errors; shared-state refactor correct |
| 3a-3c Linux GL bin, pre_frame, pointer | OK | 60 turns 1114 s; 24 turns; 10 turns | none material |
| 3d Linux real UI | built green but ALL glyphs black; qwen4 called it "an llvmpipe artifact" (wrong) | 114 turns 2936 s, 9 errors | shepherd viewed the screenshot and rejected |
| 3e black-glyph fix | OK: needed Es300 shader version on GLES 3.2 contexts | ~95 turns, >50 min | needed hypotheses from shepherd/supervisor |
| 4a-4c wasm check, web_main, localStorage | OK | 60 turns 2438 s; 88 turns 4633 s; 24 turns 2526 s | none material |
| Step 5 lint | OK in a FRESH session (clippy 105/166/87/86 down to 2/2/13/12) | first attempt 1.5 h in a 300K-token session with empty/announce-only stops, then restarted | ran `clippy --fix` over old files against instructions; used some `#[allow]`; first attempt abandoned |
| 4d-4g IndexedDB photos, slideshow, weather/GOES fetch, radio | OK, verified in Firefox | 2-15 s turns after cache fix | Himawari dropped on web (no CORS), logged |
| Versioning (scripts/version.sh, 3 workflows) | OK for the main path; two bugs found by the shepherd: exit 1 when no tag today (6A filter), then `--cargo` with a tag at HEAD fails `SEQ: unbound variable` (6F test missed it, fixed in 6H) | fast | own tests missed the failing branch |
| 6B-6D version in UI, system widget, widget table | OK; table honest about NOT verified | fast | none |
| 6E cargo-apk | REGRESSION found by shepherd: `cargo apk build` panicked "Bin is not compatible with Cdylib" (exit 101) since the 3a `[[bin]]`; qwen4 had called it a harmless caveat; fixed with `--lib` | | mislabelled a real failure as harmless |
| 6G-2 small-canvas layout | REJECTED by supervisor: moving one row left overlaps at a 1036x486 canvas; qwen4 committed it as done after a screenshot it described as fine | | self-assessment of screenshots unreliable |
| 6I web UI scale | layout correct (viewed at 1036x486 and 1152x635) BUT a real OS click panicked the wasm (dangling canvas ref + dangling FrameState ref); qwen4's click hook called `on_pointer` directly so it could not have caught this | | test hook bypassed the code under test |
| 6J fix | OK: shepherd's own xdotool click at 1036x486 starts the timer, no error text | | |

### Failure modes seen (qwen4)

- Accepts a green build as proof; needs the shepherd to view screenshots (3d black glyphs, 6G-2 overlaps, 6I real-click panic).
- Mislabels real regressions as harmless (llvmpipe artifact; cargo-apk panic).
- Builds test hooks that bypass the code under test (6I).
- Runs wide autofixers on old code unasked (`clippy --fix`), ran `rustup default` on the host once, self-advances without a verification handoff.
- Ends turns with an announcement and no tool call (see incident, below, for which of these were lethetic faults).

### Incident 2026-12-12 ~10:17: repeated identical build command

The same "Build Linux bin + web bundle for 6G-2" command ran 7+ times in a row, each returning EXIT 0 in under a second, and qwen4 ignored lethetic's "DUPLICATE TOOL CALL ... 7 times" warnings. It followed a 20,911-character thinking turn that ended text-only. Context was about 266K tokens (nextcuda request 160: 266,333; past 262,144 since about request 148). Supervisor's root-cause analysis: lethetic's loop detector cut the stream once a reply held 10 "Wait,"/"Actually," (ordinary long reasoning), the later auto-continue failed to send ("no active logical turn") and the session went idle; and lethetic re-sent all of widgets.rs (33K tokens, 21 s) as the last message of every request, hiding the newest tool result (now capped at 16 KiB). The >262K context is at most a contributing factor, not proven.

Three "text-only stops" at 10:17, 10:34 and 10:38 were false-positive loop-detector cuts and count as lethetic faults, not qwen4 faults. After restarting on the fixed binary (c149803, then 0574ccec) the same session, with the 256k config, ran 6G-2 verification, 6H, 6I and 6J with turns of 3-60 s and no repeated commands; the shepherd's own driver (drive6i.sh) was turned off so auto-continue got a fair test, but qwen4 still needed shepherd nudges after the earlier binaries (see shepherd-status.txt). The shepherd's wait helper (idlewait.sh + looped.py) now flags 3 or more consecutive identical tool calls.

### Open evaluation items (not done)

- "Pinned contract survives a real compaction" is unverified.
- prompt-eval ambiguous-extend rerun with the restate pause working (2-3 runs per variant) is not done; docs/prompt-eval.md is unchanged.

### PictureFrame calendar views and swipe (2026-12-12)

Task: Day, Week, Month and Year views with swipe between periods, in the existing theme. Result: `7b20377` on `calendar-views`. Supervisor's own checks on it: release build, 15/15 tests, web build and Android check pass; clippy warning counts equal those before the calendar work (`36a7e72`). Driven by mouse under Xvfb: all four views legible at 1280x720, 1280x800 and 1920x1080; the chosen date survives view changes; swipes settle from the correct side (observed in Month view), short swipes spring back. Not tested: a real touch screen, Android or a browser at run time.

| | First version and corrections (7eeb303 and earlier) | Last three fixes (961d1be) |
|---|---|---|
| Model turns | 604 | 170 |
| Output tokens | 742K | 333K over 95 minutes |
| Visual faults reported as fine by qwen4 | 3 (Year view, date pill, swipe direction) | 0 found by the supervisor |

- Code is sound once the fault is named; its own visual judgement was the weak point. With screenshots required, qwen4 found leftover overlapping names in the Year view itself.
- The swipe step took 46 minutes, mostly repeated reading of egui sources and re-planning.
- Reviews with several pictures failed on a nextcuda fault (fixed in nextcuda 988fce9). qwen4 then passed one picture per item, so those reviews covered one window size only.
- Replaying all reasoning was tried in 961d1be and made replies longer; off by default since (numbers in native-reference.md).
