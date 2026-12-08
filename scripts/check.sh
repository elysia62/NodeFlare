#!/bin/sh
# Run the local formatting, lint, unit-test and dependency-audit checks.
# Service smoke tests and Agent runtime tests are separate CI steps.
#
# Steps that need a service or tool CI provides are skipped with a notice
# instead of failing: PostgreSQL tests only run when NODEFLARE_TEST_POSTGRES_URL
# is set, and the Rust audits only run when cargo-audit is installed.
set -eu

root_dir=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)
cd "$root_dir"

failures=0

step() {
  printf '\n▶ %s\n' "$1"
  shift
  if "$@"; then
    return 0
  fi
  failures=$((failures + 1))
  printf '  ✗ 上一步失败: %s\n' "$*"
}

# Frontend
step "lint（前端）" bun run lint:frontend
step "类型检查（前端）" bun run --cwd frontend tsc -b
step "测试（前端）" bun test --cwd frontend
step "检查 TypeScript 脚本和主题资源" bun run check:typescript
step "类型检查（E2E）" bun run test:e2e:types
step "构建（前端）" bun run build:frontend

# Shell 与 PowerShell 语法
step "语法检查（shell）" sh -c '
  for script in install.sh agent/agent.sh agent/install-macos.sh agent/install-freebsd.sh scripts/*.sh start.sh dev.sh; do
    sh -n "$script" || exit "$?"
  done
'

# 依赖审计。CI 单独跑这一项，漏掉它会让「本地全绿」在推送后才暴露新披露的
# 漏洞，所以这里一并检查。registry 显式指向官方源：本机默认走 npmmirror，
# 它不提供 audit 接口。cargo-audit 未安装时跳过并提示，不阻塞其它步骤。
step "审计（web 依赖）" bun audit --registry https://registry.npmjs.org
if command -v cargo-audit >/dev/null 2>&1; then
  step "审计（backend）" cargo audit --file backend/Cargo.lock
  step "审计（agent）" cargo audit --file agent/Cargo.lock
else
  printf '\n▶ 审计（Rust 依赖）\n  已跳过：未安装 cargo-audit，可运行 cargo install cargo-audit 后重跑\n'
fi

# Rust：格式、lint、测试
for crate in backend agent shared; do
  step "格式检查（$crate）" cargo fmt --manifest-path "$crate/Cargo.toml" -- --check
done
step "lint（telemetry）" env CARGO_TARGET_DIR=target/backend cargo clippy --locked --manifest-path shared/Cargo.toml --all-targets -- -D warnings
step "lint（后端）" env CARGO_TARGET_DIR=target/backend cargo clippy --locked --manifest-path backend/Cargo.toml --all-targets -- -D warnings
step "lint（agent）" env CARGO_TARGET_DIR=target/agent cargo clippy --locked --manifest-path agent/Cargo.toml --all-targets -- -D warnings
step "测试（telemetry）" env CARGO_TARGET_DIR=target/backend cargo test --locked --manifest-path shared/Cargo.toml
step "测试（后端）" env CARGO_TARGET_DIR=target/backend cargo test --locked --manifest-path backend/Cargo.toml
step "测试（agent）" env CARGO_TARGET_DIR=target/agent cargo test --locked --manifest-path agent/Cargo.toml

if [ -n "${NODEFLARE_TEST_POSTGRES_URL:-}" ]; then
  step "测试（PostgreSQL）" env CARGO_TARGET_DIR=target/backend cargo test --locked --manifest-path backend/Cargo.toml postgres_ -- --ignored
else
  printf '\n▶ 测试（PostgreSQL）\n  已跳过：设置 NODEFLARE_TEST_POSTGRES_URL 后重跑\n'
fi

printf '\n▶ 服务集成测试\n  未运行：本命令不启动测试服务；发版前还需运行 scripts/smoke-test.sh（SQLite/PostgreSQL）和 scripts/agent-runtime-test.mts\n'

printf '\n%s\n' "────────────────────────────────────────"
if [ "$failures" -eq 0 ]; then
  printf '✅ 本次已执行的检查通过\n'
else
  printf '❌ %s 项检查失败\n' "$failures"
fi
exit "$failures"
