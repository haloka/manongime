param(
    [string]$Output =
        "artifacts\quality\accuracy-association-v5\hf-nextword-r11-bundle-v1"
)

$ErrorActionPreference = "Stop"
$Root = Split-Path -Parent $PSScriptRoot
$OutputPath = [System.IO.Path]::GetFullPath((Join-Path $Root $Output))
if (Test-Path -LiteralPath $OutputPath) {
    throw "R11 HF bundle already exists: $OutputPath"
}

$SourceFiles = [ordered]@{
    "scripts/train-nextword-r11-multidomain.py" =
        "scripts\train-nextword-r11-multidomain.py"
    "scripts/run-hf-nextword-r11.sh" =
        "scripts\run-hf-nextword-r11.sh"
    "python/cnime_train/__init__.py" =
        "python\cnime_train\__init__.py"
    "python/cnime_train/compact_phrase_index.py" =
        "python\cnime_train\compact_phrase_index.py"
    "python/cnime_train/r11_multidomain.py" =
        "python\cnime_train\r11_multidomain.py"
}
$DataFiles = [ordered]@{
    "data/protocol.lock.json" =
        "experiments\nextword-r11\protocol.lock.json"
    "data/cloud-storage.policy.json" =
        "experiments\nextword-r11\cloud-storage.policy.json"
    "data/stage/tokenized-corpus.json" =
        "artifacts\quality\accuracy-association-v4\q1.3-expanded-stage\tokenized-corpus.json"
    "data/stage/train.tokens.txt" =
        "artifacts\quality\accuracy-association-v4\q1.3-expanded-stage\train.tokens.txt"
    "data/stage/domains/conversation.tokens.txt" =
        "artifacts\quality\accuracy-association-v4\q1.3-expanded-corpus\conversation\conversation-train.tokens.txt"
    "data/stage/domains/encyclopedia.tokens.txt" =
        "artifacts\quality\accuracy-association-v4\q1.3-expanded-corpus\encyclopedia\encyclopedia-train.tokens.txt"
    "data/stage/domains/office-governance.tokens.txt" =
        "artifacts\quality\accuracy-association-v4\q1.3-expanded-corpus\office-governance\office-governance-train.tokens.txt"
    "data/stage/domains/public-current.tokens.txt" =
        "artifacts\quality\accuracy-association-v4\q1.3-expanded-corpus\public-current\public-current-train.tokens.txt"
    "data/stage/domains/technical-scholarly.tokens.txt" =
        "artifacts\quality\accuracy-association-v4\q1.3-expanded-corpus\technical-scholarly\technical-scholarly-train.tokens.txt"
    "data/financial/train-union.tokens.txt" =
        "artifacts\quality\accuracy-association-v5\q1.5-r10-financial-inventory-v1\train-union.tokens.txt"
    "data/index/phrase-index.cpi" =
        "artifacts\quality\accuracy-association-v5\q1.5-r10-financial-min2-d64-c2-8-v1\phrase-index.cpi"
    "data/ranker/r10-shortlist-int8.bin" =
        "artifacts\quality\accuracy-association-v5\q1.5-r10-int8-shortlist-l4-v1\shortlist-int8.bin"
    "data/validation/general.jsonl" =
        "artifacts\quality\accuracy-association-v5\q1.5-r6-rust-batch-validation-stable4096-v1\cases.jsonl"
    "data/validation/bq.jsonl" =
        "artifacts\quality\accuracy-association-v5\q1.5-r9-bank-validation-v2\cases.jsonl"
    "data/validation/atec.jsonl" =
        "artifacts\quality\accuracy-association-v5\q1.5-r10-atec-validation-v1\cases.jsonl"
}

$ManifestFiles = [ordered]@{}
foreach ($Group in @($SourceFiles, $DataFiles)) {
    foreach ($Entry in $Group.GetEnumerator()) {
        $Source = [System.IO.Path]::GetFullPath(
            (Join-Path $Root ([string]$Entry.Value))
        )
        if (-not (Test-Path -LiteralPath $Source -PathType Leaf)) {
            throw "Missing R11 bundle input: $Source"
        }
        $Destination = Join-Path $OutputPath ([string]$Entry.Key)
        New-Item -ItemType Directory -Path (
            Split-Path -Parent $Destination
        ) -Force | Out-Null
        if ($Group -eq $DataFiles) {
            try {
                New-Item -ItemType HardLink -Path $Destination -Target $Source |
                    Out-Null
            }
            catch {
                Copy-Item -LiteralPath $Source -Destination $Destination
            }
        }
        else {
            Copy-Item -LiteralPath $Source -Destination $Destination
        }
        $Item = Get-Item -LiteralPath $Destination
        $ManifestFiles[[string]$Entry.Key] = [ordered]@{
            bytes = $Item.Length
            sha256 = (
                Get-FileHash -LiteralPath $Destination -Algorithm SHA256
            ).Hash.ToLowerInvariant()
        }
    }
}

$Manifest = [ordered]@{
    schema = "cnime-nextword-r11-hf-bundle-v1"
    milestone = "M0.8/Q1.5-R11-03"
    private_storage_required = $true
    frozen_test_read = $false
    full_general_train_scan = $true
    full_financial_train_scan = $true
    feature_count = 8192
    feature_schema = 1
    files = $ManifestFiles
}
$ManifestPath = Join-Path $OutputPath "bundle-manifest.json"
$Manifest | ConvertTo-Json -Depth 8 |
    Set-Content -LiteralPath $ManifestPath -Encoding utf8NoBOM
[ordered]@{
    output = $OutputPath
    files = $ManifestFiles.Count
    bytes = (
        Get-ChildItem -LiteralPath $OutputPath -File -Recurse |
        Measure-Object -Property Length -Sum
    ).Sum
    manifest_sha256 = (
        Get-FileHash -LiteralPath $ManifestPath -Algorithm SHA256
    ).Hash.ToLowerInvariant()
} | ConvertTo-Json -Compress
