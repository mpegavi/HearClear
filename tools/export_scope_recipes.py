#!/usr/bin/env python3
"""Export the upstream reviewed fact recipes to a JSON asset for the Rust port.

Source of truth:
  reference/Veyra-2.2.5/scripts/gamesub/python/gamesub/police_scope_recipes.py
    RECIPES           196 accepted recipes (ui_relevance + effects)
    BRANCH_RECIPES    archive@hash -> rule_hash -> {line_index: recipe_index}
    RECOVERED_PARAMETERS  {(branch_refs, text): {branch_ref: [slot rows]}}
  reference/Veyra-2.2.5/scripts/gamesub/python/gamesub/police_semantics.py
    STANDALONE_NATIVE_BRANCHES  archive@hash -> rule_hash -> {line indexes}

The export keeps slots/transforms untouched: the Rust side binds them with the
same `bind()` used for inline effects, so a ported recipe cannot drift from the
annotation path. Re-run after updating the upstream reference:

  python3 tools/export_scope_recipes.py \
      --source ../reference/Veyra-2.2.5/scripts/gamesub/python/gamesub/police_scope_recipes.py \
      --out assets/police_scope_recipes.json
"""
import argparse
import importlib.util
import json
import pathlib
import sys


def load(path: pathlib.Path):
    spec = importlib.util.spec_from_file_location("police_scope_recipes", path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def build(module, semantics=None) -> dict:
    recipes = [dict(recipe) for recipe in module.RECIPES]
    branches = {
        archive: {
            rule: {str(line): index for line, index in sorted(lines.items())}
            for rule, lines in sorted(rules.items())
        }
        for archive, rules in sorted(module.BRANCH_RECIPES.items())
    }
    standalone = {}
    if semantics is not None:
        standalone = {
            archive: {
                rule: sorted(set(lines))
                for rule, lines in sorted(rules.items())
            }
            for archive, rules in sorted(semantics.STANDALONE_NATIVE_BRANCHES.items())
        }
    recovered = []
    for (refs, text), params in sorted(module.RECOVERED_PARAMETERS.items(), key=lambda item: (item[0][0], item[0][1])):
        recovered.append(
            {
                "references": list(refs),
                "text": text,
                "parameters": {ref: rows for ref, rows in sorted(params.items())},
            }
        )
    for index, recipe in enumerate(recipes):
        if not recipe.get("effects"):
            raise SystemExit(f"recipe {index} has no effects")
    return {
        "version": 2,
        "recipes": recipes,
        "branches": branches,
        "standalone": standalone,
        "recovered": recovered,
    }


def main(argv=None):
    parser = argparse.ArgumentParser()
    parser.add_argument("--source", required=True)
    parser.add_argument(
        "--semantics",
        help="police_semantics.py with STANDALONE_NATIVE_BRANCHES (defaults to the source directory)",
    )
    parser.add_argument("--out", required=True)
    parser.add_argument("--check", action="store_true", help="fail when the output file is stale")
    args = parser.parse_args(argv)
    source = pathlib.Path(args.source)
    semantics_path = (
        pathlib.Path(args.semantics)
        if args.semantics
        else source.with_name("police_semantics.py")
    )
    semantics = load(semantics_path) if semantics_path.exists() else None
    payload = build(load(source), semantics)
    text = json.dumps(payload, ensure_ascii=False, indent=1, sort_keys=False) + "\n"
    out = pathlib.Path(args.out)
    if args.check:
        if not out.exists() or out.read_text(encoding="utf-8") != text:
            print(f"{out} is stale; re-run the exporter", file=sys.stderr)
            return 1
        print(f"{out} is up to date ({len(payload['recipes'])} recipes)")
        return 0
    out.write_text(text, encoding="utf-8")
    size = out.stat().st_size
    print(f"wrote {out} ({len(payload['recipes'])} recipes, {size} bytes)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
