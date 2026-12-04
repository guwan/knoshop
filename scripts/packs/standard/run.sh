#!/usr/bin/env bash
set -Eeuo pipefail

# 远程执行入口模板：由 knoshop 通过 SFTP 上传到 /tmp/knoshop-<jobId>/ 后执行。
cd "/tmp/knoshop-${KSHOP_JOB_ID}"
export KSHOP_JOB_ID KSHOP_PACK_CODE KSHOP_PLAN_FILE=./plan.json
export KSHOP_OS_FAMILY KSHOP_OS_VERSION KSHOP_ARCH KSHOP_DRY_RUN KSHOP_FORCE

if [ "${KSHOP_SUDO_MODE:-nopasswd}" = "password" ]; then
  # 密码只经 stdin 传入内存，不落盘、不进日志。
  exec sudo -S bash ./install.sh
fi
exec sudo -n bash ./install.sh
