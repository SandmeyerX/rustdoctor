# Translation benchmark v0

v0 is a **regression gate + similarity check**, not a quality leaderboard.

- **L0 gate** (`doctor_cli eval`): hard Markdown/structure constraints from
  `doctor_core::bench`. Any error fails the unit.
- **chrF++** (`bench/scripts/chrf.py`): similarity to a **silver** reference
  produced by Hy-MT3-30B-A3B. It is model output, not human gold.

Design and rationale: `docs/plans/2026-12-04-translation-benchmark-v0-design.md`.

## Files

| file | purpose |
|---|---|
| `smoke_units.jsonl` | 30 core + 5 challenge units (Unit schema) |
| `silver_refs.jsonl` | 30B translations; `reference_ok=false` marks challenge refs |
| `manifest.json` | seed, hashes, feature/kind coverage, per-unit reason |
| `build_smoke.py` | deterministic rebuild of the smoke set |

The 5 challenge units are baseline units that fail L0. They keep the structural
gate sensitive to known failure modes and are skipped by chrF.

## Commands

```bash
# Rebuild the set (requires the 30B eval report; see docs/plans)
python bench/v0/build_smoke.py

# Translate (7B via llama-server on :8080)
cargo run -q -p doctor_cli -- translate \
  --units bench/v0/smoke_units.jsonl \
  --out out/smoke_7b.jsonl --backend hy2-mt

# Structure gate
cargo run -q -p doctor_cli -- eval \
  --translations out/smoke_7b.jsonl \
  --out out/eval_smoke_7b.json \
  --markdown out/eval_smoke_7b.md

# Similarity to silver 30B (10k unit bootstrap)
uv run bench/scripts/chrf.py \
  --hyp out/smoke_7b.jsonl \
  --ref bench/v0/silver_refs.jsonl \
  --out out/chrf_smoke_7b.json \
  --bootstrap 10000
```

`eval` exits with code 1 when any unit has an error, so it can be used as a CI
gate. Warnings never fail a unit.

## 2026-12-04 snapshot

| system | core L0 | challenge L0 | chrF++ vs silver |
|---|---:|---:|---:|
| 30B (silver) | 30/30 | 0/5 | 100 by construction |
| 7B | 30/30 | 0/5 | 91.40 [95% CI 88.01, 93.14] |

7B vs 30B silver: mean segment chrF++ 84.03; BLEU (zh) 87.90.

Interpretation:

- 7B and 30B fail the **same 5 challenge units** with the same structural
  checks. These are systematic pipeline issues, not model-specific quality
  differences: fenced code blocks lose their leading indentation when restored
  from a placeholder, and a multi-line reference definition gains a blank line
  after `[label]:`.
- The silver reference makes 30B's chrF 100 by definition. The 7B number is a
  similarity signal only; it is **not** evidence that 7B is close to human
  quality or that 30B is better.
- n=30 core units cannot support significance claims. v1 needs a frozen test
  set, human gold references and cluster bootstrap by rustdoc page.
