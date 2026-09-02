#!/usr/bin/env bash
# 安装 lvi IBus 引擎（用户级，免 root）：组件注册 + 缓存刷新
set -e
REPO="$(cd "$(dirname "$0")/.." && pwd)"
DEST="$HOME/.local/share/ibus"
mkdir -p "$DEST/component" "$DEST/lvi"
cp "$REPO/engines/ibus/lvi.xml" "$DEST/component/lvi.xml"
cp "$REPO/engines/ibus/lvi-ibus-engine.py" "$DEST/lvi/lvi-ibus-engine.py"
chmod +x "$DEST/lvi/lvi-ibus-engine.py"
# 组件 exec 路径指向安装后的稳定位置
sed -i "s|$REPO/engines/ibus/lvi-ibus-engine.py|$DEST/lvi/lvi-ibus-engine.py|" "$DEST/component/lvi.xml"
ibus write-cache --system 2>/dev/null || true
echo "installed. restart ibus to apply: ibus restart"
echo "then add 'Voice Input (lvi)' to GNOME input sources, or press Ctrl+Alt+Space."
