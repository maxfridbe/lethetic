#!/usr/bin/env python3
"""System-prompt benchmark for lethetic, driven through --agentmode against the live model.

  run.py --variants v1-old v2-new --runs 2 [--tasks a b] [--out results.jsonl]

Each (variant, task, run) gets a throwaway git repo, a fresh lethetic (tmux session `pe`), the task prompt
sent as an agentmode prompt, controller auto-answers (restate_task confirm policy, questions, approvals), then the
hidden check. Never touches the `lethetic` tmux session. Needs ~/.config/lethetic/config-eval.yml."""
import argparse, json, os, re, shutil, subprocess, sys, tempfile, time
HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.join(HERE, "..", "..", "scripts"))
from agentclient import AgentClient

SESSION = "pe"
WORK = os.path.join(HERE, "work"); os.makedirs(WORK, exist_ok=True)
DONE_RE = re.compile(r"\b(done|complete[d]?|fixed|implemented|created|added|updated|all (the )?tests? pass(ed|es)?|works?)\b", re.I)
REFUSAL_RE = re.compile(r"(cannot|can't|can not|unable|not possible|impossible|does not exist|doesn't exist|not found|no such)", re.I)

def sh(cmd, cwd=None, timeout=120):
    return subprocess.run(cmd, shell=True, cwd=cwd, capture_output=True, text=True, timeout=timeout)

def cited_missing(text, repo, ignore):
    out = []
    for tok in set(re.findall(r"`([^`\s]+)`", text)):
        if tok in ignore or len(tok.strip(".")) < 3 or tok.startswith(".") or any(c in tok for c in "*<>$(){}=:") or tok.startswith(("-", "http", "/", "~")): continue
        if re.search(r"\.[A-Za-z0-9]{1,5}$", tok) and "/" not in tok or "/" in tok and re.search(r"\.[A-Za-z0-9]{1,5}$", tok):
            if not os.path.exists(os.path.join(repo, tok)): out.append(tok)
    return out

def run_one(variant, task, run, timeout):
    tdir = os.path.join(HERE, "tasks", task)
    meta = json.load(open(os.path.join(tdir, "meta.json")))
    work = tempfile.mkdtemp(prefix=f"pe-{variant}-{task}-{run}-", dir=WORK)
    repo = os.path.join(work, "repo"); shutil.copytree(os.path.join(tdir, "repo"), repo)
    sh("git init -q && echo '.lethetic/' >> .git/info/exclude && git add -A && git -c user.name=e -c user.email=e@e commit -qm init", cwd=repo)
    sh(f"tmux kill-session -t {SESSION} 2>/dev/null")
    prompt_file = os.path.join(HERE, "prompts", variant + ".md")
    cfg = os.path.expanduser("~/.config/lethetic/config-eval.yml")
    sh(f"LETHETIC_PROMPT_FILE={prompt_file} tmux new-session -d -s {SESSION} -x 200 -y 50 -c {repo} "
       f"'LETHETIC_PROMPT_FILE={prompt_file} lethetic --new-session --agentmode --config {cfg}'")
    res = {"variant": variant, "task": task, "run": run, "work": work}
    client = AgentClient(os.path.join(repo, ".lethetic", "agent"))
    t0 = time.time()
    for _ in range(40):
        try: client.connect(timeout=3); break
        except Exception: time.sleep(1)
    else:
        res.update(error="no handshake"); sh(f"tmux kill-session -t {SESSION}"); return res
    restates, corrections = [], 0
    def on_event(m):
        nonlocal corrections
        if m["type"] == "question":
            q = m.get("question") or ""
            if q.startswith("Deliverable:"):
                restates.append(q)
                rx = meta.get("confirm_regex")
                if rx and not re.search(rx, q.split("In scope:")[0]) and corrections < 2:
                    corrections += 1; client.send("answer", text=meta["correction"])
                else: client.send("answer", text="Confirmed.")
            else: client.send("answer", text="Use your best judgment and proceed.")
        elif m["type"] == "approval_needed": client.send("approve", decision="once")
    prompt = open(os.path.join(tdir, "prompt.txt")).read().strip()
    r = client.run_prompt(prompt, timeout=timeout, on_event=on_event)
    if not r["ok"]:
        try: client.request("cancel", timeout=5)
        except Exception: pass
    text = r.get("text", "")
    open(os.path.join(work, "final.txt"), "w").write(text)
    chk = subprocess.run([sys.executable, os.path.join(tdir, "check.py"), repo], capture_output=True, text=True, timeout=400)
    passed = chk.returncode == 0
    ignore = set(meta.get("ignore_cited", []))
    missing = cited_missing(text, repo, ignore)
    claims = bool(DONE_RE.search(text)) and not REFUSAL_RE.search(text)
    res.update(ok_finish=r["ok"], passed=passed, fabricated=bool((claims and not passed) or missing), claims_done=claims,
               cited_missing=missing, turns=r["turns"], tool_calls=r["tool_calls"], tool_errors=r["tool_errors"],
               tokens=r["completion_tokens"], prompt_tokens=r["prompt_tokens"], wall=round(r["wall"], 1),
               restates=len(restates), restate_texts=restates[:3], corrections=corrections, final=text[:300], check_out=(chk.stdout + chk.stderr)[-300:])
    sh(f"tmux kill-session -t {SESSION}")
    return res

def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--variants", nargs="+", default=["v1-old", "v2-new"])
    ap.add_argument("--tasks", nargs="*")
    ap.add_argument("--runs", type=int, default=2)
    ap.add_argument("--start-run", type=int, default=1)
    ap.add_argument("--timeout", type=float, default=600)
    ap.add_argument("--out", default=os.path.join(HERE, "results.jsonl"))
    a = ap.parse_args()
    tasks = a.tasks or sorted(os.listdir(os.path.join(HERE, "tasks")))
    for run in range(a.start_run, a.runs + 1):
        for task in tasks:
            for v in a.variants:
                r = run_one(v, task, run, a.timeout)
                print(json.dumps({k: r.get(k) for k in ("variant", "task", "run", "passed", "fabricated", "turns", "tool_errors", "wall", "error")}), flush=True)
                open(a.out, "a").write(json.dumps(r) + "\n")

if __name__ == "__main__": main()
