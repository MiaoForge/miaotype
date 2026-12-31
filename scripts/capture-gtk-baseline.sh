#!/usr/bin/env bash
# Non-destructive GTK baseline preview/capture helper for MiaoType.
#
# Safety guarantees:
# - Uses ONLY synthetic `--demo-ui` modes (never opens microphone or clipboard)
# - Runs with an isolated temporary config and XDG directories (never reads user config)
# - Refuses to invoke `grim` against an unconfirmed desktop display so private
#   windows on a live desktop cannot be captured accidentally
# - Verifies the demo process is still alive before capturing and cleans up child
#   processes and temp files on exit, failure, SIGINT, or SIGTERM
set -euo pipefail

MODES=(
  settings
  settings-style
  settings-shortcuts
  settings-glossary
  settings-models
  settings-general
  recording
  recording-voice-edit
  processing
  dispatched
  pending
  learn-suggestion
  notice-error
  draft-normal
  draft-pending-hint
  draft-multiline
  draft-risk
  draft-risk-long
)

DRY_RUN=0
CONFIRM_ISOLATED_DISPLAY=0
OUT_DIR=""
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
BIN="${MIAOTYPED_BIN:-$REPO_ROOT/target/debug/miaotyped}"
WAIT_SECS="${WAIT_SECS:-1.2}"
TMP_ROOT=""
ACTIVE_PID=""

cleanup() {
  if [[ -n "$ACTIVE_PID" ]]; then
    kill -TERM "$ACTIVE_PID" 2>/dev/null || true
    wait "$ACTIVE_PID" 2>/dev/null || true
    ACTIVE_PID=""
  fi
  if [[ -n "$TMP_ROOT" && -d "$TMP_ROOT" ]]; then
    rm -rf "$TMP_ROOT"
    TMP_ROOT=""
  fi
}
trap cleanup EXIT INT TERM

usage() {
  cat <<'EOF'
Usage: scripts/capture-gtk-baseline.sh [--list] [--dry-run] [--out <dir>] [--bin <path>] [--confirm-isolated-display]

Captures all 18 synthetic GTK `--demo-ui` states with isolated temporary config
and XDG directories.

Because `grim` captures the full Wayland compositor output, live capture is
refused unless `--confirm-isolated-display` is explicitly passed while
`WAYLAND_DISPLAY` points to an isolated virtual compositor.
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --list)
      printf '%s\n' "${MODES[@]}"
      exit 0
      ;;
    --dry-run)
      DRY_RUN=1
      shift
      ;;
    --confirm-isolated-display)
      CONFIRM_ISOLATED_DISPLAY=1
      shift
      ;;
    --out)
      OUT_DIR="${2:?--out requires a directory}"
      shift 2
      ;;
    --bin)
      BIN="${2:?--bin requires a path}"
      shift 2
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "unknown argument: $1" >&2
      usage >&2
      exit 2
      ;;
  esac
done

if [[ "$DRY_RUN" -eq 1 ]]; then
  echo "DRY RUN — would capture ${#MODES[@]} synthetic modes using $BIN (isolated temp config + XDG):"
  for mode in "${MODES[@]}"; do
    echo "  $BIN --config <tmp>/config.toml --demo-ui $mode -> ${OUT_DIR:-<out-dir>}/${mode}.png"
  done
  exit 0
fi

if [[ -z "$OUT_DIR" ]]; then
  echo "error: --out <dir> is required unless --list or --dry-run is given" >&2
  exit 2
fi
if [[ "$CONFIRM_ISOLATED_DISPLAY" -ne 1 ]]; then
  echo "error: refusing to run grim without --confirm-isolated-display (use an isolated virtual Wayland display to avoid capturing private desktop windows)" >&2
  exit 2
fi
if [[ ! -x "$BIN" ]]; then
  echo "error: binary not executable: $BIN (build with: cargo build -p miaotype-app)" >&2
  exit 1
fi
if [[ -z "${WAYLAND_DISPLAY:-}" ]]; then
  echo "error: WAYLAND_DISPLAY is not set; skipping live capture" >&2
  exit 1
fi
if [[ "$WAYLAND_DISPLAY" = /* ]]; then
  WAYLAND_SOCKET="$WAYLAND_DISPLAY"
else
  if [[ -z "${XDG_RUNTIME_DIR:-}" ]]; then
    echo "error: XDG_RUNTIME_DIR is not set for relative WAYLAND_DISPLAY '$WAYLAND_DISPLAY'" >&2
    exit 1
  fi
  WAYLAND_SOCKET="${XDG_RUNTIME_DIR%/}/$WAYLAND_DISPLAY"
fi
if [[ ! -S "$WAYLAND_SOCKET" ]]; then
  echo "error: Wayland socket does not exist: $WAYLAND_SOCKET" >&2
  exit 1
fi
if ! command -v grim >/dev/null 2>&1; then
  echo "error: grim not found in PATH" >&2
  exit 1
fi

TMP_ROOT="$(mktemp -d "${TMPDIR:-/tmp}/miaotype-baseline.XXXXXX")"
mkdir -p "$TMP_ROOT/config/miaotype" "$TMP_ROOT/data" "$TMP_ROOT/state" "$TMP_ROOT/cache"
cat >"$TMP_ROOT/config/miaotype/config.toml" <<'EOF'
quick_paste_enabled = false
auto_expand_draft = true
EOF

mkdir -p "$OUT_DIR"

for mode in "${MODES[@]}"; do
  env \
    WAYLAND_DISPLAY="$WAYLAND_SOCKET" \
    XDG_CONFIG_HOME="$TMP_ROOT/config" \
    XDG_DATA_HOME="$TMP_ROOT/data" \
    XDG_STATE_HOME="$TMP_ROOT/state" \
    XDG_CACHE_HOME="$TMP_ROOT/cache" \
    "$BIN" --config "$TMP_ROOT/config/miaotype/config.toml" --demo-ui "$mode" >/dev/null 2>&1 &
  ACTIVE_PID=$!

  sleep "$WAIT_SECS"
  if ! kill -0 "$ACTIVE_PID" 2>/dev/null; then
    wait "$ACTIVE_PID" 2>/dev/null || true
    ACTIVE_PID=""
    echo "error: demo mode '$mode' exited before screenshot capture" >&2
    exit 1
  fi

  WAYLAND_DISPLAY="$WAYLAND_SOCKET" grim "$OUT_DIR/${mode}.png"
  kill -TERM "$ACTIVE_PID" 2>/dev/null || true
  wait "$ACTIVE_PID" 2>/dev/null || true
  ACTIVE_PID=""
  echo "captured: $OUT_DIR/${mode}.png"
done
