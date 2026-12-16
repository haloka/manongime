#!/bin/bash
set -euo pipefail

CURRENT_UID="$(id -u)"
echo "正在卸载 码农输入法 (MaNongIme)..."
pkill -u "$CURRENT_UID" -x MaNongIme || true
pkill -u "$CURRENT_UID" -x MaNongImeSettings || true

if [ -d "/Library/Input Methods/MaNongIme.app" ]; then
    sudo pkill -x MaNongIme || true
    sudo pkill -x MaNongImeSettings || true
    sudo rm -rf "/Library/Input Methods/MaNongIme.app"
fi
if [ -d "$HOME/Library/Input Methods/MaNongIme.app" ]; then
    rm -rf "$HOME/Library/Input Methods/MaNongIme.app"
fi
pkill -u "$CURRENT_UID" -x MaNongIme || true
pkill -u "$CURRENT_UID" -x MaNongImeSettings || true

if command -v pkgutil >/dev/null 2>&1 && pkgutil --pkg-info com.manongime.inputmethod.MaNongIme.pkg >/dev/null 2>&1; then
    sudo pkgutil --forget com.manongime.inputmethod.MaNongIme.pkg >/dev/null 2>&1 || true
fi
defaults delete com.manongime.inputmethod.shared MaNongImeDidInitialEnable >/dev/null 2>&1 || true

echo "输入法程序已移除。"
echo "您的词库、设置与 P2P 凭据仍保留在 ~/Library/Application Support/MaNongIme/（如需彻底清除可手动删除该目录）。"
read -n 1 -s -r -p "按任意键关闭窗口..."
echo ""
