#!/usr/bin/env bash
# 本地校验门禁：与 .github/workflows/ci.yml 保持一致，供 git hooks 与手动运行。
# 用法：scripts/check.sh [fast|full]
#   fast（pre-commit）：格式、内嵌脚本同步、shell 语法，秒级完成
#   full（pre-push）  ：fast + clippy + 单元测试
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"
MODE="${1:-fast}"

echo "[check] cargo fmt --check"
cargo fmt --check

echo "[check] scripts/lib/sync.sh --check"
sh scripts/lib/sync.sh --check

echo "[check] shell syntax"
bash -n scripts/bootstrap/install.sh
sh -n scripts/bootstrap/agent.sh
bash -n scripts/build-agent.sh
bash -n scripts/packs/standard/install.sh
sh -n scripts/components/manage.sh
sh -n scripts/lib/capabilities.sh
sh -n scripts/lib/sync.sh
sh -n scripts/lib/rollback.sh
sh -n scripts/lib/agent_client.sh
bash -n scripts/proxy/proxy.sh
bash -n scripts/ssl/cert.sh
bash -n scripts/deploy/app.sh
sh -n scripts/tests/compatibility.sh
sh -n scripts/check.sh

if [ "$MODE" = "full" ]; then
  echo "[check] cargo clippy"
  cargo clippy --workspace
  echo "[check] cargo test"
  cargo test --workspace
  echo "[check] all passed (full)"
else
  echo "[check] all passed (fast); run 'scripts/check.sh full' before pushing"
fi
