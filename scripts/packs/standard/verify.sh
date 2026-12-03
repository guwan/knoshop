#!/usr/bin/env bash
set -Eeuo pipefail

# 验证标准服务包安装结果。版本从 KSHOP_PLAN_FILE 读取。
: "${KSHOP_PLAN_FILE:?KSHOP_PLAN_FILE is required}"

plan_item() {
  python3 - "$KSHOP_PLAN_FILE" "$1" <<'PY'
import json, sys
plan = json.load(open(sys.argv[1], encoding="utf-8"))
key = sys.argv[2]
item = next((i for i in plan.get("items", []) if i.get("key") == key), {})
print(item.get("version", ""))
PY
}

failed=0
check() {
  local name="$1"
  local expected="$2"
  local binary="$3"
  if ! command -v "$binary" >/dev/null 2>&1; then
    printf '::knoshop:log:error:%s is missing\n' "$name"
    failed=1
    return
  fi
  local actual
  actual="$("$binary" --version 2>&1 | head -n 1 || true)"
  if [ -n "$expected" ] && [[ "$actual" != *"$expected"* ]]; then
    printf '::knoshop:log:warn:%s expected %s, got %s\n' "$name" "$expected" "$actual"
  else
    printf '::knoshop:log:info:%s ok: %s\n' "$name" "$actual"
  fi
}

check nginx "$(plan_item nginx)" nginx
check node "$(plan_item node)" node
check npm "$(plan_item node)" npm
check java "$(plan_item java)" java
check git "$(plan_item git)" git

if [ "$failed" -ne 0 ]; then
  printf '::knoshop:log:error:verification failed\n'
  exit 1
fi
printf '::knoshop:log:info:verification passed\n'
