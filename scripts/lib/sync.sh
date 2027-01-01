#!/usr/bin/env sh
# 将 scripts/lib 下的能力探测与回滚日志块同步嵌入安装脚本。
# 用法：scripts/lib/sync.sh          # 更新嵌入块
#       scripts/lib/sync.sh --check # CI 检查嵌入块是否与规范一致
set -eu

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
PYTHON="${PYTHON:-}"
if [ -z "$PYTHON" ]; then
  if python3 -c 'import sys' >/dev/null 2>&1; then
    PYTHON=python3
  elif python -c 'import sys' >/dev/null 2>&1; then
    PYTHON=python
  elif command -v py >/dev/null 2>&1 && py -3 -c 'import sys' >/dev/null 2>&1; then
    PYTHON="py -3"
  else
    printf 'python3 is required\n' >&2
    exit 1
  fi
fi

# shellcheck disable=SC2086
$PYTHON - "$ROOT" "${1:-}" <<'PY'
import pathlib, sys

root = pathlib.Path(sys.argv[1])
check = len(sys.argv) > 2 and sys.argv[2] == "--check"
libs = [
    ("scripts/lib/capabilities.sh", "knoshop-capabilities", ["scripts/bootstrap/install.sh", "scripts/components/manage.sh", "scripts/packs/standard/install.sh"]),
    ("scripts/lib/rollback.sh", "knoshop-rollback", ["scripts/packs/standard/install.sh"]),
    ("scripts/lib/agent_client.sh", "knoshop-agent-client", [
        "scripts/bootstrap/install.sh",
        "scripts/components/manage.sh",
        "scripts/deploy/app.sh",
        "scripts/packs/standard/install.sh",
        "scripts/packs/standard/verify.sh",
        "scripts/proxy/proxy.sh",
        "scripts/ssl/cert.sh",
    ]),
]

def block_bounds(text, begin, end):
    a = text.index(begin)
    a = text.rfind("\n", 0, a) + 1
    b = text.index(end, a)
    eol = text.find("\n", b)
    b = len(text) if eol == -1 else eol + 1
    return a, b

failed = False
for rel_lib, marker, targets in libs:
    begin = f"# BEGIN {marker}"
    end = f"# END {marker}"
    text = (root / rel_lib).read_text(encoding="utf-8")
    a, b = block_bounds(text, begin, end)
    block = text[a:b]
    for rel in targets:
        path = root / rel
        content = path.read_text(encoding="utf-8")
        if begin in content and end in content:
            a, b = block_bounds(content, begin, end)
            before, after = content[:a], content[b:]
        else:
            lines = content.splitlines(keepends=True)
            anchor = next((i for i, line in enumerate(lines) if line.startswith("set -")), -1)
            if anchor < 0:
                print(f"missing 'set -' anchor in {rel}")
                failed = True
                continue
            insert = anchor + 1
            before, after = "".join(lines[:insert]), "".join(lines[insert:])
        head = before.rstrip("\n") + "\n\n"
        tail = after.lstrip("\n")
        updated = head + block + ("\n" + tail if tail else "")
        if updated == content:
            print(f"ok: {rel} ({marker})")
        elif check:
            print(f"out of sync: {rel} ({marker}); run scripts/lib/sync.sh")
            failed = True
        else:
            path.write_text(updated, encoding="utf-8", newline="\n")
            print(f"updated: {rel} ({marker})")

sys.exit(1 if failed else 0)
PY
