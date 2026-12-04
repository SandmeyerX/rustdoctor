#!/usr/bin/env python3
"""Build the v0 smoke set from tracing units and a 30B baseline.

The smoke set is intentionally small and dev-only. It exists to catch gross
structural regressions cheaply, not to support statistical claims.

Selection is deterministic (fixed seed), stratified by Markdown feature and by
rustdoc item kind, and restricted to units that the baseline passes the L0
structural gate on. The baseline translation is stored as a **silver**
reference: it is model output, not human gold.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import random
import re
from collections import Counter
from pathlib import Path

SEED = 20261204
CORE_TARGET = 30

FEATURE_PLAN = [
    ("table", 1),
    ("image", 2),
    ("list", 4),
    ("long", 5),
    ("short", 4),
    ("code_block", 6),
    ("refdef", 6),
    ("link", 5),
    ("heading", 4),
    ("pure_text", 3),
    ("inline_code", 4),
]


def read_jsonl(path: Path) -> list[dict]:
    records = []
    with path.open(encoding="utf-8") as handle:
        for line in handle:
            line = line.strip()
            if line:
                records.append(json.loads(line))
    return records


def write_jsonl(path: Path, records: list[dict]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("w", encoding="utf-8", newline="\n") as handle:
        for record in records:
            handle.write(json.dumps(record, ensure_ascii=False) + "\n")


def sha256(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1 << 20), b""):
            digest.update(chunk)
    return digest.hexdigest()


def extract_features(source: str) -> dict[str, bool]:
    fences = len(re.findall(r"(?m)^\s{0,3}```", source)) // 2
    inline = len(re.findall(r"`[^`\n]+`", source))
    has_code = fences > 0 or bool(re.search(r"(?m)^(?: {4}|\t)\S", source))
    has_refdef = bool(re.search(r"(?m)^\[[^\]\n]+\]:", source))
    has_link = has_refdef or bool(re.search(r"\]\(", source)) or bool(
        re.search(r"https?://", source)
    )
    has_table = bool(re.search(r"(?m)^\s*\|.*\|\s*$", source))
    has_heading = bool(re.search(r"(?m)^#{1,6} ", source))
    has_list = bool(re.search(r"(?m)^\s*(?:[-*+]|\d+\.)\s", source))
    has_image = "![" in source
    long = len(source) >= 1800
    short = len(source) <= 150
    pure_text = not any(
        [has_code, inline, has_refdef, has_link, has_table, has_heading, has_list, has_image]
    )
    return {
        "code_block": has_code,
        "inline_code": inline > 0,
        "refdef": has_refdef,
        "link": has_link,
        "table": has_table,
        "heading": has_heading,
        "list": has_list,
        "image": has_image,
        "long": long,
        "short": short,
        "pure_text": pure_text,
    }


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--units", default="samples/units/tracing.jsonl")
    parser.add_argument("--baseline", default="samples/tr/tracing.json")
    parser.add_argument("--eval-report", default="out/eval_tracing_30b.json")
    parser.add_argument("--out-dir", default="bench/v0")
    args = parser.parse_args()

    units_path = Path(args.units)
    baseline_path = Path(args.baseline)
    report_path = Path(args.eval_report)
    out_dir = Path(args.out_dir)

    units = read_jsonl(units_path)
    baseline = {record["id"]: record for record in read_jsonl(baseline_path)}
    report = json.loads(report_path.read_text(encoding="utf-8"))
    report_units = {unit["id"]: unit for unit in report["units"]}
    passed = {unit_id for unit_id, unit in report_units.items() if unit["passed"]}

    eligible = [
        unit
        for unit in units
        if unit["id"] in baseline
        and baseline[unit["id"]]["status"] == "ok"
        and unit["id"] in report_units
    ]
    challenge = sorted(
        (unit for unit in eligible if unit["id"] not in passed),
        key=lambda unit: unit["path"],
    )
    core_pool = [unit for unit in eligible if unit["id"] in passed]
    if len(core_pool) < CORE_TARGET:
        raise SystemExit(f"only {len(core_pool)} core units, need {CORE_TARGET}")

    features = {unit["id"]: extract_features(unit["source"]) for unit in eligible}
    by_id = {unit["id"]: unit for unit in eligible}

    rng = random.Random(SEED)
    selected: list[dict] = []
    reasons: dict[str, str] = {}
    kind_counts: Counter[str] = Counter()

    def pick(candidates: list[dict], reason: str) -> None:
        candidates = [unit for unit in candidates if unit["id"] not in reasons]
        if not candidates:
            return
        rng.shuffle(candidates)
        candidates.sort(key=lambda unit: kind_counts[unit["kind"]])
        unit = candidates[0]
        selected.append(unit)
        reasons[unit["id"]] = reason
        kind_counts[unit["kind"]] += 1

    for feature, quota in FEATURE_PLAN:
        while sum(1 for reason in reasons.values() if reason == feature) < quota:
            if len(selected) >= CORE_TARGET:
                break
            candidates = [unit for unit in core_pool if features[unit["id"]][feature]]
            before = len(selected)
            pick(candidates, feature)
            if len(selected) == before:
                break

    # Guarantee that every rustdoc item kind present in the pool is represented
    # before filling the remaining slots by diversity.
    for kind in sorted({unit["kind"] for unit in core_pool}):
        if len(selected) >= CORE_TARGET:
            break
        if kind_counts[kind] == 0:
            pick([unit for unit in core_pool if unit["kind"] == kind], f"kind:{kind}")

    while len(selected) < CORE_TARGET:
        pick(core_pool, "fill")

    for unit in challenge:
        error_checks = {
            finding["check"]
            for finding in report_units[unit["id"]]["findings"]
            if finding["severity"] == "error"
        }
        priority = [
            "placeholder_leak",
            "refdef",
            "link_url",
            "bare_url",
            "code_block",
            "block_skeleton",
            "table_shape",
            "heading",
            "inline_code",
            "empty_translation",
            "translation_status",
        ]
        first_error = next((check for check in priority if check in error_checks), "structure")
        selected.append(unit)
        reasons[unit["id"]] = f"challenge:{first_error}"

    smoke_units = [by_id[unit_id] for unit_id in reasons]
    silver_refs = [
        {**baseline[unit["id"]], "reference_ok": unit["id"] in passed}
        for unit in smoke_units
    ]

    out_dir.mkdir(parents=True, exist_ok=True)
    write_jsonl(out_dir / "smoke_units.jsonl", smoke_units)
    write_jsonl(out_dir / "silver_refs.jsonl", silver_refs)

    feature_counts = Counter()
    for unit in smoke_units:
        for feature, present in features[unit["id"]].items():
            if present:
                feature_counts[feature] += 1

    manifest = {
        "schema_version": 1,
        "created": "2026-12-04",
        "seed": SEED,
        "core_units": CORE_TARGET,
        "challenge_units": len(challenge),
        "total_units": len(smoke_units),
        "source_units": str(units_path),
        "source_units_sha256": sha256(units_path),
        "baseline": str(baseline_path),
        "baseline_sha256": sha256(baseline_path),
        "baseline_eval_report": str(report_path),
        "reference_kind": "silver-30b",
        "caveat": (
            "The reference is Hy-MT3-30B-A3B model output, not human gold. "
            "chrF++ against it measures similarity/regression only and must not "
            "be reported as absolute translation quality."
        ),
        "challenge_note": (
            "Challenge units are baseline status=ok units that fail the L0 gate. "
            "Their silver reference has reference_ok=false and chrF++ must skip them; "
            "they exist to keep the structural gate sensitive to known failure modes."
        ),
        "selection_rule": (
            "Deterministic seeded greedy cover over Markdown features, then "
            "rustdoc kind coverage, then fill; core units are baseline status=ok "
            "and L0-passing, challenge units are baseline status=ok and L0-failing."
        ),
        "feature_counts": dict(sorted(feature_counts.items())),
        "kind_counts": dict(sorted(Counter(unit["kind"] for unit in smoke_units).items())),
        "units": [
            {
                "id": unit["id"],
                "path": unit["path"],
                "kind": unit["kind"],
                "chars": len(unit["source"]),
                "reason": reasons[unit["id"]],
                "reference_ok": unit["id"] in passed,
                "features": [name for name, present in features[unit["id"]].items() if present],
            }
            for unit in smoke_units
        ],
    }
    (out_dir / "manifest.json").write_text(
        json.dumps(manifest, ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
    )

    print(f"eligible: {len(eligible)} (core {len(core_pool)}, challenge {len(challenge)})")
    print(f"selected: {len(smoke_units)}")
    print(f"features: {dict(sorted(feature_counts.items()))}")
    print(f"kinds: {dict(sorted(Counter(unit['kind'] for unit in smoke_units).items()))}")
    print(f"challenge: {', '.join(unit['path'] for unit in challenge)}")
    print(f"-> {out_dir / 'smoke_units.jsonl'}")
    print(f"-> {out_dir / 'silver_refs.jsonl'}")
    print(f"-> {out_dir / 'manifest.json'}")


if __name__ == "__main__":
    main()
