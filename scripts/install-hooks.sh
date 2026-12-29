#!/usr/bin/env bash
# 启用仓库内提交/推送前校验钩子（首次 clone 后执行一次）。
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"
chmod +x .githooks/pre-commit .githooks/pre-push scripts/check.sh
git config core.hooksPath .githooks
echo "git hooks enabled: core.hooksPath=.githooks (pre-commit: fast, pre-push: full)"
