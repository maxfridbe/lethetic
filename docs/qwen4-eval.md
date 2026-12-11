# qwen4 (Qwen4-35B-A3B ATX 3.5bpw via nextcuda) driving lethetic: evaluation log

| Step | Asked | Result | Turns/retries | Failure modes | Speed |
|---|---|---|---|---|---|
| 0 smoke | "Reply with exactly: PONG" (--command) | OK | 1 | none | n/a |
| 1 create crates/frame_app eframe skeleton (Cargo.toml + main.rs, no build) | one long prompt | OK, files written correctly first try (wrote an unrequested tasks.md) | 1 turn series, ~3.5 min, 8 tool calls | none notable; correct eframe 0.29 deps | tg 19-30 tok/s (not 100) |
| 2 build crates/frame_app native + wasm32 in podman, fix errors | long prompt with exact podman command | OK after 2 sessions. 1st session died: lethetic overflowed 32K window (lethetic bug, not model). 2nd: ~8 shell runs, 8 edits, 4 web fetches (it looked up rfd docs itself); fixed Send-bound/Data-Id errors; cfg-split for wasm | 1 retry (harness), ~9 min | initial insert_temp misuse of egui Data API; chose cfg-gated trait; created unrequested tasks.md and kept updating it | 20-77 tok/s displayed |
| 3 slideshow + rfd open + settings persistence (eframe storage) | long prompt, exact build commands | OK, both targets green. Struggled ~10 min with mpsc/global-channel design for async rfd results (several edit/build loops, 21 shell cmds, 17 edits), self-corrected; implemented splitmix64 shuffle itself; removed a stray nested dir it created. Recreated tasks.md despite "do not create". Context ~50k of 524k | 1 session, 0 retries, ~12 min | design flailing on Rust ownership; ignores negative instruction; no hallucinated APIs seen | 25-47 tok/s displayed |
