#!/usr/bin/env python3
"""Scan the real police metadata SQLite for color vocabulary coverage (V6 G09).

Reads every `audio_metadata.metadata_json` row, collects every `colorKey` /
`colorLabel` pair (including clothing part keys) and every color parameter slot,
then compares the observed vocabulary against the localization table compiled
into `src/police_status/color.rs`.

Usage:
  python3 -I scripts/v6_scan_metadata_colors.py <police-metadata.sqlite> \
      artifacts/v6/color_metadata_coverage.csv
"""

import csv
import json
import re
import sqlite3
import sys
import time
from collections import Counter, defaultdict
from pathlib import Path


def load_mapping(color_rs: Path):
    text = color_rs.read_text(encoding="utf-8")
    start = text.index("const COLORS:")
    end = text.index("];", start)
    pairs = re.findall(r'\("([^"]+)", "([^"]+)"\)', text[start:end])
    return dict(pairs)


def normalize_key(raw: str) -> str:
    parts = [
        part.lower()
        for part in re.split(r"[\s_-]+", raw.strip())
        if part
    ]
    if parts and parts[0] in ("a", "an", "the"):
        parts = parts[1:]
    return " ".join(parts)


def main():
    if len(sys.argv) != 3:
        print(__doc__, file=sys.stderr)
        return 2
    db_path, out_path = Path(sys.argv[1]), Path(sys.argv[2])
    mapping = load_mapping(Path(__file__).resolve().parent.parent / "src/police_status/color.rs")

    con = sqlite3.connect(f"file:{db_path}?mode=ro", uri=True)
    cur = con.cursor()
    key_labels = defaultdict(Counter)
    key_only = Counter()
    label_only = Counter()
    slot_keys = Counter()
    rows = 0
    bad = 0
    started = time.time()

    def walk(obj):
        if isinstance(obj, dict):
            color_key = obj.get("colorKey")
            color_label = obj.get("colorLabel")
            if isinstance(color_key, str):
                color_key = color_key.strip()
                if isinstance(color_label, str) and color_label.strip():
                    key_labels[color_key][color_label.strip()] += 1
                else:
                    key_only[color_key] += 1
            elif isinstance(color_label, str) and color_label.strip():
                label_only[color_label.strip()] += 1
            for value in obj.values():
                walk(value)
        elif isinstance(obj, list):
            for item in obj:
                walk(item)

    for _asset_id, metadata_json in cur.execute(
        "select asset_id, metadata_json from audio_metadata"
    ):
        rows += 1
        try:
            doc = json.loads(metadata_json)
        except Exception:
            bad += 1
            continue
        walk(doc)
        confirmed = doc.get("confirmed") or {}
        for param in confirmed.get("parameters") or []:
            if not isinstance(param, dict):
                continue
            slot = param.get("slot_name") or ""
            if re.search(r"colou?r", slot, re.I):
                value_en = param.get("value_en")
                value_zh = param.get("value_zh")
                if isinstance(value_en, str):
                    key = normalize_key(value_en)
                    slot_keys[key] += 1
                    if isinstance(value_zh, str) and value_zh.strip():
                        key_labels[key][value_zh.strip()] += 1

    observed = set(key_labels) | set(key_only) | set(slot_keys)
    out_path.parent.mkdir(parents=True, exist_ok=True)
    covered = 0
    uncovered = []
    with out_path.open("w", newline="", encoding="utf-8") as handle:
        writer = csv.writer(handle)
        writer.writerow(
            [
                "metadata_color_key",
                "normalized_key",
                "metadata_label_dominant",
                "metadata_labels",
                "color_key_occurrences",
                "slot_occurrences",
                "mapped_zh",
                "mapping_source",
                "status",
            ]
        )
        for key in sorted(observed):
            normalized = normalize_key(key)
            labels = Counter()
            labels.update(key_labels.get(key, Counter()))
            labels.update(key_labels.get(normalized, Counter()))
            dominant = labels.most_common(1)[0][0] if labels else ""
            mapped = mapping.get(normalized)
            if mapped is None:
                # Chinese labels already localized pass through localize_color().
                if any("一" <= ch <= "鿿" for ch in key):
                    mapped = key
                    source = "chinese_label"
                else:
                    uncovered.append(key)
                    source = "UNCOVERED"
            else:
                source = "color_rs_table"
                if mapping.get(normalized) == "亮色" and dominant and dominant != "亮色":
                    source = "color_rs_table_spec_g09_override"
            if mapped is not None:
                covered += 1
            writer.writerow(
                [
                    key,
                    normalized,
                    dominant,
                    "|".join(f"{label}:{count}" for label, count in labels.most_common()),
                    key_only.get(key, 0),
                    slot_keys.get(normalized, 0) + slot_keys.get(key, 0),
                    mapped or "",
                    source,
                    "PASS" if mapped is not None else "UNCOVERED",
                ]
            )
    summary = {
        "rows_scanned": rows,
        "parse_failures": bad,
        "elapsed_s": round(time.time() - started, 1),
        "observed_keys": len(observed),
        "covered_keys": covered,
        "uncovered_keys": uncovered,
        "label_only_unexpected": len(label_only),
        "status": "PASS" if not uncovered else "FAIL",
    }
    print(json.dumps(summary, ensure_ascii=False))
    return 0 if not uncovered else 1


if __name__ == "__main__":
    raise SystemExit(main())
