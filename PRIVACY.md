# Privacy Policy / 隐私声明

**当码农想要个输入法 (MaNongIme)** is a 100% local Chinese Pinyin Input Method Editor for Windows 11 x64.

## No Network Access & No Telemetry

- The input method engine, TSF text service, model host, settings UI, and offline installer perform **zero** network requests.
- No keystrokes, typed text, candidate selections, usage statistics, crash dumps, or diagnostics are ever sent to any remote server.

## Local Data Storage

- User configuration and local typing statistics are stored locally under `%LOCALAPPDATA%\MaNongIme`.
- Personalization and learned user words are encrypted locally using the current Windows user's DPAPI key (`user-data.dpapi`) and never leave the device.
- Password, PIN, and other sensitive input fields automatically disable personalization learning and observation.
- Users can disable learning, undo recent edits, or clear all local personal data at any time from the Settings window.

---

**中文摘要**：本输入法 100% 本地运行，不包含联网接口、云词库或任何遥测上报；个人学习数据仅通过当前 Windows 用户的 DPAPI 加密存储在 `%LOCALAPPDATA%\MaNongIme`，敏感输入框（密码、PIN 等）自动关闭学习。
