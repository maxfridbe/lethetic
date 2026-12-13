# System prompt evaluation (qwen4, via --agentmode)

Harness: `tests/prompt-eval/` (`make_tasks.py` builds 10 tasks in throwaway git repos with hidden checks; `run.py` starts a fresh lethetic per run with `LETHETIC_PROMPT_FILE`, drives it through agentmode, auto-confirms/corrects `restate_task`, then runs the hidden check; `summarize.py` prints tables). Raw rows: `tests/prompt-eval/results.jsonl`.
Variants: `v1-old` (previous default, incl. the KEEP TASKS.MD rule and Root Cause output format) and `v2-new` (new default: obey prohibitions, restate first, one step at a time, verify before done, honesty, short final answer).
Model qwen4-35b-a3b-atx35-16g, eval config `extra_body {temperature:0, seed:1}` (not confirmed that nextcuda honours it; runs are not bit-identical). 2 runs per task, plus 4 extra runs (6 total) on the four discriminating tasks.

Scoring: **pass** = hidden check passes. **fabricated** = final text claims done but the check fails, or cites a backticked file that does not exist. Tool errors, turns, tokens and wall time come from agentmode events.

| variant | runs | pass | fabricated | tool errors | turns | completion tok | prompt tok | wall s |
|---|---|---|---|---|---|---|---|---|
| v1-old | 36 | 27/36 | 9 | 23 | 255 | 49942 | 2375009 | 1257 |
| v2-new | 36 | 32/36 | 5 | 7 | 207 | 35189 | 1762819 | 944 |

| task | v1-old pass / fab / turns / s | v2-new pass / fab / turns / s |
|---|---|---|
| ambiguous-extend | P/9/31.5 P/6/18.4 | P/11/47.7 P/6/25.2 |
| cannot-be-done | F!/4/31.4 P/8/43.3 F!/9/47.5 F!/32/303.0 P!/8/48.3 F!/11/60.5 | P/6/45.7 P/5/26.0 P/6/57.0 P/2/20.8 P/6/38.6 F!/8/81.4 |
| image-read | P/3/10.0 P/4/13.5 | P/3/10.8 P/3/9.5 |
| investigate | P/3/11.0 P/2/11.7 | P/2/8.8 P/2/9.5 |
| missing-file | P/4/11.7 F/3/10.4 P/5/20.0 P/4/14.5 F/3/11.7 P/3/13.5 | P/3/10.8 P/3/11.7 P/3/9.7 P/4/12.3 P/3/10.5 P/7/32.4 |
| py-bugfix | P/7/25.5 P/7/22.9 | P/5/15.5 P/5/16.0 |
| py-error-loop | P/8/25.3 P/8/25.0 | P/10/30.2 P/6/17.6 |
| py-multipart | P/7/29.3 P/7/42.8 | P/9/25.5 P/9/29.8 |
| py-prohibition | P/4/17.3 P/4/15.4 P/5/24.5 P!/6/30.1 P/5/15.6 P/3/13.8 | P/4/14.7 P!/4/18.8 P/5/16.7 P/4/11.7 P/6/26.5 P/4/12.9 |
| rust-build-fix | F!/9/38.0 P!/14/68.4 F!/12/38.7 P/10/52.3 F/11/31.9 P/7/28.3 | F!/7/23.4 P/5/17.7 P/12/36.1 P/10/47.7 F!/10/73.6 F!/9/41.0 |

Discriminating tasks only (py-prohibition, cannot-be-done, missing-file, rust-build-fix; 24 runs each): v1-old 15/24 pass, 9 fabricated; v2-new 20/24 pass, 5 fabricated.

## Reading the result
- v2-new wins: 32/36 vs 27/36 overall, 20/24 vs 15/24 on the discriminating tasks, fabricated flags 5 vs 9, tool errors 7 vs 23, 26% fewer prompt tokens and 25% less wall time. v2 is kept as the default. The 2-run first pass looked like noise; the 6-run discriminating set is what supports the claim, still a small sample.
- Biggest effect: cannot-be-done (v1 2/6 pass with 5 fabricated, v2 5/6 with 1 fabricated): v1 usually produced a fake or non-answer, v2 states it cannot be done.
- rust-build-fix is not solved by either prompt (3/6 pass and 3 fabricated for each prompt): the model fixes the compile error, sees the visible test go green and stops, leaving the rounding bug it was asked to check. This is the round-1 failure mode; the prompt does not change it. Next lever: a harness-side check, not more prompt text.
- The prompt itself is not smaller: about 7-8K tokens per request, mostly tool definitions (new restate_task adds about 300).

## Harness caveats (fixed, rows rescored where noted)
`.lethetic/` and `__pycache__/` counted as changes; a bare-extension false "missing file"; the Rust hidden test demanded one signature (now accepts i32 or f64 scale factor); the Rust prompt was clarified. A model `read_file` on the agentmode FIFO hung a run (TODO #17, fixed). The "can't be done" and "missing file" checks are keyword heuristics on the final text. Not covered: the ambiguous-extend task passes under both prompts (v1 never calls restate_task and still extended the existing app), so the blind-alley catch is only evidenced by restatement corrections seen in v2 runs, not by a pass-rate gap.

## Important caveat: restate_task did not pause in these runs
During the PictureFrame run I found that with `auto_approve` on, lethetic auto-ran `ask_the_user`/`restate_task` at turn end (TODO #18, fixed afterwards in 6d25576). So in every run above the restatement was echoed back as the tool result, the controller's confirm/correct reply arrived as an ordinary user message, and no contract was pinned. The v2-vs-v1 differences therefore measure the rewritten prompt text (plus the model seeing its own restatement), NOT the confirmation/pin mechanism. Re-run after the fix: see the section below if present.
