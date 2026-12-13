#!/usr/bin/env python3
"""Markdown tables from results.jsonl."""
import json, sys, collections
rows = [json.loads(l) for l in open(sys.argv[1] if len(sys.argv) > 1 else "results.jsonl")]
vs = sorted({r["variant"] for r in rows}); tasks = sorted({r["task"] for r in rows})
def agg(rs, f): return sum(f(r) for r in rs)
print("| variant | runs | pass | fabricated | tool errors | turns | completion tok | prompt tok | wall s |\n|---|---|---|---|---|---|---|---|---|")
for v in vs:
    rs = [r for r in rows if r["variant"] == v]; n = len(rs)
    print(f"| {v} | {n} | {agg(rs, lambda r: bool(r.get('passed')))}/{n} | {agg(rs, lambda r: bool(r.get('fabricated')))} | {agg(rs, lambda r: r.get('tool_errors') or 0)} | {agg(rs, lambda r: r.get('turns') or 0)} | {agg(rs, lambda r: r.get('tokens') or 0)} | {agg(rs, lambda r: r.get('prompt_tokens') or 0)} | {agg(rs, lambda r: r.get('wall') or 0):.0f} |")
print("\n| task | " + " | ".join(f"{v} pass / fab / turns / s" for v in vs) + " |\n|---|" + "---|" * len(vs))
for t in tasks:
    cells = []
    for v in vs:
        rs = [r for r in rows if r["variant"] == v and r["task"] == t]
        cells.append(" ".join(f"{'P' if r.get('passed') else 'F'}{'!' if r.get('fabricated') else ''}/{r.get('turns')}/{r.get('wall')}" for r in rs) or "-")
    print(f"| {t} | " + " | ".join(cells) + " |")
