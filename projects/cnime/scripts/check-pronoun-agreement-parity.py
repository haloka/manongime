"""Check the Rust pronoun agreement features and evidence against the Python reference.

Every pronoun position of the given case files (context plus the target prefix on the left, the
rest of the target on the right) is scored by python/cnime_train/pronoun_agreement.py and by
cnime-language-probe.exe (--primary-model, rows with "pronoun"); the feature lists must be equal
and the evidence must agree to 1e-9.
"""
from __future__ import annotations

import argparse
import json
from pathlib import Path
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "python"))
from cnime_train.primary_language import PrimaryLanguageModel
from cnime_train.pronoun_agreement import features, is_pronoun


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--model", type=Path, required=True, help="version-3 primary-language.bin")
    parser.add_argument("--cases", type=Path, action="append", required=True)
    parser.add_argument("--probe", type=Path, default=ROOT / "target/release/cnime-language-probe.exe")
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    model = PrimaryLanguageModel(args.model)
    if model.pronoun is None:
        raise ValueError("the model has no pronoun section")
    rows = []
    for path in args.cases:
        for line in path.read_text(encoding="utf-8").splitlines():
            if not line.strip():
                continue
            case = json.loads(line)
            text, context = case["target"], case.get("context") or ""
            pairs = [{"left": context + text[:index], "right": text[index + 1:]}
                     for index in range(len(text))
                     if is_pronoun(text, index) and not (index == 0 and context and context[-1] in "其吉")]
            if pairs:
                rows.append({"case_id": case["case_id"], "context": "", "texts": [], "pronoun": pairs})
    with tempfile.TemporaryDirectory() as directory:
        cases = Path(directory) / "cases.jsonl"
        output = Path(directory) / "out.jsonl"
        cases.write_text("".join(json.dumps(row, ensure_ascii=False) + "\n" for row in rows), encoding="utf-8")
        subprocess.run([str(args.probe), "--primary-model", str(args.model), "--cases", str(cases),
                        "--out", str(output)], check=True, capture_output=True)
        rust = {json.loads(line)["case_id"]: json.loads(line) for line in output.read_text(encoding="utf-8").splitlines()}
    positions, feature_mismatch, maximum_error = 0, [], 0.0
    for row in rows:
        for pair, actual in zip(row["pronoun"], rust[row["case_id"]]["pronoun"]):
            positions += 1
            expected = features(pair["left"], pair["right"])
            if actual["features"] != expected:
                feature_mismatch.append(row["case_id"])
            values = model.pronoun.evidence(pair["left"], pair["right"])
            maximum_error = max(maximum_error, *(float(abs(a - b)) for a, b in zip(actual["evidence"], values)))
    report = {"schema": "cnime-pronoun-agreement-parity-v1", "model": str(args.model.resolve()),
              "cases": len(rows), "positions": positions, "feature_mismatches": sorted(set(feature_mismatch)),
              "maximum_evidence_error": maximum_error,
              "passed": bool(not feature_mismatch and maximum_error < 1e-9)}
    args.out.write_text(json.dumps(report, ensure_ascii=False, indent=2), encoding="utf-8")
    print(json.dumps(report, ensure_ascii=False))
    return 0 if report["passed"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
