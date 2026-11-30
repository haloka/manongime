"""Content-addressed local asset registry for CNIME data updates."""

from __future__ import annotations

import hashlib
import json
import os
import re
import shutil
from collections.abc import Mapping, Sequence
from datetime import datetime, timezone
from pathlib import Path


LAYOUT_SCHEMA = "cnime-data-layout-v1"
ASSET_SCHEMA = "cnime-data-asset-v1"
CHANNEL_SCHEMA = "cnime-data-channel-v1"
ASSET_ID = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._-]{0,79}$")
KINDS = {
    "source": "sources",
    "dataset": "datasets",
    "lexicon": "lexicons",
    "model": "models",
    "index": "indexes",
    "evidence": "evidence",
    "release": "releases",
}
LAYOUT_DIRECTORIES = (
    *KINDS.values(),
    "channels",
    "runs",
    "cache",
    "trash",
)


def project_root() -> Path:
    return Path(__file__).resolve().parents[2]


def resolve_data_root(value: Path | None = None) -> Path:
    configured = value or (
        Path(os.environ["CNIME_DATA_ROOT"])
        if os.environ.get("CNIME_DATA_ROOT")
        else project_root() / "data-local"
    )
    return configured.expanduser().resolve()


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as source:
        while block := source.read(1024 * 1024):
            digest.update(block)
    return digest.hexdigest()


def _utc_now() -> str:
    return datetime.now(timezone.utc).isoformat()


def _validate_component(value: str, label: str) -> None:
    if not ASSET_ID.fullmatch(value):
        raise ValueError(f"invalid {label}: {value}")


def initialize_layout(root: Path) -> dict[str, object]:
    root = resolve_data_root(root)
    root.mkdir(parents=True, exist_ok=True)
    for directory in LAYOUT_DIRECTORIES:
        (root / directory).mkdir(exist_ok=True)
    receipt = {
        "schema": LAYOUT_SCHEMA,
        "root": str(root),
        "directories": list(LAYOUT_DIRECTORIES),
        "initialized_at_utc": _utc_now(),
    }
    receipt_path = root / "layout.json"
    if receipt_path.exists():
        existing = json.loads(receipt_path.read_text(encoding="utf-8"))
        if (
            existing.get("schema") != LAYOUT_SCHEMA
            or Path(str(existing.get("root"))).resolve() != root
        ):
            raise ValueError("existing CNIME data root has another layout")
        return existing
    receipt_path.write_text(
        json.dumps(receipt, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    return receipt


def _inventory(
    paths: Sequence[Path], input_root: Path | None = None
) -> list[dict[str, object]]:
    rows = []
    names: set[str] = set()
    resolved_root = input_root.resolve(strict=True) if input_root else None
    if resolved_root is not None and not resolved_root.is_dir():
        raise ValueError(f"asset input root is not a directory: {resolved_root}")
    for path in paths:
        resolved = path.resolve(strict=True)
        if not resolved.is_file():
            raise ValueError(f"asset input is not a file: {resolved}")
        if resolved_root is None:
            name = resolved.name
        else:
            if resolved_root not in resolved.parents:
                raise ValueError(
                    f"asset input escaped its declared root: {resolved}"
                )
            name = resolved.relative_to(resolved_root).as_posix()
        if name in names:
            raise ValueError(f"asset input names collide: {name}")
        names.add(name)
        rows.append(
            {
                "name": name,
                "source_path": str(resolved),
                "bytes": resolved.stat().st_size,
                "sha256": sha256_file(resolved),
            }
        )
    if not rows:
        raise ValueError("asset input is empty")
    return rows


def _content_id(
    kind: str,
    asset_id: str,
    version: str,
    rows: Sequence[Mapping[str, object]],
) -> str:
    digest = hashlib.sha256()
    digest.update(f"{ASSET_SCHEMA}\0{kind}\0{asset_id}\0{version}\0".encode())
    for row in sorted(rows, key=lambda value: str(value["name"])):
        digest.update(str(row["name"]).encode())
        digest.update(b"\0")
        digest.update(str(row["bytes"]).encode())
        digest.update(b"\0")
        digest.update(str(row["sha256"]).encode())
        digest.update(b"\0")
    return digest.hexdigest().upper()


def _transfer(source: Path, target: Path, mode: str) -> str:
    if mode not in {"copy", "hardlink"}:
        raise ValueError("asset storage mode must be copy or hardlink")
    if mode == "hardlink":
        try:
            os.link(source, target)
            return "hardlink"
        except OSError:
            shutil.copy2(source, target)
            return "copy-fallback"
    shutil.copy2(source, target)
    return "copy"


def import_asset(
    root: Path,
    *,
    kind: str,
    asset_id: str,
    version: str,
    inputs: Sequence[Path],
    input_root: Path | None = None,
    metadata: Mapping[str, object] | None = None,
    storage_mode: str = "copy",
) -> dict[str, object]:
    root = resolve_data_root(root)
    initialize_layout(root)
    if kind not in KINDS:
        raise ValueError(f"unsupported asset kind: {kind}")
    _validate_component(asset_id, "asset id")
    _validate_component(version, "asset version")
    rows = _inventory(inputs, input_root)
    content_id = _content_id(kind, asset_id, version, rows)
    target = root / KINDS[kind] / asset_id / content_id
    manifest_path = target / "manifest.json"
    if target.exists():
        if not manifest_path.is_file():
            raise ValueError(f"asset target is incomplete: {target}")
        existing = json.loads(manifest_path.read_text(encoding="utf-8"))
        if existing.get("content_id") != content_id:
            raise ValueError(f"asset target identity mismatch: {target}")
        verify_asset(manifest_path)
        return existing

    staging = root / "runs" / f"import-{kind}-{asset_id}-{os.getpid()}"
    if staging.exists():
        shutil.rmtree(staging)
    payload = staging / "files"
    payload.mkdir(parents=True)
    transferred = []
    for row in rows:
        source = Path(str(row["source_path"]))
        target_file = payload / str(row["name"])
        target_file.parent.mkdir(parents=True, exist_ok=True)
        actual_mode = _transfer(source, target_file, storage_mode)
        transferred.append(
            {
                "path": f"files/{row['name']}",
                "bytes": row["bytes"],
                "sha256": row["sha256"],
                "storage": actual_mode,
            }
        )
    manifest = {
        "schema": ASSET_SCHEMA,
        "kind": kind,
        "asset_id": asset_id,
        "version": version,
        "content_id": content_id,
        "created_at_utc": _utc_now(),
        "metadata": dict(metadata or {}),
        "files": transferred,
    }
    (staging / "manifest.json").write_text(
        json.dumps(manifest, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    target.parent.mkdir(parents=True, exist_ok=True)
    staging.replace(target)
    verify_asset(manifest_path)
    return manifest


def verify_asset(manifest_path: Path) -> dict[str, object]:
    manifest_path = manifest_path.resolve(strict=True)
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    if manifest.get("schema") != ASSET_SCHEMA:
        raise ValueError("unsupported CNIME asset manifest")
    root = manifest_path.parent
    rows = manifest.get("files")
    if not isinstance(rows, list) or not rows:
        raise ValueError("CNIME asset manifest has no files")
    for row in rows:
        if not isinstance(row, Mapping):
            raise ValueError("CNIME asset manifest row is invalid")
        path = (root / str(row["path"])).resolve(strict=True)
        if root not in path.parents:
            raise ValueError("CNIME asset file escaped its asset directory")
        if (
            path.stat().st_size != int(row["bytes"])
            or sha256_file(path) != row["sha256"]
        ):
            raise ValueError(f"CNIME asset integrity failed: {path}")
    return manifest


def promote_asset(
    root: Path,
    *,
    channel: str,
    manifest_path: Path,
    allow_research_only: bool = False,
) -> dict[str, object]:
    root = resolve_data_root(root)
    initialize_layout(root)
    _validate_component(channel, "channel")
    manifest = verify_asset(manifest_path)
    metadata = manifest.get("metadata")
    release_eligible = bool(
        isinstance(metadata, Mapping)
        and metadata.get("release_eligible") is True
    )
    if not release_eligible and not allow_research_only:
        raise PermissionError(
            "research-only asset cannot enter a release channel"
        )
    pointer = {
        "schema": CHANNEL_SCHEMA,
        "channel": channel,
        "promoted_at_utc": _utc_now(),
        "asset_manifest": str(manifest_path.resolve()),
        "kind": manifest["kind"],
        "asset_id": manifest["asset_id"],
        "content_id": manifest["content_id"],
        "release_eligible": release_eligible,
    }
    path = root / "channels" / f"{channel}.json"
    temporary = path.with_name(f"{path.name}.tmp-{os.getpid()}")
    temporary.write_text(
        json.dumps(pointer, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    os.replace(temporary, path)
    return pointer
