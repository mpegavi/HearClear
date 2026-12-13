#!/usr/bin/env python3
"""Dump the upstream police facts for every reviewed fixture document.

The upstream project keeps its reviewed police annotations in a catalogue and
projects them into HUD facts with `gamesub.police_metadata.project()`.  That
projection is the oracle this repository compares against: our Rust port of
the same rules has to agree with it, fact by fact.

The script is offline and read-only.  It imports the upstream package from a
checkout path, walks every fixture document that carries a `ui_annotation`,
and writes one JSON file per upstream branch:

    {
      "branch": "2.2.5",
      "cases": [
        {
          "id": "audio_100417000_00b9d653",
          "document": { ...the upstream document verbatim... },
          "upstream_effects": [ {target, operation, values, qualifiers}, ... ],
          "upstream_accepted": true
        }
      ]
    }

Usage:
    python3 scripts/upstream_effects_dump.py --upstream ../reference/Veyra-2.2.5/scripts/gamesub \
        --out tests/data/upstream_effects_2_2_5.json
"""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path


def load_upstream(gamesub_root: Path):
    python_root = gamesub_root / "python"
    sys.path.insert(0, str(python_root))
    from gamesub.police_metadata import project  # noqa: E402  (path set above)

    return project


# The keys our port reads. Everything else is dropped so the committed
# fixture stays small and stays a pure interface description.
KEEP_CONFIRMED = [
    "parameters",
    "events",
    "grammar_expansions",
    "native_rule_hashes",
    "utterance_en",
    "speech_context_name",
]


def prune(document: dict) -> dict:
    """Keep only the fields the port reads."""
    out = {
        "category": document.get("category"),
        "metadata_status": document.get("metadata_status"),
    }
    confirmed = document.get("confirmed") or {}
    out["confirmed"] = {
        key: confirmed[key] for key in KEEP_CONFIRMED if key in confirmed
    }
    out["ui_annotation"] = document.get("ui_annotation") or {}
    return out


def iter_fixture_documents(fixtures: Path):
    for path in sorted(fixtures.glob("*.json")):
        payload = json.loads(path.read_text(encoding="utf-8"))
        if not isinstance(payload, dict):
            continue
        for asset_id, document in payload.items():
            if isinstance(document, dict) and "ui_annotation" in document:
                yield path.name, asset_id, document


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--upstream", required=True, type=Path, help=".../scripts/gamesub")
    parser.add_argument("--out", required=True, type=Path)
    parser.add_argument("--branch", default="", help="label stored in the output file")
    parser.add_argument(
        "--allow",
        action="append",
        default=[],
        metavar="SUBSTRING",
        help="a documented difference the parity test may ignore (repeatable)",
    )
    args = parser.parse_args()

    project = load_upstream(args.upstream)
    fixtures = args.upstream / "tests" / "fixtures"
    cases = []
    for source, asset_id, document in iter_fixture_documents(fixtures):
        projection = project(document)
        effects = projection.get("_ui_effects") or []
        cases.append(
            {
                "id": asset_id,
                "source": source,
                "document": prune(document),
                "upstream_effects": effects,
                "upstream_accepted": bool(effects),
            }
        )
    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_text(
        json.dumps(
            {
                "branch": args.branch or args.upstream.parent.name,
                "allowed_differences": args.allow,
                "cases": cases,
            },
            ensure_ascii=False,
            indent=1,
        )
        + "\n",
        encoding="utf-8",
    )
    print(f"{len(cases)} documents -> {args.out}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
