#!/usr/bin/env bash
# 把设计目录里的 tokens.css / app.css 同步进设置程序（crate 里必须有实体文件，
# 因为 CI 只结代码，够不到仓库外面的 design/）。
set -euo pipefail
here="$(cd "$(dirname "$0")/.." && pwd)"
design="$here/../design/hearclear-settings"
target="$here/apps/settings/src/design"
for file in tokens.css app.css; do
  cp "$design/$file" "$target/$file"
done
echo "synced tokens.css / app.css into apps/settings/src/design"
