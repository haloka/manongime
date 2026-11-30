#!/usr/bin/env bash
set -euo pipefail

readonly MOUNT_INPUT_ROOT="${CNIME_INPUT_ROOT:-/workspace/input}"
readonly OUTPUT_ROOT="${CNIME_OUTPUT_ROOT:-/workspace/output}"
readonly SCRATCH_ROOT="${CNIME_SCRATCH_ROOT:-/tmp/cnime-r11}"
readonly MODE="${CNIME_R11_MODE:-full}"
readonly INPUT_ROOT="${SCRATCH_ROOT}/input"

mkdir -p \
  "${INPUT_ROOT}" \
  "${SCRATCH_ROOT}/out" \
  "${SCRATCH_ROOT}/cache" \
  "${OUTPUT_ROOT}"
cp -a "${MOUNT_INPUT_ROOT}/." "${INPUT_ROOT}/"

extra=()
if [[ "${MODE}" == "probe" ]]; then
  extra+=(
    --epochs 2
    --maximum-general-sentences 100000
    --maximum-financial-sentences 20000
    --maximum-validation-cases 256
  )
else
  extra+=(
    --epochs 5
    --prepare-workers "${CNIME_R11_PREPARE_WORKERS:-6}"
    --domain-train-root "${INPUT_ROOT}/data/stage/domains"
  )
fi

export PYTHONPATH="${INPUT_ROOT}/python"
python "${INPUT_ROOT}/scripts/train-nextword-r11-multidomain.py" \
  --protocol-lock "${INPUT_ROOT}/data/protocol.lock.json" \
  --stage-manifest "${INPUT_ROOT}/data/stage/tokenized-corpus.json" \
  --general-train "${INPUT_ROOT}/data/stage/train.tokens.txt" \
  --financial-train "${INPUT_ROOT}/data/financial/train-union.tokens.txt" \
  --index "${INPUT_ROOT}/data/index/phrase-index.cpi" \
  --baseline-ranker "${INPUT_ROOT}/data/ranker/r10-shortlist-int8.bin" \
  --general-validation "${INPUT_ROOT}/data/validation/general.jsonl" \
  --bq-validation "${INPUT_ROOT}/data/validation/bq.jsonl" \
  --atec-validation "${INPUT_ROOT}/data/validation/atec.jsonl" \
  --out "${SCRATCH_ROOT}/out" \
  --cache-root "${SCRATCH_ROOT}/cache" \
  --device "${CNIME_R11_DEVICE:-auto}" \
  --batch-size "${CNIME_R11_BATCH_SIZE:-256}" \
  "${extra[@]}"

for artifact in metrics.json shortlist-int8.bin checkpoint-latest.pt
do
  cp "${SCRATCH_ROOT}/out/${artifact}" "${OUTPUT_ROOT}/${artifact}"
done
cp "${INPUT_ROOT}/bundle-manifest.json" \
  "${OUTPUT_ROOT}/input-bundle-manifest.json"
printf 'persisted-private-output=%s\n' "${OUTPUT_ROOT}"
