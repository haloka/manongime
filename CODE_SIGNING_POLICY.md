# Code Signing Policy / 代码签名政策

Free code signing provided by [SignPath.io](https://signpath.io/), certificate by [SignPath Foundation](https://signpath.org/).

## Scope

This policy covers all Windows binaries built from this repository for **当码农想要个输入法 (MaNongIme)**:

- `MaNongImeTip.dll` (and identical compatibility alias `ime_tip_windows.dll`)
- `MaNongImeHost.exe` (and identical compatibility alias `ime-host-windows.exe`)
- `MaNongImeLauncher.exe`
- `MaNongIme.exe` (and identical compatibility alias `cnime-settings.exe`)
- `MaNongImeControl.exe` (and identical compatibility alias `cnime-tipctl.exe`)
- `MaNongIme-Uninstall.exe`
- `MaNongIme-*-Windows-x64-Setup.exe`

Third-party binaries bundled alongside the application (`onnxruntime.dll` and Microsoft Visual C++ app-local runtime DLLs) retain their original upstream Authenticode signatures from Microsoft and are **never** re-signed with the project certificate.

## Build & Release Governance

- All signed binaries are compiled from public source code in this repository on GitHub-hosted `windows-latest` runners via GitHub Actions.
- External data assets and third-party runtime libraries fetched during packaging are pinned by SHA-256 in the repository and verified before inclusion.
- Release signing requires manual approval by a project maintainer with Multi-Factor Authentication (MFA) enabled on both GitHub and SignPath.
- The `main` branch and release tags are protected against force-pushing and history rewriting.

## Roles

- **Committers / Reviewers / Approvers**: Project maintainers listed in the repository's GitHub team / CODEOWNERS.

## Privacy

This program will not transfer any information to other networked systems unless specifically requested by the user or the person installing or operating it. See [PRIVACY.md](PRIVACY.md) for details.
