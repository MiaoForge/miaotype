#!/usr/bin/env bash
set -euo pipefail

# Reusable Linux build/stage/verification script for MiaoType release artifacts.
# Stages all four dedicated binaries side-by-side so sibling discovery works
# without searching PATH:
#   - miaotype
#   - miaotyped (keeps GTK4 fallback)
#   - miaotype-desktop
#   - miaotype-overlay
#
# Never installs into the user environment, never touches running daemons,
# and never creates symlinks or generic `overlay` filenames in release archives.

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
DO_BUILD=0
OUT_DIR=""
APPDIR=""
BIN_DIR=""
DESKTOP_BIN_DIR=""
VERSION=""
ARCHIVE_NAME=""
SKIP_APPDIR=0
VERIFY_ONLY=0

usage() {
  cat <<'EOF'
Usage: scripts/stage-linux-release.sh [options]

Options:
  --build                    Build root workspace and Tauri shared clients first.
  --version <ver>            Release version (default: Cargo.toml workspace version).
  --out-dir <dir>            Staging output directory (default: <repo>/dist).
  --appdir <dir>             AppDir output directory (default: <repo>/AppDir).
  --no-appdir                Skip staging AppDir.
  --bin-dir <dir>            Root release binaries dir (default: <repo>/target/release).
  --desktop-bin-dir <dir>    Desktop release binaries dir
                             (default: <repo>/apps/desktop/src-tauri/target/release).
  --archive <path>           Output tar.gz path
                             (default: <repo>/miaotype-linux-<arch>.tar.gz).
  --verify-only              Validate staged outputs & metadata without rebuilding.
  -h, --help                 Show this help message.
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --build)
      DO_BUILD=1
      shift
      ;;
    --version)
      VERSION="$2"
      shift 2
      ;;
    --out-dir)
      OUT_DIR="$2"
      shift 2
      ;;
    --appdir)
      APPDIR="$2"
      shift 2
      ;;
    --no-appdir)
      SKIP_APPDIR=1
      shift
      ;;
    --bin-dir)
      BIN_DIR="$2"
      shift 2
      ;;
    --desktop-bin-dir)
      DESKTOP_BIN_DIR="$2"
      shift 2
      ;;
    --archive)
      ARCHIVE_NAME="$2"
      shift 2
      ;;
    --verify-only)
      VERIFY_ONLY=1
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "ERROR: unknown option: $1" >&2
      usage >&2
      exit 2
      ;;
  esac
done

ARCH="$(uname -m)"
if [[ -z "${VERSION}" ]]; then
  VERSION="$(python3 - "${ROOT_DIR}/Cargo.toml" <<'PY'
import sys, tomllib
with open(sys.argv[1], "rb") as f:
    print(tomllib.load(f)["workspace"]["package"]["version"])
PY
)"
fi

OUT_DIR="${OUT_DIR:-${ROOT_DIR}/dist}"
APPDIR="${APPDIR:-${ROOT_DIR}/AppDir}"
BIN_DIR="${BIN_DIR:-${ROOT_DIR}/target/release}"
DESKTOP_BIN_DIR="${DESKTOP_BIN_DIR:-${ROOT_DIR}/apps/desktop/src-tauri/target/release}"
PACKAGE_DIR="miaotype-linux-${ARCH}"
ARCHIVE_NAME="${ARCHIVE_NAME:-${ROOT_DIR}/${PACKAGE_DIR}.tar.gz}"

REQUIRED_CORE_BINS=("miaotype" "miaotyped")
REQUIRED_DESKTOP_BINS=("miaotype-desktop" "miaotype-overlay")

require_executable() {
  local path="$1"
  if [[ ! -f "${path}" || -L "${path}" || ! -x "${path}" ]]; then
    echo "ERROR: missing or non-executable regular file: ${path}" >&2
    exit 1
  fi
}

verify_archive() {
  local archive="$1"
  local listing
  listing="$(tar -tvzf "${archive}")"
  if echo "${listing}" | grep -qE '^[^-d]'; then
    echo "ERROR: archive contains non-regular file or link!" >&2
    echo "${listing}" >&2
    exit 1
  fi
  for bin in "${REQUIRED_CORE_BINS[@]}" "${REQUIRED_DESKTOP_BINS[@]}"; do
    if ! echo "${listing}" | grep -qE "[[:space:]]${PACKAGE_DIR}/${bin}\$"; then
      echo "ERROR: archive missing expected binary: ${PACKAGE_DIR}/${bin}" >&2
      exit 1
    fi
  done
  if echo "${listing}" | grep -qE "[[:space:]]${PACKAGE_DIR}/overlay\$"; then
    echo "ERROR: archive must not ship generic filename \`overlay\`!" >&2
    exit 1
  fi
  echo "OK: verified archive ${archive} (${PACKAGE_DIR}: all 4 branded binaries, regular files only)"
}

verify_appdir() {
  local dir="$1"
  for bin in "${REQUIRED_CORE_BINS[@]}" "${REQUIRED_DESKTOP_BINS[@]}"; do
    require_executable "${dir}/usr/bin/${bin}"
  done
  if [[ -e "${dir}/usr/bin/overlay" ]]; then
    echo "ERROR: AppDir must not ship generic filename \`overlay\`!" >&2
    exit 1
  fi
  require_executable "${dir}/AppRun"
  if [[ ! -f "${dir}/miaotype.desktop" || ! -f "${dir}/usr/share/applications/miaotype.desktop" ]]; then
    echo "ERROR: AppDir missing desktop entry" >&2
    exit 1
  fi
  echo "OK: verified AppDir ${dir} (all 4 branded binaries + AppRun + desktop entry)"
}

if [[ "${VERIFY_ONLY}" -eq 1 ]]; then
  verify_archive "${ARCHIVE_NAME}"
  if [[ "${SKIP_APPDIR}" -eq 0 ]]; then
    verify_appdir "${APPDIR}"
  fi
  exit 0
fi

if [[ "${DO_BUILD}" -eq 1 ]]; then
  echo "==> Building root workspace release binaries (${VERSION})..."
  (cd "${ROOT_DIR}" && cargo build --workspace --release --locked)

  echo "==> Installing, testing, and building shared desktop frontend..."
  (cd "${ROOT_DIR}/apps/desktop" && npm ci && npm test && npm run build)

  echo "==> Building shared Tauri clients (miaotype-desktop, miaotype-overlay)..."
  (cd "${ROOT_DIR}/apps/desktop/src-tauri" && cargo test --locked && cargo build --bins --release --locked --features tauri/custom-protocol)
fi

for bin in "${REQUIRED_CORE_BINS[@]}"; do
  require_executable "${BIN_DIR}/${bin}"
done
for bin in "${REQUIRED_DESKTOP_BINS[@]}"; do
  require_executable "${DESKTOP_BIN_DIR}/${bin}"
done

# 1. Portable tar.gz (strictly regular files & dirs for safe extraction & updater)
STAGE_DIR="${OUT_DIR}/${PACKAGE_DIR}"
mkdir -p "${OUT_DIR}"
mkdir "${STAGE_DIR}"
mkdir -p "${STAGE_DIR}/assets/icons" \
         "${STAGE_DIR}/packaging/desktop" \
         "${STAGE_DIR}/packaging/systemd"

for bin in "${REQUIRED_CORE_BINS[@]}"; do
  install -m 0755 "${BIN_DIR}/${bin}" "${STAGE_DIR}/${bin}"
done
for bin in "${REQUIRED_DESKTOP_BINS[@]}"; do
  install -m 0755 "${DESKTOP_BIN_DIR}/${bin}" "${STAGE_DIR}/${bin}"
done

install -m 0644 "${ROOT_DIR}/config.example.toml" "${STAGE_DIR}/config.example.toml"
install -m 0644 "${ROOT_DIR}/README.md" "${STAGE_DIR}/README.md"
install -m 0644 "${ROOT_DIR}/LICENSE-MIT" "${STAGE_DIR}/LICENSE-MIT"
install -m 0644 "${ROOT_DIR}/LICENSE-APACHE" "${STAGE_DIR}/LICENSE-APACHE"
install -m 0644 "${ROOT_DIR}/assets/icons/miaotype.svg" "${STAGE_DIR}/assets/icons/miaotype.svg"
install -m 0644 "${ROOT_DIR}/packaging/desktop/miaotype.desktop" "${STAGE_DIR}/packaging/desktop/miaotype.desktop"
install -m 0644 "${ROOT_DIR}"/packaging/systemd/*.example "${STAGE_DIR}/packaging/systemd/"

mkdir -p "$(dirname "${ARCHIVE_NAME}")"
[[ ! -e "$ARCHIVE_NAME" && ! -L "$ARCHIVE_NAME" ]] || { echo "Archive already exists: $ARCHIVE_NAME" >&2; exit 1; }
tar --no-same-owner -czf "${ARCHIVE_NAME}" -C "${OUT_DIR}" "${PACKAGE_DIR}"
verify_archive "${ARCHIVE_NAME}"

# 2. Portable AppDir (uses host GTK4 fallback + host WebKitGTK/PipeWire/Wayland)
if [[ "${SKIP_APPDIR}" -eq 0 ]]; then
  mkdir "${APPDIR}"
  mkdir -p "${APPDIR}/usr/bin" \
           "${APPDIR}/usr/share/applications" \
           "${APPDIR}/usr/share/icons/hicolor/scalable/apps" \
           "${APPDIR}/usr/share/doc/miaotype" \
           "${APPDIR}/usr/share/licenses/miaotype"

  install -m 0755 "${ROOT_DIR}/packaging/appimage/AppRun" "${APPDIR}/AppRun"
  for bin in "${REQUIRED_CORE_BINS[@]}"; do
    install -m 0755 "${BIN_DIR}/${bin}" "${APPDIR}/usr/bin/${bin}"
  done
  for bin in "${REQUIRED_DESKTOP_BINS[@]}"; do
    install -m 0755 "${DESKTOP_BIN_DIR}/${bin}" "${APPDIR}/usr/bin/${bin}"
  done
  install -m 0644 "${ROOT_DIR}/assets/icons/miaotype.svg" "${APPDIR}/miaotype.svg"
  install -m 0644 "${ROOT_DIR}/assets/icons/miaotype.svg" "${APPDIR}/.DirIcon"
  install -m 0644 "${ROOT_DIR}/assets/icons/miaotype.svg" "${APPDIR}/usr/share/icons/hicolor/scalable/apps/miaotype.svg"
  install -m 0644 "${ROOT_DIR}/config.example.toml" "${APPDIR}/usr/share/doc/miaotype/config.example.toml"
  install -m 0644 "${ROOT_DIR}/packaging/systemd/miaotype-llm.service.example" "${APPDIR}/usr/share/doc/miaotype/miaotype-llm.service.example"
  install -m 0644 "${ROOT_DIR}/LICENSE-MIT" "${APPDIR}/usr/share/licenses/miaotype/LICENSE-MIT"
  install -m 0644 "${ROOT_DIR}/LICENSE-APACHE" "${APPDIR}/usr/share/licenses/miaotype/LICENSE-APACHE"

  sed 's|^Exec=.*|Exec=AppRun|' "${ROOT_DIR}/packaging/desktop/miaotype.desktop" > "${APPDIR}/miaotype.desktop"
  install -m 0644 "${APPDIR}/miaotype.desktop" "${APPDIR}/usr/share/applications/miaotype.desktop"
  if command -v desktop-file-validate >/dev/null 2>&1; then
    desktop-file-validate "${APPDIR}/miaotype.desktop"
  fi
  verify_appdir "${APPDIR}"
fi
