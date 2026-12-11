#!/usr/bin/env python3
"""Stdlib client for lethetic --agentmode (protocol: docs/agentmode.md).

CLI:  agentclient.py [--dir .lethetic/agent] status | prompt TEXT | cancel | watch
Library: from agentclient import AgentClient
"""
import argparse, json, os, select, sys, time, uuid

PING_EVERY, DEAD_AFTER, STATUS_EVERY = 5.0, 15.0, 20.0


class AgentClient:
    def __init__(self, dir=".lethetic/agent", log=None):
        self.dir = dir
        self.log = log or (lambda *_: None)
        self.fin = self.fout = None
        self.buf = b""
        self.last_rx = self.last_ping = time.time()
        self.last_seq = 0
        self.events = []          # every event seen, in order
        self.ack = None
        self._n = 0

    # -- connection -------------------------------------------------------
    def connect(self, since=None, timeout=10.0):
        """(Re)open the pipes and run the hello/hello_ack handshake."""
        self.close()
        # O_RDWR never blocks on open and never reports EOF; liveness is ping/pong.
        self.fout = os.open(os.path.join(self.dir, "in"), os.O_RDWR | os.O_NONBLOCK)
        self.fin = os.open(os.path.join(self.dir, "out"), os.O_RDWR | os.O_NONBLOCK)
        self.buf = b""
        hid = self._id()
        # Leading newline terminates any half line a dead predecessor left behind.
        self._write_raw(b"\n" + self._line({"type": "hello", "id": hid, "protocol": 1,
                                            "client": "agentclient.py", **({"since": since} if since is not None else {})}))
        end = time.time() + timeout
        while time.time() < end:
            for m in self.poll(0.25):
                if m.get("type") == "hello_ack" and m.get("reply_to") == hid:
                    self.ack = m
                    self.last_rx = self.last_ping = time.time()
                    return m
        raise TimeoutError("no hello_ack (is lethetic running with --agentmode?)")

    def reconnect(self, resume=True, timeout=10.0):
        return self.connect(since=self.last_seq if resume else None, timeout=timeout)

    def close(self):
        for fd in (self.fin, self.fout):
            if fd is not None:
                try: os.close(fd)
                except OSError: pass
        self.fin = self.fout = None

    # -- io ---------------------------------------------------------------
    def _id(self):
        self._n += 1
        return f"c-{os.getpid()}-{self._n}"

    @staticmethod
    def _line(obj):
        return (json.dumps(obj) + "\n").encode()

    def _write_raw(self, data):
        end = time.time() + 5
        while data:
            try:
                n = os.write(self.fout, data); data = data[n:]
            except BlockingIOError:
                if time.time() > end: raise TimeoutError("in pipe full")
                time.sleep(0.02)

    def send(self, type, **fields):
        mid = self._id()
        self._write_raw(self._line({"type": type, "id": mid, **fields}))
        return mid

    def poll(self, timeout=0.25):
        """Read what is available; answer pings; send our own; return messages."""
        out = []
        r, _, _ = select.select([self.fin], [], [], timeout)
        if r:
            try: chunk = os.read(self.fin, 65536)
            except BlockingIOError: chunk = b""
            self.buf += chunk
            while b"\n" in self.buf:
                raw, self.buf = self.buf.split(b"\n", 1)
                try: m = json.loads(raw)
                except ValueError: continue
                self.last_rx = time.time()
                t = m.get("type")
                if t == "ping":
                    self.send("pong", reply_to=m.get("id")); continue
                if t == "pong": out.append(m); continue
                if "seq" in m:
                    self.last_seq = max(self.last_seq, m["seq"]); self.events.append(m)
                out.append(m)
        if time.time() - self.last_ping >= PING_EVERY:
            self.last_ping = time.time(); self.send("ping")
        return out

    def peer_dead(self):
        return time.time() - self.last_rx > DEAD_AFTER

    # -- requests ---------------------------------------------------------
    def request(self, type, timeout=10.0, **fields):
        mid = self.send(type, **fields)
        end = time.time() + timeout
        while time.time() < end:
            for m in self.poll(0.25):
                if m.get("reply_to") == mid:
                    return m
        raise TimeoutError(f"no reply to {type}")

    def status(self): return self.request("status")

    def recover(self, since, wait=3.0):
        """FIFOs have one reader per byte: if another process read `out` (a second
        client, a debugging cat), events were stolen. Re-handshake and replay
        everything after `since` from lethetic's ring; returns the replayed events."""
        self.connect(since=since)
        got, end = [], time.time() + wait
        while time.time() < end:
            got += [m for m in self.poll(0.25) if "seq" in m]
        return got

    def run_prompt(self, text, timeout=900.0, on_event=None):
        """Send a prompt, wait for prompt_done; survive a dead peer by reconnecting."""
        start_seq = self.last_seq
        ack = self.request("prompt", text=text)
        if ack.get("type") != "prompt_ack":
            return {"ok": False, "error": ack}
        t0 = time.time()
        seen = []
        last_check = time.time()
        while time.time() - t0 < timeout:
            for m in self.poll(0.5):
                if "seq" in m:
                    seen.append(m)
                    if on_event: on_event(m)
                    if m["type"] == "prompt_done":
                        return self._summary(seen, time.time() - t0, True)
            if self.peer_dead():
                self.reconnect()
            if time.time() - last_check >= STATUS_EVERY:
                last_check = time.time()
                try:
                    idle = self.status().get("state") == "idle"
                except TimeoutError:
                    idle = False        # actor busy/slow: keep waiting
                if idle:                # idle but no prompt_done seen: events were lost
                    replay = self.recover(start_seq)
                    seen = replay or seen
                    if any(m["type"] == "prompt_done" for m in seen):
                        return self._summary(seen, time.time() - t0, True)
        return self._summary(seen, time.time() - t0, False)

    @staticmethod
    def _summary(evs, wall, done):
        ends = [e for e in evs if e["type"] == "turn_end"]
        res = [e for e in evs if e["type"] == "tool_result"]
        final = next((e.get("text", "") for e in reversed(evs) if e["type"] == "prompt_done"), "")
        return {"ok": done, "wall": wall, "text": final, "turns": len(ends),
                "tool_calls": sum(e["type"] == "tool_call" for e in evs),
                "tool_errors": sum(bool(e.get("is_error")) for e in res),
                "completion_tokens": sum(e.get("completion_tokens") or 0 for e in ends),
                "prompt_tokens": sum(e.get("prompt_tokens") or 0 for e in ends),
                "errors": [e for e in evs if e["type"] == "error"],
                "tools": [(e["type"], e.get("tool"), e.get("args", "")) for e in evs if e["type"] == "tool_call"]}


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--dir", default=".lethetic/agent")
    ap.add_argument("--timeout", type=float, default=900)
    ap.add_argument("cmd", choices=["status", "prompt", "cancel", "watch"])
    ap.add_argument("text", nargs="*")
    a = ap.parse_args()
    c = AgentClient(a.dir)
    ack = c.connect()
    print("connected:", json.dumps(ack), file=sys.stderr)
    if a.cmd == "status": print(json.dumps(c.status()))
    elif a.cmd == "cancel": print(json.dumps(c.request("cancel")))
    elif a.cmd == "prompt":
        r = c.run_prompt(" ".join(a.text), a.timeout, on_event=lambda m: print(json.dumps(m), file=sys.stderr))
        print(json.dumps(r, indent=2)); sys.exit(0 if r["ok"] else 1)
    else:
        while True:
            for m in c.poll(1):
                print(json.dumps(m), flush=True)
            if c.peer_dead(): c.reconnect()


if __name__ == "__main__":
    main()
