#!/usr/bin/env python3
"""V6 基线导出：解析 L21 实机日志并写出 artifacts/v6/log_baseline.json。

用法:
  python3 -I scripts/v6_export_baseline.py \
      /Users/mpeg/Downloads/hearclear-82b7e32f6bec.log artifacts/v6/log_baseline.json

只做客观统计；累计差值为日志首条诊断到末条诊断的差，不含首条报告以前的运行量。
"""
from __future__ import annotations

import json
import re
import statistics
import sys
from pathlib import Path

CHANNELS = {
    "music": "music",
    "radio": "radio",
    "npc": "npc",
    "police_unified": "police",
}

LINE_RE = re.compile(r"^(?P<channel>\w+) diagnostics: (?P<body>.*)$")
KV_INT = re.compile(r"(?P<key>[a-z_]+) (?P<value>-?\d+)(?![.\d])")


def parse_line(channel: str, body: str) -> dict:
    out: dict = {"channel": channel}
    out["caption"] = "caption=true" in body
    m = re.search(r"gaps=(\d+) late=(\d+)", body)
    if m:
        out["gaps"] = int(m.group(1))
        out["late"] = int(m.group(2))
    m = re.search(r"peak=([-\d.]+) dBFS", body)
    if m:
        out["peak_dbfs"] = float(m.group(1))
    m = re.search(r"probe_ms last (\d+) max (\d+)", body)
    if m:
        out["probe_last_ms"] = int(m.group(1))
        out["probe_max_ms"] = int(m.group(2))
    m = re.search(r"queries=(\d+)", body)
    if m:
        out["analyses"] = int(m.group(1))
    for key in (
        "queries",
        "windows",
        "below_votes",
        "no_candidate",
        "matched",
    ):
        m = re.search(rf"(?<![a-z_]){key} (\d+)", body)
        if m:
            out[key] = int(m.group(1))
    m = re.search(r"top (\d+) votes", body)
    if m:
        out["top_votes"] = int(m.group(1))
    if channel == "police":
        m = re.search(r"search_ms last (\d+) max (\d+)", body)
        if m:
            out["search_ms_last"] = int(m.group(1))
            out["search_ms_max"] = int(m.group(2))
        for key in ("submitted", "replaced", "superseded", "searched", "stale"):
            m = re.search(rf"discovery {key} (\d+)", body)
            if m:
                out[f"discovery_{key}"] = int(m.group(1))
        for key in ("epoch", "cfg", "views", "overload"):
            m = re.search(rf"sched {key} (\d+)", body)
            if m:
                out[f"sched_{key}"] = int(m.group(1))
        for queue in ("police_fast", "police_rescue"):
            m = re.search(
                rf"{queue} sub (\d+) rep (\d+) sup (\d+) pub (\d+) exp (\d+) "
                rf"skip (\d+) inv (\d+) rate (\d+) budget (\d+) depth (\d+)",
                body,
            )
            if m:
                names = (
                    "sub",
                    "rep",
                    "sup",
                    "pub",
                    "exp",
                    "skip",
                    "inv",
                    "rate",
                    "budget",
                    "depth",
                )
                for name, value in zip(names, m.groups()):
                    out[f"{queue}_{name}"] = int(value)
        m = re.search(
            r"residual req (\d+) nom (\d+) ver (\d+) rej (\d+) pub (\d+) "
            r"att (\d+) sup (\d+) thr (\d+) que (\d+) exp (\d+)",
            body,
        )
        if m:
            for name, value in zip(
                ("req", "nom", "ver", "rej", "pub", "att", "sup", "thr", "que", "exp"),
                m.groups(),
            ):
                out[f"residual_{name}"] = int(value)
        m = re.search(
            r"cands fast (\d+) rescue (\d+) residual (\d+) stream (\d+) dup (\d+) "
            r"view (\d+) exp (\d+) budget (\d+) ver (\d+) vfail (\d+) main (\d+) "
            r"second (\d+) second_rej (\d+)",
            body,
        )
        if m:
            names = (
                "fast",
                "rescue",
                "residual",
                "stream",
                "dup",
                "view",
                "exp",
                "budget",
                "ver",
                "vfail",
                "main",
                "second",
                "second_rej",
            )
            cands = {}
            for name, value in zip(names, m.groups()):
                cands[name] = int(value)
            out["cands"] = cands
        m = re.search(r"card (.*)$", body)
        if m:
            out["card"] = m.group(1)
    return out


def parse_log(path: Path) -> dict:
    by_channel: dict[str, list[dict]] = {}
    captions: list[dict] = []
    for number, raw in enumerate(
        path.read_text(encoding="utf-8", errors="replace").splitlines(), 1
    ):
        m = LINE_RE.match(raw)
        if not m:
            if raw.startswith("police_unified caption matched"):
                audio = re.search(r"audio_id=(\S+)\)", raw)
                captions.append(
                    {"line": number, "kind": "caption_matched", "audio_id": audio.group(1) if audio else None}
                )
            elif raw.startswith("police_unified caption"):
                captions.append({"line": number, "kind": "caption", "raw": raw})
            continue
        channel = CHANNELS.get(m.group("channel"))
        if channel is None:
            continue
        parsed = parse_line(channel, m.group("body"))
        parsed["line"] = number
        by_channel.setdefault(channel, []).append(parsed)

    channels: dict = {}
    for channel, rows in by_channel.items():
        probe_last = [r["probe_last_ms"] for r in rows if "probe_last_ms" in r]
        probe_max = [r["probe_max_ms"] for r in rows if "probe_max_ms" in r]
        channels[channel] = {
            "reports": len(rows),
            "analyses_sum": sum(r.get("analyses", 0) for r in rows),
            "interval_queries_sum": sum(r.get("queries", 0) for r in rows),
            "matched_observations_sum": sum(r.get("matched", 0) for r in rows),
            "caption_true_reports": sum(1 for r in rows if r.get("caption")),
            "gaps_sum": sum(r.get("gaps", 0) for r in rows),
            "late_sum": sum(r.get("late", 0) for r in rows),
            "probe_last_ms_median": statistics.median(probe_last) if probe_last else None,
            "probe_max_ms_max": max(probe_max) if probe_max else None,
            "first_line": rows[0]["line"],
            "last_line": rows[-1]["line"],
        }

    police = by_channel.get("police", [])
    cumulative: dict = {"note": "first-to-last diagnostics delta; pre-first-report volume excluded"}
    if police:
        first, last = police[0], police[-1]
        for key in first:
            if key in (
                "channel",
                "line",
                "caption",
                "card",
                "cands",
                "analyses",
                "queries",
                "windows",
                "below_votes",
                "no_candidate",
                "matched",
                "top_votes",
                "probe_last_ms",
                "probe_max_ms",
                "gaps",
                "late",
                "peak_dbfs",
                "search_ms_last",
                "search_ms_max",
            ):
                continue
            if key in last:
                cumulative[key] = {"first": first[key], "last": last[key], "delta": last[key] - first[key]}
        if "sched_epoch" in first and "sched_epoch" in last:
            cumulative["sched_epoch_note"] = {
                "first": first["sched_epoch"],
                "last": last["sched_epoch"],
                "delta": last["sched_epoch"] - first["sched_epoch"],
            }

    def sum_field(key: str) -> int:
        return sum(r.get(key, 0) for r in police)

    residual_totals = {
        key: sum_field(f"residual_{key}")
        for key in ("req", "nom", "ver", "rej", "pub", "att", "sup", "thr", "que", "exp")
    }
    cands_keys = (
        "fast",
        "rescue",
        "residual",
        "stream",
        "dup",
        "view",
        "exp",
        "budget",
        "ver",
        "vfail",
        "main",
        "second",
        "second_rej",
    )
    cands_totals = {
        key: sum(r.get("cands", {}).get(key, 0) for r in police) for key in cands_keys
    }
    cards = sorted({r.get("card", "") for r in police if r.get("card")})
    stages: dict[str, int] = {}
    # stage normal / recovery / degraded 只出现在原始行；重新扫描一次。
    for raw in path.read_text(encoding="utf-8", errors="replace").splitlines():
        if raw.startswith("police_unified diagnostics:"):
            m = re.search(r"stage (\w+)", raw)
            if m:
                stages[m.group(1)] = stages.get(m.group(1), 0) + 1

    return {
        "source_log": path.name,
        "source_lines": len(path.read_text(encoding="utf-8", errors="replace").splitlines()),
        "channels": channels,
        "police_cumulative_delta": cumulative,
        "police_residual_interval_totals": residual_totals,
        "police_cands_interval_totals": cands_totals,
        "police_stage_reports": stages,
        "police_caption_matched_events": [
            c for c in captions if c["kind"] == "caption_matched"
        ],
        "police_caption_state_lines": [
            c for c in captions if c["kind"] == "caption"
        ],
        "police_card_texts_observed": cards,
        "known_baseline_defects": [
            "search_ms last/max hardcoded 0 despite real worker work",
            "npc_startup submitted/run always 0 (Completion mode default)",
            "police epoch 558->628 caused by per-tick quiet reset (source defect, verified by G06 tests)",
            "published/run counters are result-envelope counts, not confirmed recognitions",
        ],
    }


def main() -> int:
    if len(sys.argv) != 3:
        print("usage: v6_export_baseline.py <log> <out.json>", file=sys.stderr)
        return 2
    result = parse_log(Path(sys.argv[1]))
    out = Path(sys.argv[2])
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(json.dumps(result, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    print(f"wrote {out}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
