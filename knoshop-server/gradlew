#!/usr/bin/env bash
set -Eeuo pipefail

# 轻量 wrapper：使用 PATH 中的 Gradle 9.2+。
# CI 通过 gradle/actions/setup-gradle 注入 gradle；本地请先安装 Gradle 9.2 或更高版本。
if ! command -v gradle >/dev/null 2>&1; then
  printf 'gradle not found in PATH. Install Gradle 9.2+ or use an IDE with Gradle support.\n' >&2
  exit 1
fi
exec gradle "$@"
