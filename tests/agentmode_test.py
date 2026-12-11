#!/usr/bin/env python3
"""Live protocol tests for --agentmode. Run against a lethetic started with
`lethetic --new-session --agentmode` in the current directory:
    python3 tests/agentmode_test.py [DIR]
Uses the model (a few short prompts)."""
import os, sys, time, json
sys.path.insert(0, os.path.join(os.path.dirname(__file__), "..", "scripts"))
from agentclient import AgentClient

D = sys.argv[1] if len(sys.argv) > 1 else ".lethetic/agent"
results = []
def check(name, ok, info=""):
    ok = bool(ok); results.append(ok); print(("PASS " if ok else "FAIL ") + name, info)

# 1 handshake
c = AgentClient(D)
ack = c.connect()
check("handshake", ack["type"] == "hello_ack" and ack["protocol"] == 1 and ack["session_id"] and ack["lethetic_version"], ack["lethetic_version"])
check("unknown type -> error", c.request("bogus").get("code") == "unknown_type")
check("status", c.status()["state"] == "idle")

# 2 ping/pong both directions: lethetic pings us within ~6s; poll() answers automatically
pings = []
t0 = time.time()
while time.time() - t0 < 7:
    for m in c.poll(0.25):
        if m["type"] == "ping": pings.append(m)  # poll() already handled it
# (poll() consumes pings; verify via liveness instead)
check("peer stays alive over 7s with ping traffic", not c.peer_dead())
mid = c.send("ping"); got = None
for _ in range(20):
    for m in c.poll(0.25):
        if m.get("type") == "pong" and m.get("reply_to") == mid: got = m
    if got: break
check("ping answered with pong", got is not None)

# 3 controller killed and reconnected mid-turn (resume with since)
c.send("prompt", text="Write a file story.txt with a 120-word story about a lighthouse, then read it back with read_file and report its word count.")
seen_start = False; end = time.time() + 60
while time.time() < end and not seen_start:
    seen_start = any(m.get("type") == "turn_start" for m in c.poll(0.25))
last_seq = c.last_seq
c.close(); del c                       # controller 'dies' mid-turn
time.sleep(8)                          # lethetic keeps working; events are dropped while unconnected but kept in the ring
c2 = AgentClient(D)
ack2 = c2.connect(since=last_seq)
done = None; end = time.time() + 240
while time.time() < end and not done:
    for m in c2.poll(0.5):
        if m.get("type") == "prompt_done": done = m
check("reconnect mid-turn: resumed events then prompt_done", done is not None, (done or {}).get("text", "")[:60])
check("replayed events carry increasing seq", all(e["seq"] > last_seq for e in c2.events))
check("file written while controller was gone", os.path.exists("story.txt"))

# 4 dead peer: handshake then stay silent >15s; lethetic must reset to waiting
c3 = AgentClient(D); c3.connect()
time.sleep(20)                         # no pongs
c3.send("status")                      # without a fresh hello this must be ignored
silent = True
for _ in range(8):
    for m in c3.poll(0.25):
        if m.get("type") in ("status", "error"): silent = False
check("dead peer detected: no reply without new hello", silent)
c3.connect()
check("new hello after dead peer works", c3.status()["state"] == "idle")

# 5 does not wedge: prompt while the controller never reads
c3.send("prompt", text="Reply with exactly: ok")
t0 = time.time()
while time.time() - t0 < 30:
    time.sleep(1)                      # never poll
c3.close()
c4 = AgentClient(D); c4.connect()
check("actor not wedged by non-reading controller", c4.status()["state"] == "idle")
# 6 final event after a multi-turn tool run, even if another reader steals events
import threading
c5 = AgentClient(D); c5.connect()
stop = False
def thief():
    t = AgentClient(D); t.connect()      # second controller takes over the handshake and reads out
    end = time.time() + 15            # steals for 15 s, then goes away
    while not stop and time.time() < end: t.poll(0.05)
th = threading.Thread(target=thief, daemon=True)
th.start()
r = c5.run_prompt("Create file three.txt containing 3, then read it back with read_file, then answer with the word done.", timeout=240)
stop = True
check("multi-turn tool run ends with prompt_done (even with a competing reader)", r["ok"] and r["tool_calls"] >= 1 and r["text"].strip() != "", f"turns={r['turns']} tools={r['tool_calls']}")
print(f"{sum(results)}/{len(results)} passed"); sys.exit(0 if all(results) else 1)
