#!/usr/bin/env python3
"""Build the approved panda application icon and text-only Windows mode icons."""

from __future__ import annotations

import hashlib
import io
import json
import os
import struct
import tempfile
from pathlib import Path

from PIL import Image, ImageDraw, ImageFont


ROOT = Path(__file__).resolve().parents[1]
OUTPUT = ROOT / "platforms/windows/crates/ime-tip-windows/resources/icons"
PANDA_SOURCE = OUTPUT / "source/panda-main-v2.png"
PANDA_SOURCE_SHA256 = "C41E5346821F84B61817719B13C26C956BA0844730F5D9E4EFD3DBB874B533F1"
FONT_SOURCE = Path(os.environ.get("WINDIR", r"C:\Windows")) / "Fonts/msyhbd.ttc"
FONT_SOURCE_SHA256 = "4508821B3DFFE01F0EF5E5326A3E60DF705A44633858811F67B6982DCE3F6EE6"
PRODUCT_NAME = "当码农想要个输入法"
# Include exact physical frames for 24px toolbar / 16px collapsed mode icons at
# 100%, 125%, 150%, 175%, 200%, 250%, 300%, and 400% display scaling.
PNG_SIZES = (16, 20, 24, 28, 30, 32, 36, 40, 42, 48, 60, 64, 72, 96, 128, 256, 1024)
ICO_SIZES = PNG_SIZES[:-1]
MASTER_SIZE = 1024

RESOURCE_IDS = {
    "app": 101,
    "mode-chinese": 102,
    "mode-direct": 103,
}
MODE_DESIGNS = {
    "mode-chinese": {
        "text": "中",
        "background": "#F15A2A",
        "source_name": "text-zh",
    },
    "mode-direct": {
        "text": "英",
        "background": "#2563EB",
        "source_name": "text-en",
    },
}


def sha256(payload: bytes) -> str:
    return hashlib.sha256(payload).hexdigest().upper()


def require_sha256(path: Path, expected: str) -> bytes:
    payload = path.read_bytes()
    actual = sha256(payload)
    if actual != expected:
        raise ValueError(f"{path} SHA-256 is {actual}; expected {expected}")
    return payload


def resize_alpha(image: Image.Image, size: int) -> Image.Image:
    """Resize premultiplied RGBA so transparent source pixels cannot create dark fringes."""
    if image.size == (size, size):
        resized = image.convert("RGBA")
    else:
        resized = image.convert("RGBa").resize(
            (size, size), Image.Resampling.LANCZOS
        ).convert("RGBA")
    for corner in ((0, 0), (size - 1, 0), (0, size - 1), (size - 1, size - 1)):
        resized.putpixel(corner, (0, 0, 0, 0))
    return resized


def render_mode_master(text: str, background: str) -> Image.Image:
    image = Image.new("RGBA", (MASTER_SIZE, MASTER_SIZE), (0, 0, 0, 0))
    draw = ImageDraw.Draw(image)
    inset = 32
    draw.rounded_rectangle(
        (inset, inset, MASTER_SIZE - inset - 1, MASTER_SIZE - inset - 1),
        radius=210,
        fill=background,
    )
    font = ImageFont.truetype(str(FONT_SOURCE), 680, index=0)
    bounds = draw.textbbox((0, 0), text, font=font)
    width = bounds[2] - bounds[0]
    height = bounds[3] - bounds[1]
    position = (
        (MASTER_SIZE - width) / 2 - bounds[0],
        (MASTER_SIZE - height) / 2 - bounds[1] - 8,
    )
    draw.text(position, text, font=font, fill="#FFFFFF")
    return image


def write_if_changed(path: Path, payload: bytes) -> None:
    """Atomically publish generated assets and leave identical files untouched."""
    if path.exists() and path.read_bytes() == payload:
        return

    temporary_path: Path | None = None
    try:
        with tempfile.NamedTemporaryFile(
            mode="wb",
            dir=path.parent,
            prefix=f".{path.name}.",
            suffix=".tmp",
            delete=False,
        ) as temporary:
            temporary.write(payload)
            temporary.flush()
            os.fsync(temporary.fileno())
            temporary_path = Path(temporary.name)
        os.replace(temporary_path, path)
        temporary_path = None
    finally:
        if temporary_path is not None:
            temporary_path.unlink(missing_ok=True)


def save_png(path: Path, image: Image.Image) -> bytes:
    buffer = io.BytesIO()
    image.save(buffer, format="PNG", optimize=False, compress_level=9)
    payload = buffer.getvalue()
    write_if_changed(path, payload)
    return payload


def validate_png(payload: bytes, expected_size: int, member: str) -> None:
    signature = b"\x89PNG\r\n\x1a\n"
    if not payload.startswith(signature) or len(payload) < 33:
        raise ValueError(f"{member} is not a PNG")
    chunk_length = struct.unpack_from(">I", payload, 8)[0]
    chunk_type = payload[12:16]
    width, height = struct.unpack_from(">II", payload, 16)
    if chunk_length != 13 or chunk_type != b"IHDR":
        raise ValueError(f"{member} has an invalid IHDR")
    if (width, height) != (expected_size, expected_size):
        raise ValueError(
            f"{member} is {width}x{height}; expected {expected_size}x{expected_size}"
        )


def write_ico(path: Path, frames: list[tuple[int, bytes]]) -> None:
    header = struct.pack("<HHH", 0, 1, len(frames))
    offset = len(header) + 16 * len(frames)
    entries = []
    for size, payload in frames:
        encoded_size = 0 if size == 256 else size
        entries.append(
            struct.pack(
                "<BBBBHHII",
                encoded_size,
                encoded_size,
                0,
                0,
                1,
                32,
                len(payload),
                offset,
            )
        )
        offset += len(payload)
    write_if_changed(
        path,
        header + b"".join(entries) + b"".join(p for _, p in frames),
    )


def horizontal_preview(images: list[Image.Image], source_size: int) -> Image.Image:
    cells = [
        image.resize((256, 256), Image.Resampling.NEAREST)
        if source_size == 16
        else resize_alpha(image, 256)
        for image in images
    ]
    preview = Image.new("RGBA", (256 * len(cells), 256), (0, 0, 0, 0))
    for index, cell in enumerate(cells):
        preview.alpha_composite(cell, (index * 256, 0))
    return preview


def main() -> None:
    require_sha256(PANDA_SOURCE, PANDA_SOURCE_SHA256)
    require_sha256(FONT_SOURCE, FONT_SOURCE_SHA256)
    app_master = Image.open(PANDA_SOURCE).convert("RGBA")
    if app_master.size != (1254, 1254):
        raise ValueError(f"{PANDA_SOURCE} is {app_master.size}; expected 1254x1254")

    OUTPUT.mkdir(parents=True, exist_ok=True)
    preview_output = OUTPUT / "preview"
    preview_output.mkdir(parents=True, exist_ok=True)
    masters = {"app": app_master}
    masters.update(
        {
            name: render_mode_master(design["text"], design["background"])
            for name, design in MODE_DESIGNS.items()
        }
    )

    icon_manifest: dict[str, dict[str, object]] = {}
    rendered: dict[tuple[str, int], Image.Image] = {}
    for output_name, master in masters.items():
        frames: list[tuple[int, bytes]] = []
        png_hashes: dict[str, str] = {}
        for size in PNG_SIZES:
            image = resize_alpha(master, size)
            if image.getpixel((0, 0))[3] != 0:
                raise ValueError(f"{output_name}-{size}.png has a non-transparent corner")
            rendered[(output_name, size)] = image
            output_path = OUTPUT / f"{output_name}-{size}.png"
            payload = save_png(output_path, image)
            validate_png(payload, size, output_path.name)
            png_hashes[str(size)] = sha256(payload)
            if size in ICO_SIZES:
                frames.append((size, payload))

        ico_path = OUTPUT / f"{output_name}.ico"
        write_ico(ico_path, frames)
        source_name = (
            "panda-main-v2"
            if output_name == "app"
            else MODE_DESIGNS[output_name]["source_name"]
        )
        icon_manifest[output_name.replace("-", "_")] = {
            "resource_id": RESOURCE_IDS[output_name],
            "file": ico_path.name,
            "source_name": source_name,
            "ico_sha256": sha256(ico_path.read_bytes()),
            "png_sha256": png_hashes,
        }

    ordered_names = ("app", "mode-chinese", "mode-direct")
    preview_images = {
        "app-main-at-16px.png": horizontal_preview([rendered[("app", 16)]], 16),
        "mode-zh-at-16px.png": horizontal_preview(
            [rendered[("mode-chinese", 16)]], 16
        ),
        "mode-en-at-16px.png": horizontal_preview(
            [rendered[("mode-direct", 16)]], 16
        ),
        "tray-16px-check.png": horizontal_preview(
            [rendered[(name, 16)] for name in ordered_names], 16
        ),
        "icon-set-transparent.png": horizontal_preview(
            [rendered[(name, 256)] for name in ordered_names], 256
        ),
    }
    preview_hashes = {}
    for name, image in preview_images.items():
        payload = save_png(preview_output / name, image)
        preview_hashes[name] = sha256(payload)
    write_if_changed(
        OUTPUT / "icon-suite-preview.png",
        (preview_output / "icon-set-transparent.png").read_bytes(),
    )

    manifest = {
        "schema": "coder-ime-windows-icon-suite-v3",
        "product_name": PRODUCT_NAME,
        "generator": "scripts/generate-windows-icons.py",
        "sources": {
            "app": {
                "file": "source/panda-main-v2.png",
                "sha256": PANDA_SOURCE_SHA256,
                "transparent_background": True,
            },
            "mode_text_font": {
                "file": "%WINDIR%/Fonts/msyhbd.ttc",
                "sha256": FONT_SOURCE_SHA256,
            },
        },
        "mode_design": MODE_DESIGNS,
        "png_sizes": list(PNG_SIZES),
        "ico_sizes": list(ICO_SIZES),
        "transparent_background": True,
        "ico_rebuilt_from_png": True,
        "previews": preview_hashes,
        "icons": icon_manifest,
    }
    write_if_changed(
        OUTPUT / "icon-manifest.json",
        (json.dumps(manifest, ensure_ascii=False, indent=2) + "\n").encode("utf-8"),
    )


if __name__ == "__main__":
    main()
