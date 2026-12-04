#!/bin/sh
# Installer for appstore-connect-mcp (Linux and macOS).
#
#   curl -fsSL https://codeload.github.com/filipov-dev/appstore-connect-mcp/tar.gz/refs/heads/install | tar -xzO | sh
#   ... | tar -xzO | sh -s -- --version v0.1.0 --prefix "$HOME/.local"
#
# Downloads the release archive for this OS and CPU, verifies it against the
# release SHA256SUMS, and installs the `appstore-connect-mcp` binary into
# ~/.local/bin (or <prefix>/bin, or --bin-dir). No sudo. Running it again
# updates the binary in place.
#
# The list of releases (archive links and checksums) is filled in by the
# release pipeline in the copy published on the `install` branch. A copy
# without the list (for example, from the main branch) downloads that branch
# to read it.
set -eu

REPO_URL="https://github.com/filipov-dev/appstore-connect-mcp"
INSTALLER_URL="https://codeload.github.com/filipov-dev/appstore-connect-mcp/tar.gz/refs/heads/install"
BIN_NAME="appstore-connect-mcp"

# Release list: "<tag> <asset name> <sha256 or -> <url>" per line, newest
# release first. Filled in by the release pipeline; keep the markers.
# @@RELEASES_BEGIN@@
RELEASES='
v0.4.2 appstore-connect-mcp-v0.4.2-macos-universal.tar.gz 1e4c9bb762cb70276ca2ecbe6b4fa68e838f2b6987abd0d41ca01d3b9dd6fa88 https://github.com/filipov-dev/appstore-connect-mcp/releases/download/v0.4.2/appstore-connect-mcp-v0.4.2-macos-universal.tar.gz
v0.4.2 appstore-connect-mcp-v0.4.2-linux-x86_64.tar.gz f6f227ec269ddfc8d97023f4887afb65088cbb2088244848f493864b478b15c6 https://github.com/filipov-dev/appstore-connect-mcp/releases/download/v0.4.2/appstore-connect-mcp-v0.4.2-linux-x86_64.tar.gz
v0.4.2 appstore-connect-mcp-v0.4.2-linux-aarch64.tar.gz 043270a135da979a54793ccbc434028498f75654bc4c56dc21eba289f3fc7eb2 https://github.com/filipov-dev/appstore-connect-mcp/releases/download/v0.4.2/appstore-connect-mcp-v0.4.2-linux-aarch64.tar.gz
v0.4.2 SHA256SUMS - https://github.com/filipov-dev/appstore-connect-mcp/releases/download/v0.4.2/SHA256SUMS
v0.4.1 appstore-connect-mcp-v0.4.1-macos-universal.tar.gz d31524d7b81365dcde1d20eb97bfe561bf435a1489b726ad9ac8044af19a1ca7 https://github.com/filipov-dev/appstore-connect-mcp/releases/download/v0.4.1/appstore-connect-mcp-v0.4.1-macos-universal.tar.gz
v0.4.1 appstore-connect-mcp-v0.4.1-linux-x86_64.tar.gz 053be21af9ea91fc725e93ec1fd0d2c99e34a16e047574b5cdc9d213bba1f3e3 https://github.com/filipov-dev/appstore-connect-mcp/releases/download/v0.4.1/appstore-connect-mcp-v0.4.1-linux-x86_64.tar.gz
v0.4.1 appstore-connect-mcp-v0.4.1-linux-aarch64.tar.gz cdab3b6f6ac0e19df3b1e4f1185fe575654a961d08a57d03ab3e24393a52998f https://github.com/filipov-dev/appstore-connect-mcp/releases/download/v0.4.1/appstore-connect-mcp-v0.4.1-linux-aarch64.tar.gz
v0.4.1 SHA256SUMS - https://github.com/filipov-dev/appstore-connect-mcp/releases/download/v0.4.1/SHA256SUMS
v0.4.0 appstore-connect-mcp-v0.4.0-macos-universal.tar.gz d29c11efa660be9c090d94fd853d83cb613de53adb3b3fb8a62d5fa31f30c997 https://github.com/filipov-dev/appstore-connect-mcp/releases/download/v0.4.0/appstore-connect-mcp-v0.4.0-macos-universal.tar.gz
v0.4.0 appstore-connect-mcp-v0.4.0-linux-x86_64.tar.gz 119ecf6fbbfe84128529b1b6eeef7dcb68e9da8347f99b5c72f3c6c1ffb699e3 https://github.com/filipov-dev/appstore-connect-mcp/releases/download/v0.4.0/appstore-connect-mcp-v0.4.0-linux-x86_64.tar.gz
v0.4.0 appstore-connect-mcp-v0.4.0-linux-aarch64.tar.gz 9f2791cefb93d1f2ffe7ab8389ca2777c52c97f4286f2bde29769517566cb165 https://github.com/filipov-dev/appstore-connect-mcp/releases/download/v0.4.0/appstore-connect-mcp-v0.4.0-linux-aarch64.tar.gz
v0.4.0 SHA256SUMS - https://github.com/filipov-dev/appstore-connect-mcp/releases/download/v0.4.0/SHA256SUMS
v0.3.3 appstore-connect-mcp-v0.3.3-macos-universal.tar.gz f3a1416498af039c3d1fee8f1b00a5636ffe7096baa83ed99b93f183b41d1208 https://github.com/filipov-dev/appstore-connect-mcp/releases/download/v0.3.3/appstore-connect-mcp-v0.3.3-macos-universal.tar.gz
v0.3.3 appstore-connect-mcp-v0.3.3-linux-x86_64.tar.gz 3475b9b27d83c693caf1e61e01f2fb9bcc2a930b10125e102d5bd6bd0e18d2ae https://github.com/filipov-dev/appstore-connect-mcp/releases/download/v0.3.3/appstore-connect-mcp-v0.3.3-linux-x86_64.tar.gz
v0.3.3 appstore-connect-mcp-v0.3.3-linux-aarch64.tar.gz d6dbd23c95b77f491223dcc2e8267891bcf852a158a875a9ced20d739b630be4 https://github.com/filipov-dev/appstore-connect-mcp/releases/download/v0.3.3/appstore-connect-mcp-v0.3.3-linux-aarch64.tar.gz
v0.3.3 SHA256SUMS - https://github.com/filipov-dev/appstore-connect-mcp/releases/download/v0.3.3/SHA256SUMS
v0.3.2 appstore-connect-mcp-v0.3.2-macos-universal.tar.gz 74efb6d3163b7952ee54fd67950b6e44904d9c75304f26c3fba27b98ec4ceaa6 https://github.com/filipov-dev/appstore-connect-mcp/releases/download/v0.3.2/appstore-connect-mcp-v0.3.2-macos-universal.tar.gz
v0.3.2 appstore-connect-mcp-v0.3.2-linux-x86_64.tar.gz 0bff3785f05ea7c0935ae510e87d996663d12103e840d34f2ce7aa4fc9eda2be https://github.com/filipov-dev/appstore-connect-mcp/releases/download/v0.3.2/appstore-connect-mcp-v0.3.2-linux-x86_64.tar.gz
v0.3.2 appstore-connect-mcp-v0.3.2-linux-aarch64.tar.gz d94481f92a20ff6e68e776c701e611499d51cd48b103d57570519ca2cf4b8039 https://github.com/filipov-dev/appstore-connect-mcp/releases/download/v0.3.2/appstore-connect-mcp-v0.3.2-linux-aarch64.tar.gz
v0.3.2 SHA256SUMS - https://github.com/filipov-dev/appstore-connect-mcp/releases/download/v0.3.2/SHA256SUMS
v0.3.0 appstore-connect-mcp-v0.3.0-macos-universal.tar.gz 4277374059e0d5de7559e5d8fb10cdcf9bebdbc72f6e596ba80824325758df9c https://github.com/filipov-dev/appstore-connect-mcp/releases/download/v0.3.0/appstore-connect-mcp-v0.3.0-macos-universal.tar.gz
v0.3.0 appstore-connect-mcp-v0.3.0-linux-x86_64.tar.gz 3a7b2914564199adc295c727215b570ef87debe2833bd07738c3edd043a516df https://github.com/filipov-dev/appstore-connect-mcp/releases/download/v0.3.0/appstore-connect-mcp-v0.3.0-linux-x86_64.tar.gz
v0.3.0 appstore-connect-mcp-v0.3.0-linux-aarch64.tar.gz c57239ae222aa86463d32de6cbc90a9b7aabf0e9565e9a700cad02f6e548b762 https://github.com/filipov-dev/appstore-connect-mcp/releases/download/v0.3.0/appstore-connect-mcp-v0.3.0-linux-aarch64.tar.gz
v0.3.0 SHA256SUMS - https://github.com/filipov-dev/appstore-connect-mcp/releases/download/v0.3.0/SHA256SUMS
v0.2.2 appstore-connect-mcp-v0.2.2-macos-universal.tar.gz ec069994a0eed3ebf0892f0593c104365c6d2a0e0ef8b683dd8cddcec2b0aed4 https://github.com/filipov-dev/appstore-connect-mcp/releases/download/v0.2.2/appstore-connect-mcp-v0.2.2-macos-universal.tar.gz
v0.2.2 appstore-connect-mcp-v0.2.2-linux-x86_64.tar.gz 6a5855f5b37f7cd5e962b371145102806df9286d404ea450438b9d4789b89544 https://github.com/filipov-dev/appstore-connect-mcp/releases/download/v0.2.2/appstore-connect-mcp-v0.2.2-linux-x86_64.tar.gz
v0.2.2 appstore-connect-mcp-v0.2.2-linux-aarch64.tar.gz f7da28daff4d431919c706d28eb2825780d527722d5d09d93066226feb3f06e0 https://github.com/filipov-dev/appstore-connect-mcp/releases/download/v0.2.2/appstore-connect-mcp-v0.2.2-linux-aarch64.tar.gz
v0.2.2 SHA256SUMS - https://github.com/filipov-dev/appstore-connect-mcp/releases/download/v0.2.2/SHA256SUMS
v0.2.1 appstore-connect-mcp-v0.2.1-macos-universal.tar.gz f3d22e9b28828ad4ece798e591f0bc39bdbb9631cc5edc23ffc546985ec686a5 https://github.com/filipov-dev/appstore-connect-mcp/releases/download/v0.2.1/appstore-connect-mcp-v0.2.1-macos-universal.tar.gz
v0.2.1 appstore-connect-mcp-v0.2.1-linux-x86_64.tar.gz ef65466f77c85e0896cb30460e97a4367022fcdca9b0fdf8f927cd45d9ce555b https://github.com/filipov-dev/appstore-connect-mcp/releases/download/v0.2.1/appstore-connect-mcp-v0.2.1-linux-x86_64.tar.gz
v0.2.1 appstore-connect-mcp-v0.2.1-linux-aarch64.tar.gz 9ef4e6848994c3919f97e8228fef0e04c7d66113d1d8431623aac7881043fdfd https://github.com/filipov-dev/appstore-connect-mcp/releases/download/v0.2.1/appstore-connect-mcp-v0.2.1-linux-aarch64.tar.gz
v0.2.1 SHA256SUMS - https://github.com/filipov-dev/appstore-connect-mcp/releases/download/v0.2.1/SHA256SUMS
v0.2.0 appstore-connect-mcp-v0.2.0-macos-universal.tar.gz 7e44ffab11d4609c962d4310f21395d33c1a5c14172145f5e9b30c363374c7a2 https://github.com/filipov-dev/appstore-connect-mcp/releases/download/v0.2.0/appstore-connect-mcp-v0.2.0-macos-universal.tar.gz
v0.2.0 appstore-connect-mcp-v0.2.0-linux-x86_64.tar.gz 1e54457b993cd4d345a0c7b54e998b240144e9a13e85919d691f0b1a62b45d25 https://github.com/filipov-dev/appstore-connect-mcp/releases/download/v0.2.0/appstore-connect-mcp-v0.2.0-linux-x86_64.tar.gz
v0.2.0 appstore-connect-mcp-v0.2.0-linux-aarch64.tar.gz ac7f95830fef3f1c018c49c045ba4b34c90591265c7802a239d5c2c966010c27 https://github.com/filipov-dev/appstore-connect-mcp/releases/download/v0.2.0/appstore-connect-mcp-v0.2.0-linux-aarch64.tar.gz
v0.2.0 SHA256SUMS - https://github.com/filipov-dev/appstore-connect-mcp/releases/download/v0.2.0/SHA256SUMS
v0.1.0 appstore-connect-mcp-v0.1.0-macos-universal.tar.gz 9db3ba42e3475b9a76a93b079cd756149b2fa7daddb95b4791c9006aeeb414fa https://github.com/filipov-dev/appstore-connect-mcp/releases/download/v0.1.0/appstore-connect-mcp-v0.1.0-macos-universal.tar.gz
v0.1.0 appstore-connect-mcp-v0.1.0-linux-x86_64.tar.gz eec162ff32242e0f06a555f50ec5c755017d953bfeaa7142a93fd8b247e758b4 https://github.com/filipov-dev/appstore-connect-mcp/releases/download/v0.1.0/appstore-connect-mcp-v0.1.0-linux-x86_64.tar.gz
v0.1.0 appstore-connect-mcp-v0.1.0-linux-aarch64.tar.gz 24fa744437ab7bff4dfee483fa7bffdfb4c3d851b103687eceb0b894c8465d07 https://github.com/filipov-dev/appstore-connect-mcp/releases/download/v0.1.0/appstore-connect-mcp-v0.1.0-linux-aarch64.tar.gz
v0.1.0 SHA256SUMS - https://github.com/filipov-dev/appstore-connect-mcp/releases/download/v0.1.0/SHA256SUMS
'
# @@RELEASES_END@@

usage() {
  cat <<EOF
Install or update appstore-connect-mcp.

Usage: install.sh [options]

Options:
  --version <vX.Y.Z>  Install this release instead of the latest one.
  --prefix <dir>      Install into <dir>/bin (default: \$HOME/.local).
  --bin-dir <dir>     Install into <dir> exactly (overrides --prefix).
  --force             Reinstall even if this version is already installed.
  --list              List the available releases and exit.
  -h, --help          Show this help.

With curl:
  curl -fsSL $INSTALLER_URL | tar -xzO | sh -s -- --version v0.1.0
EOF
}

say() { printf '%s\n' "$*" >&2; }
err() { say "error: $*"; exit 1; }

# Everything runs inside main(): a partially downloaded script does nothing,
# because sh reads the whole function before calling it.
main() {
  VERSION=""
  PREFIX=""
  BIN_DIR=""
  FORCE=0
  LIST=0
  while [ $# -gt 0 ]; do
    case "$1" in
      --version)
        [ $# -ge 2 ] || err "--version needs a value, for example --version v0.1.0"
        VERSION="$2"; shift 2 ;;
      --version=*) VERSION="${1#*=}"; shift ;;
      --prefix)
        [ $# -ge 2 ] || err "--prefix needs a directory"
        PREFIX="$2"; shift 2 ;;
      --prefix=*) PREFIX="${1#*=}"; shift ;;
      --bin-dir)
        [ $# -ge 2 ] || err "--bin-dir needs a directory"
        BIN_DIR="$2"; shift 2 ;;
      --bin-dir=*) BIN_DIR="${1#*=}"; shift ;;
      --force) FORCE=1; shift ;;
      --list) LIST=1; shift ;;
      -h | --help) usage; exit 0 ;;
      *) usage >&2; err "unknown option: $1" ;;
    esac
  done

  case "$VERSION" in
    "") ;;
    v*) ;;
    *) VERSION="v$VERSION" ;;
  esac
  if [ -n "$VERSION" ] && ! printf '%s' "$VERSION" | grep -Eq '^v[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.]+)?$'; then
    err "invalid version '$VERSION' (expected vX.Y.Z)"
  fi

  if [ -z "$BIN_DIR" ]; then
    if [ -n "$PREFIX" ]; then
      BIN_DIR="${PREFIX%/}/bin"
    else
      [ -n "${HOME:-}" ] || err "HOME is not set; pass --prefix or --bin-dir"
      BIN_DIR="$HOME/.local/bin"
    fi
  fi

  # --- Tools -------------------------------------------------------------------
  # Test hooks (used by the project's CI, not needed otherwise):
  # APPSTORE_CONNECT_MCP_INSTALL_TEST=1 allows file:// links in the release list,
  # APPSTORE_CONNECT_MCP_INSTALL_RELEASES=<file> replaces the release list.
  TEST_MODE="${APPSTORE_CONNECT_MCP_INSTALL_TEST:-0}"
  TEST_RELEASES="${APPSTORE_CONNECT_MCP_INSTALL_RELEASES:-}"

  if command -v curl >/dev/null 2>&1; then
    DOWNLOADER=curl
  elif command -v wget >/dev/null 2>&1; then
    DOWNLOADER=wget
  else
    err "curl or wget is required"
  fi
  # download <url> <file>: HTTPS only (redirects too, with curl).
  download() {
    case "$1" in
      https://*) ;;
      file://*)
        [ "$TEST_MODE" = 1 ] || return 1
        cp "${1#file://}" "$2"
        return
        ;;
      *) return 1 ;;
    esac
    if [ "$DOWNLOADER" = curl ]; then
      curl --proto '=https' --proto-redir '=https' --tlsv1.2 -fsSL --retry 3 \
        --connect-timeout 20 -o "$2" "$1"
    else
      wget -q -O "$2" "$1"
    fi
  }

  if command -v sha256sum >/dev/null 2>&1; then
    sha256_of() { sha256sum "$1" | cut -d' ' -f1; }
  elif command -v shasum >/dev/null 2>&1; then
    sha256_of() { shasum -a 256 "$1" | cut -d' ' -f1; }
  else
    err "sha256sum or shasum is required"
  fi
  command -v tar >/dev/null 2>&1 || err "tar is required"

  # --- Platform ----------------------------------------------------------------
  os="$(uname -s)"
  arch="$(uname -m)"
  case "$os" in
    Linux)
      case "$arch" in
        x86_64 | amd64) PLATFORM="linux-x86_64" ;;
        aarch64 | arm64) PLATFORM="linux-aarch64" ;;
        *) err "unsupported CPU '$arch' on Linux (x86_64 and aarch64 are supported); build from source: $REPO_URL" ;;
      esac
      ;;
    Darwin)
      # One universal binary for Apple silicon and Intel.
      PLATFORM="macos-universal"
      ;;
    *) err "unsupported OS '$os' (Linux and macOS are supported); build from source: $REPO_URL" ;;
  esac

  WORK="$(mktemp -d 2>/dev/null || mktemp -d -t appstore-connect-mcp)"
  trap 'rm -rf "$WORK"' EXIT
  trap 'exit 130' INT
  trap 'exit 143' TERM

  # --- Release list --------------------------------------------------------------
  if [ -n "$TEST_RELEASES" ]; then
    cp "$TEST_RELEASES" "$WORK/releases"
  elif [ -n "$RELEASES" ]; then
    printf '%s\n' "$RELEASES" > "$WORK/releases"
  else
    say "Fetching the release list..."
    download "$INSTALLER_URL" "$WORK/installer.tar.gz" \
      || err "cannot download the release list from $INSTALLER_URL"
    tar -xzOf "$WORK/installer.tar.gz" > "$WORK/installer.sh" \
      || err "cannot unpack the release list"
    sed -n '/^# @@RELEASES_BEGIN@@$/,/^# @@RELEASES_END@@$/p' "$WORK/installer.sh" > "$WORK/releases"
  fi
  # Only well-formed lines: tag, asset name, checksum, URL.
  grep -E '^v[0-9][^ ]* [^ ]+ ([0-9a-f]{64}|-) [^ ]+$' "$WORK/releases" > "$WORK/releases.ok" || true
  [ -s "$WORK/releases.ok" ] || err "the release list is empty; see $REPO_URL/releases"

  if [ "$LIST" -eq 1 ]; then
    cut -d' ' -f1 "$WORK/releases.ok" | uniq
    exit 0
  fi

  if [ -z "$VERSION" ]; then
    # The list is ordered newest first.
    VERSION="$(head -n1 "$WORK/releases.ok" | cut -d' ' -f1)"
  fi
  ARCHIVE="$BIN_NAME-$VERSION-$PLATFORM.tar.gz"

  # lookup <asset name> -> "<sha256> <url>"
  lookup() {
    awk -v t="$VERSION" -v n="$1" '$1 == t && $2 == n { print $3, $4; exit }' "$WORK/releases.ok"
  }
  archive_entry="$(lookup "$ARCHIVE")"
  if [ -z "$archive_entry" ]; then
    if ! cut -d' ' -f1 "$WORK/releases.ok" | grep -qx "$VERSION"; then
      err "release $VERSION is not available for installation. Available: $(cut -d' ' -f1 "$WORK/releases.ok" | uniq | tr '\n' ' ')"
    fi
    err "release $VERSION has no archive for $PLATFORM"
  fi
  archive_sha="${archive_entry%% *}"
  archive_url="${archive_entry#* }"
  sums_entry="$(lookup SHA256SUMS)"
  [ -n "$sums_entry" ] || err "release $VERSION has no SHA256SUMS"
  sums_url="${sums_entry#* }"

  # --- Already installed? ----------------------------------------------------------
  target="$BIN_DIR/$BIN_NAME"
  if [ "$FORCE" -eq 0 ] && [ -x "$target" ]; then
    current="$("$target" --version </dev/null 2>/dev/null | awk '{ print $2 }' || true)"
    if [ "v$current" = "$VERSION" ]; then
      say "$BIN_NAME $VERSION is already installed in $BIN_DIR (use --force to reinstall)."
      exit 0
    fi
  fi

  # --- Download and verify ---------------------------------------------------------
  say "Downloading $ARCHIVE..."
  download "$archive_url" "$WORK/$ARCHIVE" || err "download failed: $archive_url"
  download "$sums_url" "$WORK/SHA256SUMS" || err "download failed: $sums_url"

  expected="$(awk -v n="$ARCHIVE" '{ f = $2; sub(/^\*/, "", f) } f == n { print $1; exit }' "$WORK/SHA256SUMS")"
  [ -n "$expected" ] || err "SHA256SUMS of $VERSION has no entry for $ARCHIVE"
  actual="$(sha256_of "$WORK/$ARCHIVE")"
  if [ "$actual" != "$expected" ]; then
    err "checksum mismatch for $ARCHIVE: got $actual, SHA256SUMS has $expected"
  fi
  if [ "$archive_sha" != "-" ] && [ "$archive_sha" != "$expected" ]; then
    err "checksum of $ARCHIVE in SHA256SUMS does not match the release list"
  fi
  say "Checksum OK (sha256 $actual)."

  # --- Install ---------------------------------------------------------------------
  mkdir "$WORK/unpacked"
  tar -xzf "$WORK/$ARCHIVE" -C "$WORK/unpacked" || err "cannot unpack $ARCHIVE"
  binary="$WORK/unpacked/$BIN_NAME-$VERSION-$PLATFORM/$BIN_NAME"
  [ -f "$binary" ] || err "$ARCHIVE does not contain $BIN_NAME"
  chmod 0755 "$binary"
  "$binary" --version </dev/null >/dev/null 2>&1 || err "the downloaded binary does not run on this system ($os $arch)"

  mkdir -p "$BIN_DIR" || err "cannot create $BIN_DIR"
  # Copy next to the target and rename: the swap is atomic, and a running
  # server keeps its old binary.
  tmp_target="$BIN_DIR/.$BIN_NAME.tmp.$$"
  cp "$binary" "$tmp_target" || err "cannot write to $BIN_DIR (pass --prefix or --bin-dir)"
  chmod 0755 "$tmp_target"
  mv -f "$tmp_target" "$target" || { rm -f "$tmp_target"; err "cannot replace $target"; }

  say "Installed $("$target" --version </dev/null) to $target"

  # --- PATH ----------------------------------------------------------------------
  case ":${PATH:-}:" in
    *":$BIN_DIR:"* | *":${BIN_DIR%/}:"*)
      found="$(command -v "$BIN_NAME" 2>/dev/null || true)"
      if [ -n "$found" ] && [ "$found" != "$target" ]; then
        say "warning: '$BIN_NAME' in PATH resolves to $found, not $target."
      fi
      ;;
    *)
      say ""
      say "warning: $BIN_DIR is not in PATH. Add it and open a new terminal:"
      case "${SHELL:-}" in
        */zsh) say "  echo 'export PATH=\"$BIN_DIR:\$PATH\"' >> ~/.zshrc" ;;
        */bash)
          if [ "$os" = Darwin ]; then
            say "  echo 'export PATH=\"$BIN_DIR:\$PATH\"' >> ~/.bash_profile"
          else
            say "  echo 'export PATH=\"$BIN_DIR:\$PATH\"' >> ~/.bashrc"
          fi
          ;;
        */fish) say "  fish_add_path '$BIN_DIR'" ;;
        *) say "  echo 'export PATH=\"$BIN_DIR:\$PATH\"' >> ~/.profile" ;;
      esac
      ;;
  esac

  say ""
  say "Next: register the server in an MCP client, for example:"
  say "  $BIN_NAME connect claude-code"
}

main "$@"
