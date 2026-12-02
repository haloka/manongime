# MaNongIme — 当码农想要个输入法

[![CI](https://github.com/haloka/manongime/actions/workflows/ci.yml/badge.svg)](https://github.com/haloka/manongime/actions/workflows/ci.yml)
[![Release](https://github.com/haloka/manongime/actions/workflows/release.yml/badge.svg)](https://github.com/haloka/manongime/actions/workflows/release.yml)
[![Latest Release](https://img.shields.io/github/v/release/haloka/manongime?include_prereleases&label=Release)](https://github.com/haloka/manongime/releases)
[![License: GPL-3.0](https://img.shields.io/badge/License-GPL--3.0-blue.svg)](LICENSE)
[![Platform: Windows 11 x64](https://img.shields.io/badge/Platform-Windows%2011%20x64-0078D6)](#building--testing--本地编译与测试)

A **100% offline, privacy-first Chinese Pinyin Input Method Editor (IME)** for Windows 11 x64, written in Rust.

- **Website**: <https://ime.socie.link>
- **Download**: [GitHub Releases](https://github.com/haloka/manongime/releases)
- **License**: [GNU General Public License v3.0](LICENSE)
- **Privacy**: [PRIVACY.md](PRIVACY.md) — zero network requests, zero telemetry, local DPAPI-encrypted user learning
- **Third-Party Notices**: [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)

> **关于更新 / Updates**：由于真的一点网都不联，它甚至不会自动检查更新——连弹窗催你升级的本事都没有，记得隔段时间回 [Releases](https://github.com/haloka/manongime/releases) 或[官网](https://ime.socie.link)看看，手动给它升个级～  
> *Because MaNongIme has zero internet access, it won't even check for updates behind your back (let alone nag you) — please swing by [Releases](https://github.com/haloka/manongime/releases) every now and then to update manually!*

---

## Features / 特性

- **100% Offline Execution (100% 本地运行)**: Pinyin decoding, neural/FTRL candidate reranking, next-word prediction, and personal learning run entirely on-device. No cloud API, no cloud sync, no telemetry.
- **Native Windows 11 x64 TSF Architecture**: Stable, minimal TSF DLL (`MaNongImeTip.dll`, statically linked CRT) paired with a supervised per-user engine host (`MaNongImeHost.exe`) so apps stay responsive and updates do not require closing editors.
- **Built for Overseas Chinese & Developers**: Full Pinyin, Simplified/Traditional switching, Chinese-English mixed input, and Wikidata CC0 proper-name coverage.
- **Self-Contained Offline Installer**: Single-file `Setup.exe` with app-local Microsoft VC++ runtime and launcher — no PowerShell and no separate VC++ Redistributable required.

## Repository Layout / 仓库结构

- `projects/cnime/` — Rust IME core, Windows TSF TIP, engine host, offline C# installer, and build/release scripts.
- `projects/cnime-website/` — Static landing page deployed at <https://ime.socie.link>.
- `projects/cnime/config/build-assets.lock.json` — SHA-256 lockfile for versioned offline data bundles hosted at [`haloka/manongime-data`](https://github.com/haloka/manongime-data/releases).

Large trained models and compiled lexicons are intentionally kept out of Git history and fetched + SHA-256-verified automatically during release builds via `scripts/fetch-build-assets.ps1`.

## Building & Testing / 本地编译与测试

Prerequisites: Windows 11 x64, Rust (stable MSVC toolchain), PowerShell 7, and 7-Zip (for packaging).

```powershell
# 1. Run Rust unit tests (no external data download required)
Set-Location .\projects\cnime
cargo test -p ime-preferences-windows -p ime-ipc-protocol -p ime-host-windows -p ime-tip-windows

# 2. Fetch SHA-256-verified data bundle & Microsoft ONNX Runtime
pwsh -File .\scripts\fetch-build-assets.ps1
```
