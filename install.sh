#!/usr/bin/env sh
# Official Linux & macOS user-level installer for ROrchestrator (RO and rorch).
#
# Usage:
#   curl -fsSL https://raw.githubusercontent.com/RidTheWann/ROrchestrator/main/install.sh | sh
#
# Optional environment variables:
#   RORCH_VERSION      Release tag to install (e.g. v0.7.0). Default: latest stable release.
#   RORCH_INSTALL_DIR  Installation directory. Default: $HOME/.local/bin
#   RORCH_REPO         GitHub repository. Default: RidTheWann/ROrchestrator

set -eu

REPO="${RORCH_REPO:-RidTheWann/ROrchestrator}"
INSTALL_DIR="${RORCH_INSTALL_DIR:-$HOME/.local/bin}"
VERSION="${RORCH_VERSION:-}"

say() {
    printf '==> %s\n' "$1"
}

err() {
    printf 'error: %s\n' "$1" >&2
    exit 1
}

need_cmd() {
    command -v "$1" >/dev/null 2>&1
}

# Every download is HTTPS-only (redirects included) with TLS 1.2 or newer.
CURL_SECURE="--proto =https --proto-redir =https --tlsv1.2"

# wget_secure checks that wget can enforce the same (GNU wget; BusyBox wget
# cannot) and refuses otherwise.
wget_secure() {
    if ! wget --help 2>&1 | grep -q -- '--secure-protocol'; then
        err "this wget cannot enforce HTTPS with TLS 1.2+; install curl (or GNU wget) and retry"
    fi
}

detect_os() {
    os="$(uname -s)"
    case "$os" in
        Linux)  printf 'linux' ;;
        Darwin) printf 'darwin' ;;
        *)      err "unsupported operating system: $os (supported: Linux, macOS)" ;;
    esac
}

detect_arch() {
    arch="$(uname -m)"
    case "$arch" in
        x86_64|amd64)   printf 'amd64' ;;
        arm64|aarch64)  printf 'arm64' ;;
        *)              err "unsupported CPU architecture: $arch (supported: amd64, arm64)" ;;
    esac
}

fetch_text() {
    url="$1"
    if need_cmd curl; then
        # shellcheck disable=SC2086 # CURL_SECURE is a list of options
        curl $CURL_SECURE -fsSL -H "Accept: application/vnd.github+json" -H "User-Agent: ROrchestrator-Installer" "$url"
    elif need_cmd wget; then
        wget_secure
        wget --https-only --secure-protocol=TLSv1_2 -qO- --header="Accept: application/vnd.github+json" --header="User-Agent: ROrchestrator-Installer" "$url"
    else
        err "neither 'curl' nor 'wget' was found; install one of them and retry"
    fi
}

download_file() {
    url="$1"
    dest="$2"
    if need_cmd curl; then
        # shellcheck disable=SC2086 # CURL_SECURE is a list of options
        curl $CURL_SECURE -fsSL -H "User-Agent: ROrchestrator-Installer" -o "$dest" "$url"
    elif need_cmd wget; then
        wget_secure
        wget --https-only --secure-protocol=TLSv1_2 -q --header="User-Agent: ROrchestrator-Installer" -O "$dest" "$url"
    else
        err "neither 'curl' nor 'wget' was found; install one of them and retry"
    fi
}

sha256_file() {
    file="$1"
    if need_cmd sha256sum; then
        sha256sum "$file" | awk '{print $1}'
    elif need_cmd shasum; then
        shasum -a 256 "$file" | awk '{print $1}'
    else
        err "neither 'sha256sum' nor 'shasum' was found; refusing to install without checksum verification"
    fi
}

if ! need_cmd tar; then
    err "'tar' is required to extract release archives"
fi

OS="$(detect_os)"
ARCH="$(detect_arch)"
say "Detected platform: ${OS}/${ARCH}"

if [ -z "$VERSION" ]; then
    say "Fetching latest stable release from github.com/${REPO}"
    API_URL="https://api.github.com/repos/${REPO}/releases/latest"
    TAG=""
    if RELEASE_JSON="$(fetch_text "$API_URL" 2>/dev/null)"; then
        TAG="$(printf '%s\n' "$RELEASE_JSON" | sed -n 's/.*"tag_name"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' | head -n 1)"
    fi
    # Fall back to GitHub's web redirect (no API rate limit) if api.github.com returned 403/429.
    if [ -z "$TAG" ] && need_cmd curl; then
        # shellcheck disable=SC2086 # CURL_SECURE is a list of options
        FINAL_URL="$(curl $CURL_SECURE -fsSL -o /dev/null -w '%{url_effective}' "https://github.com/${REPO}/releases/latest" 2>/dev/null || true)"
        case "$FINAL_URL" in
            */releases/tag/*) TAG="${FINAL_URL##*/releases/tag/}" ;;
        esac
    fi
    if [ -z "$TAG" ]; then
        err "no stable GitHub release found for ${REPO} (${API_URL}). A stable release tag (e.g. v0.7.0) must be published on GitHub before this installer can download prebuilt binaries. To build from source instead: git clone https://github.com/${REPO}.git && go build -o RO ./cmd/RO"
    fi
else
    case "$VERSION" in
        v*) TAG="$VERSION" ;;
        *)  TAG="v${VERSION}" ;;
    esac
    say "Selected release: ${TAG}"
fi

if [ -z "$TAG" ]; then
    err "could not determine release tag from GitHub response"
fi
case "$TAG" in
    *[!0-9A-Za-z.+-]*) err "unexpected release tag '${TAG}' (expected vMAJOR.MINOR.PATCH)" ;;
esac
if ! printf '%s\n' "$TAG" | grep -Eq '^v[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?(\+[0-9A-Za-z.-]+)?$'; then
    err "unexpected release tag '${TAG}' (expected vMAJOR.MINOR.PATCH)"
fi

VER_NO_V="${TAG#v}"
ARCHIVE_NAME="ROrchestrator_${VER_NO_V}_${OS}_${ARCH}.tar.gz"
CHECKSUM_NAME="SHA256SUMS"
BASE_URL="https://github.com/${REPO}/releases/download/${TAG}"

TMP_DIR="$(mktemp -d 2>/dev/null || mktemp -d -t rorch-install)"
RO_STAGED=""
RORCH_STAGED=""
cleanup() {
    rm -rf "$TMP_DIR"
    # Staged copies left by a failed install (removed once renamed).
    [ -z "$RO_STAGED" ] || rm -f "$RO_STAGED"
    [ -z "$RORCH_STAGED" ] || rm -f "$RORCH_STAGED"
}
trap cleanup EXIT INT TERM

ARCHIVE_PATH="${TMP_DIR}/${ARCHIVE_NAME}"
CHECKSUM_PATH="${TMP_DIR}/${CHECKSUM_NAME}"
EXTRACT_DIR="${TMP_DIR}/extract"

say "Downloading ${ARCHIVE_NAME}"
if ! download_file "${BASE_URL}/${ARCHIVE_NAME}" "$ARCHIVE_PATH"; then
    err "failed to download ${BASE_URL}/${ARCHIVE_NAME} (check that release ${TAG} includes ${OS}/${ARCH})"
fi

say "Downloading ${CHECKSUM_NAME}"
if ! download_file "${BASE_URL}/${CHECKSUM_NAME}" "$CHECKSUM_PATH"; then
    err "failed to download ${CHECKSUM_NAME}; refusing to install unverified binaries"
fi

say "Verifying SHA-256 checksum"
EXPECTED_HASH="$(awk -v name="$ARCHIVE_NAME" '{
    f = $2
    sub(/^\*/, "", f)
    if (f == name) { print tolower($1); exit }
}' "$CHECKSUM_PATH")"

if [ -z "$EXPECTED_HASH" ]; then
    err "no SHA-256 checksum entry found for ${ARCHIVE_NAME} in ${CHECKSUM_NAME}"
fi

ACTUAL_HASH="$(sha256_file "$ARCHIVE_PATH" | tr '[:upper:]' '[:lower:]')"
if [ "$ACTUAL_HASH" != "$EXPECTED_HASH" ]; then
    err "SHA-256 checksum mismatch for ${ARCHIVE_NAME}! Expected ${EXPECTED_HASH}, got ${ACTUAL_HASH}"
fi
printf '    Checksum verified (%s)\n' "$ACTUAL_HASH"

say "Extracting verified archive"
mkdir -p "$EXTRACT_DIR"
tar -xzf "$ARCHIVE_PATH" -C "$EXTRACT_DIR"

RO_SRC="$(find "$EXTRACT_DIR" -type f -name 'RO' | head -n 1)"
RORCH_SRC="$(find "$EXTRACT_DIR" -type f -name 'rorch' | head -n 1)"
if [ -z "$RO_SRC" ] || [ -z "$RORCH_SRC" ]; then
    err "archive ${ARCHIVE_NAME} is incomplete (missing RO or rorch); existing installation was not modified"
fi

say "Installing into ${INSTALL_DIR}"
mkdir -p "$INSTALL_DIR"

# Stage into unpredictable temporary files (mktemp) in INSTALL_DIR and
# atomically rename so existing working binaries are preserved if anything
# fails.
RO_STAGED="$(mktemp "${INSTALL_DIR}/.RO.tmp.XXXXXXXX")" || err "cannot create a temporary file in ${INSTALL_DIR}"
RORCH_STAGED="$(mktemp "${INSTALL_DIR}/.rorch.tmp.XXXXXXXX")" || err "cannot create a temporary file in ${INSTALL_DIR}"
cp "$RO_SRC" "$RO_STAGED"
chmod 0755 "$RO_STAGED"
cp "$RORCH_SRC" "$RORCH_STAGED"
chmod 0755 "$RORCH_STAGED"

mv -f "$RO_STAGED" "${INSTALL_DIR}/RO"
RO_STAGED=""
mv -f "$RORCH_STAGED" "${INSTALL_DIR}/rorch"
RORCH_STAGED=""

printf '\nROrchestrator %s installed successfully!\n' "$TAG"
printf '  Primary command : RO (case-sensitive uppercase)\n'
printf '  Legacy command  : rorch\n'
printf '  Location        : %s\n\n' "$INSTALL_DIR"

case ":${PATH}:" in
    *":${INSTALL_DIR}:"*)
        printf 'PATH is configured. Run `RO doctor` or `RO` in any project directory to begin.\n'
        ;;
    *)
        printf 'Note: %s is not currently in your PATH.\n' "$INSTALL_DIR"
        printf 'Add it to your shell profile:\n'
        printf '  bash (~/.bashrc) : export PATH="%s:$PATH"\n' "$INSTALL_DIR"
        printf '  zsh  (~/.zshrc)  : export PATH="%s:$PATH"\n' "$INSTALL_DIR"
        printf '  fish             : fish_add_path "%s"\n' "$INSTALL_DIR"
        printf '\nThen restart your terminal and run `RO`.\n'
        ;;
esac
