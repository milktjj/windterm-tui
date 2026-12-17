#!/usr/bin/env bash
# Update packaging/homebrew-tap/Formula/wtui.rb url/version/sha256 for a release.
#
# Usage: packaging/update-formula.sh <version> [repo-url]
#   version   Release version without leading "v" (e.g. 0.1.0) or with "v".
#   repo-url  Optional GitHub repository URL
#             (default: $GITHUB_REPO or https://github.com/milktjj/windterm-tui).
#
# Examples:
#   packaging/update-formula.sh 0.1.0
#   GITHUB_REPO=https://github.com/acme/windterm-tui packaging/update-formula.sh 0.1.0
#   packaging/update-formula.sh 0.2.0 https://github.com/acme/windterm-tui

set -euo pipefail

usage() {
  echo "Usage: $0 <version> [repo-url]" >&2
  exit 2
}

if [[ $# -lt 1 || $# -gt 2 ]]; then
  usage
fi

version="${1#v}"
if [[ -z "${version}" ]]; then
  echo "error: version must not be empty" >&2
  usage
fi

repo_url="${2:-${GITHUB_REPO:-https://github.com/milktjj/windterm-tui}}"
repo_url="${repo_url%/}"
# Strip a trailing .git if a clone URL was supplied.
repo_url="${repo_url%.git}"

if [[ ! "${repo_url}" =~ ^https://github\.com/([^/]+)/([^/]+)$ ]]; then
  echo "error: repo-url must look like https://github.com/OWNER/REPO (got: ${repo_url})" >&2
  exit 1
fi

owner="${BASH_REMATCH[1]}"
repo="${BASH_REMATCH[2]}"

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
formula="${script_dir}/homebrew-tap/Formula/wtui.rb"

if [[ ! -f "${formula}" ]]; then
  echo "error: formula not found at ${formula}" >&2
  exit 1
fi

tarball_url="${repo_url}/archive/refs/tags/v${version}.tar.gz"

tmp_dir="$(mktemp -d)"
cleanup() { rm -rf "${tmp_dir}"; }
trap cleanup EXIT

tarball="${tmp_dir}/wtui-v${version}.tar.gz"

echo "Downloading ${tarball_url} ..."
if ! curl -fsSL --retry 3 -o "${tarball}" "${tarball_url}"; then
  echo "error: failed to download release tarball from ${tarball_url}" >&2
  echo "hint: check that the repository is public and the tag v${version} has been pushed." >&2
  exit 1
fi

if command -v sha256sum >/dev/null 2>&1; then
  sha256="$(sha256sum "${tarball}" | awk '{print $1}')"
elif command -v shasum >/dev/null 2>&1; then
  sha256="$(shasum -a 256 "${tarball}" | awk '{print $1}')"
else
  echo "error: neither sha256sum nor shasum is available" >&2
  exit 1
fi

if [[ ! "${sha256}" =~ ^[0-9a-f]{64}$ ]]; then
  echo "error: could not compute a valid sha256 (got: ${sha256})" >&2
  exit 1
fi

tmp_formula="${formula}.tmp"
GITHUB_OWNER="${owner}" GITHUB_REPO_NAME="${repo}" awk -v ver="${version}" -v hash="${sha256}" '
  BEGIN { owner = ENVIRON["GITHUB_OWNER"]; repo = ENVIRON["GITHUB_REPO_NAME"] }
  /^class Wtui < Formula/ { in_class = 1 }
  in_class && /^  homepage / {
    print "  homepage \"https://github.com/" owner "/" repo "\""
    next
  }
  in_class && /^  url / {
    print "  url \"https://github.com/" owner "/" repo "/archive/refs/tags/v" ver ".tar.gz\""
    next
  }
  in_class && /^  sha256 / {
    print "  sha256 \"" hash "\""
    next
  }
  in_class && /^  head / {
    print "  head \"https://github.com/" owner "/" repo ".git\", branch: \"master\""
    next
  }
  { print }
' "${formula}" > "${tmp_formula}"

if ! grep -q "sha256 \"${sha256}\"" "${tmp_formula}"; then
  echo "error: failed to update formula (sha256 line not replaced)" >&2
  rm -f "${tmp_formula}"
  exit 1
fi

mv "${tmp_formula}" "${formula}"

echo "Updated ${formula}"
echo "  version: ${version}"
echo "  url:     ${tarball_url}"
echo "  sha256:  ${sha256}"
