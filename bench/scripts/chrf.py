#!/usr/bin/env python3
# /// script
# requires-python = ">=3.11"
# dependencies = ["sacrebleu==2.4.3"]
# ///
"""chrF++ / BLEU for rustdoctor translation output.

v0 uses a **silver** reference (30B model output), so these scores measure
similarity to the baseline, not absolute translation quality. The script says
so in every report.

Usage:
    uv run bench/scripts/chrf.py \
        --hyp out/smoke_7b.jsonl \
        --ref bench/v0/silver_refs.jsonl

The output JSON is intentionally self-describing: it records the reference
kind, metric parameters, skipped units and bootstrap settings.
"""

from __future__ import annotations

import argparse
import json
import math
import random
from pathlib import Path

from sacrebleu.metrics import BLEU, CHRF


def read_jsonl(path: Path) -> list[dict]:
    records = []
    with path.open(encoding="utf-8") as handle:
        for line in handle:
            line = line.strip()
            if line:
                records.append(json.loads(line))
    return records


def percentile(sorted_values: list[float], fraction: float) -> float:
    if not sorted_values:
        return 0.0
    position = (len(sorted_values) - 1) * fraction
    lower = math.floor(position)
    upper = math.ceil(position)
    if lower == upper:
        return sorted_values[lower]
    weight = position - lower
    return sorted_values[lower] * (1.0 - weight) + sorted_values[upper] * weight


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--hyp", required=True)
    parser.add_argument("--ref", required=True)
    parser.add_argument("--out", help="write a JSON report here")
    parser.add_argument("--reference-kind", default="silver-30b")
    parser.add_argument("--bootstrap", type=int, default=10_000)
    parser.add_argument("--seed", type=int, default=20261204)
    parser.add_argument("--worst", type=int, default=5)
    args = parser.parse_args()

    hypotheses = read_jsonl(Path(args.hyp))
    references = read_jsonl(Path(args.ref))
    ref_by_id = {record["id"]: record for record in references}

    skipped_status = 0
    skipped_missing = 0
    skipped_reference = 0
    aligned: list[tuple[dict, dict]] = []
    seen: set[str] = set()
    for record in hypotheses:
        if record["id"] in seen:
            continue
        seen.add(record["id"])
        reference = ref_by_id.get(record["id"])
        if reference is None:
            skipped_missing += 1
            continue
        if reference.get("reference_ok", True) is False:
            skipped_reference += 1
            continue
        if record.get("status", "ok") != "ok":
            skipped_status += 1
            continue
        aligned.append((record, reference))

    if not aligned:
        raise SystemExit("no aligned units: check ids and status")

    hyps = [record["translation"] for record, _ in aligned]
    refs = [reference["translation"] for _, reference in aligned]

    chrf = CHRF(char_order=6, word_order=2, beta=2)
    bleu = BLEU(tokenize="zh")

    # Pre-compute segment statistics once so bootstrap resampling only sums
    # integers. This relies on sacrebleu's internal stats format, hence the
    # exact version pin in the PEP 723 header.
    segment_stats = chrf._extract_corpus_statistics(hyps, [refs])
    corpus = chrf._aggregate_and_compute(segment_stats)
    segment_scores = [
        chrf.sentence_score(hypothesis, [reference]).score
        for hypothesis, reference in zip(hyps, refs)
    ]
    bleu_corpus = bleu.corpus_score(hyps, [refs])

    def aggregate(indices: list[int]) -> float:
        total = [0] * len(segment_stats[0])
        for index in indices:
            for position, value in enumerate(segment_stats[index]):
                total[position] += value
        return chrf._compute_score_from_stats(total).score

    ci_low = ci_high = None
    if args.bootstrap > 0:
        rng = random.Random(args.seed)
        samples = [
            aggregate([rng.randrange(len(hyps)) for _ in hyps])
            for _ in range(args.bootstrap)
        ]
        samples.sort()
        ci_low = percentile(samples, 0.025)
        ci_high = percentile(samples, 0.975)

    segment_report = [
        {
            "id": record["id"],
            "path": record["path"],
            "chrf": round(score, 2),
        }
        for (record, _), score in zip(aligned, segment_scores)
    ]
    worst = sorted(segment_report, key=lambda item: item["chrf"])[: args.worst]

    report = {
        "schema_version": 1,
        "hypothesis": args.hyp,
        "reference": args.ref,
        "reference_kind": args.reference_kind,
        "reference_caveat": (
            "Model output, not human gold. chrF++ measures similarity to the "
            "baseline / regression only, not absolute translation quality."
        ),
        "units": len(aligned),
        "skipped": {
            "status_not_ok": skipped_status,
            "missing_reference": skipped_missing,
            "reference_not_ok": skipped_reference,
        },
        "chrfpp": {
            "corpus": round(corpus.score, 2),
            "mean_segment": round(sum(segment_scores) / len(segment_scores), 2),
            "ci95": [round(ci_low, 2), round(ci_high, 2)]
            if ci_low is not None
            else None,
            "char_order": 6,
            "word_order": 2,
            "beta": 2,
            "bootstrap_samples": args.bootstrap,
            "bootstrap_seed": args.seed,
            "bootstrap_unit": "unit (v0; v1 clusters by rustdoc page)",
        },
        "bleu_zh": {
            "corpus": round(bleu_corpus.score, 2),
            "signature": str(bleu_corpus),
        },
        "worst_segments": worst,
        "segments": segment_report,
    }

    if args.out:
        Path(args.out).write_text(
            json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
        )

    print(f"hypothesis: {args.hyp}")
    print(f"reference:  {args.ref} ({args.reference_kind}; NOT human gold)")
    print(
        f"units: {len(aligned)} "
        f"(skipped status={skipped_status}, missing_ref={skipped_missing}, "
        f"reference_not_ok={skipped_reference})"
    )
    ci = f" [95% CI {ci_low:.2f}, {ci_high:.2f}]" if ci_low is not None else ""
    print(f"chrF++ corpus: {corpus.score:.2f}{ci}")
    print(f"chrF++ mean segment: {sum(segment_scores) / len(segment_scores):.2f}")
    print(f"BLEU (zh): {bleu_corpus.score:.2f}  {bleu_corpus}")
    if worst:
        print("lowest-scoring segments:")
        for item in worst:
            print(f"  {item['chrf']:6.2f}  {item['path']}")
    print("NOTE: reference is model output; use chrF++ for regression/similarity only.")


if __name__ == "__main__":
    main()
