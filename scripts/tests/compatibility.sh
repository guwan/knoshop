#!/usr/bin/env bash
# 单主机兼容性自检：在目标发行版容器内执行，验证能力探测、包管理器适配与脚本预检查。
set -Eeuo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$ROOT"

fail() { printf '[compat] FAIL: %s\n' "$*" >&2; exit 1; }
ok()   { printf '[compat] ok: %s\n' "$*"; }

# 1. 规范库与嵌入块一致
sh scripts/lib/sync.sh --check || fail "embedded capability library out of sync"
ok "embedded capability library in sync"

# 2. 脚本语法检查
bash -n scripts/bootstrap/install.sh
bash -n scripts/packs/standard/install.sh
sh -n scripts/components/manage.sh
sh -n scripts/lib/capabilities.sh
sh -n scripts/lib/sync.sh
ok "shell syntax"

# 3. 能力探测与统一包管理器适配
PROBE="$(bash -c '. scripts/lib/capabilities.sh; ksh_cap_detect_pkg; ksh_cap_summary')"
printf '[compat] probe: %s\n' "$PROBE"
case "$PROBE" in
  *pkg_manager=apt*|*pkg_manager=dnf*|*pkg_manager=yum*|*pkg_manager=zypper*|*pkg_manager=apk*) ;;
  *) fail "no supported package manager detected" ;;
esac
ok "package manager capability detected"

# 4. doctor --json 明确报告能力与兼容性状态
BIN="$ROOT/target/debug/knoshop"
[ -x "$BIN" ] || fail "run 'cargo build' before compatibility.sh"
DOCTOR_JSON="$("$BIN" doctor --json --skip-catalog)"
printf '%s\n' "$DOCTOR_JSON" | python3 -c '
import json, sys
data = json.load(sys.stdin)
caps = data["capabilities"]
assert caps["packageManager"] in ("apt", "dnf", "yum", "zypper", "apk"), caps["packageManager"]
assert caps["support"]["status"] in ("tested", "untested", "unsupported"), caps["support"]
assert data["ok"], data["problems"]
print("[compat] support:", caps["support"]["status"], "-", caps["support"]["note"])
'
ok "doctor --json capability report"

# 5. bootstrap --dry-run
KSHOP_VERSION=0.2.4 bash scripts/bootstrap/install.sh --dry-run >/tmp/knoshop-compat-bootstrap.log
grep -q 'capability probe:' /tmp/knoshop-compat-bootstrap.log || fail "bootstrap did not run capability probe"
ok "bootstrap --dry-run"

# 6. 标准包执行前预检查（dry-run，不修改系统）
PLAN="$(mktemp)"
trap 'rm -f "$PLAN" /tmp/knoshop-compat-bootstrap.log' EXIT
cat > "$PLAN" <<'JSON'
{"items":[{"key":"nginx","method":"apt","package":"nginx","version":"latest"},{"key":"git","method":"apt","package":"git","version":"latest"}]}
JSON
OUT="$(KSHOP_JOB_ID=compat \
      KSHOP_PACK_CODE=standard \
      KSHOP_PLAN_FILE="$PLAN" \
      KSHOP_OS_FAMILY="$(sed -n 's/^ID="\?\([^"]*\)"\?/\1/p' /etc/os-release | head -n 1)" \
      KSHOP_OS_VERSION="$(sed -n 's/^VERSION_ID="\?\([^"]*\)"\?/\1/p' /etc/os-release | head -n 1)" \
      KSHOP_ARCH="$(uname -m)" \
      KSHOP_DRY_RUN=1 \
      bash scripts/packs/standard/install.sh)"
printf '%s\n' "$OUT" | grep -q '::knoshop:step:end:s0:ok' || fail "standard pack precheck failed: $OUT"
printf '%s\n' "$OUT" | grep -q '::knoshop:step:end:nginx:ok' || fail "standard pack package step failed: $OUT"
ok "standard pack capability precheck (dry-run)"

# 7. 组件 probe（system）
COMP="$(KSHOP_COMPONENT_KEY=system KSHOP_COMPONENT_ACTION=probe sh scripts/components/manage.sh)"
printf '%s\n' "$COMP" | grep -q '^::knoshop:result:' || fail "component system probe failed"
ok "component probe"

printf '[compat] ALL PASSED\n'
