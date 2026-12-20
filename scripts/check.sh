#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."

clean_debug_if_needed() (
  [[ -z ${CI:-} && -z ${CARGO_TARGET_DIR:-} ]] || return 0
  [[ -z ${CARGO_BUILD_TARGET_DIR:-} && -z ${CARGO_BUILD_BUILD_DIR:-} ]] || return 0
  [[ -d target/debug && ! -L target && ! -L target/debug ]] || return 0

  local stamp=target/.last-debug-size-check
  [[ ! -L $stamp ]] || return 0
  mkdir "$stamp.lock" 2>/dev/null || return 0
  trap 'rmdir "$stamp.lock"' EXIT

  local now last=0 size
  now=$(date +%s)
  if [[ -f $stamp ]]; then
    last=$(<"$stamp")
  fi
  if [[ $last =~ ^[0-9]+$ ]] && (( now - last < 7 * 86400 )); then
    return 0
  fi

  # Cargo configuration can redirect either directory without environment variables.
  cargo metadata --locked --no-deps --format-version 1 | node -e '
    const { target_directory, build_directory } = JSON.parse(require("node:fs").readFileSync(0));
    const expected = process.cwd() + "/target";
    process.exit(target_directory === expected && build_directory === expected ? 0 : 1);
  ' || return 0

  read -r size _ < <(du -sk target/debug)
  printf '%s\n' "$now" > "$stamp"
  if (( size > 20 * 1024 * 1024 )); then
    cargo clean --profile dev
  fi
)

clean_debug_if_needed
pnpm typecheck
pnpm lint
pnpm format:check
pnpm smoke
