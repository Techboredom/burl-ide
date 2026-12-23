#!/usr/bin/env bash
# Extracts structured release notes for a given git tag (e.g. v1.6.8).
#
# Resolution order:
#   1. Matching section in CHANGELOG.md (e.g. `## [1.6.8]` or `## [v1.6.8]`)
#   2. Annotated git tag message (`git tag -l --format='%(contents)' <tag>`)
#   3. Fallback commit log since the previous `v*` tag
#
# Usage:
#   scripts/extract-release-notes.sh <tag> [--no-commits] [--changelog PATH]

set -euo pipefail

if [ "$#" -lt 1 ]; then
  echo "Usage: $0 <tag> [--no-commits] [--changelog PATH]" >&2
  exit 1
fi

TAG="$1"
shift

INCLUDE_COMMITS="true"
CHANGELOG_PATH="CHANGELOG.md"

while [ "$#" -gt 0 ]; do
  case "$1" in
    --no-commits)
      INCLUDE_COMMITS="false"
      shift
      ;;
    --changelog)
      CHANGELOG_PATH="${2:-CHANGELOG.md}"
      shift 2
      ;;
    *)
      echo "Unknown option: $1" >&2
      exit 1
      ;;
  esac
done

VERSION="${TAG#v}"

extract_changelog_section() {
  local file="$1"
  local ver="$2"
  [ -f "$file" ] || return 0
  awk -v ver="$ver" '
    BEGIN {
      in_sec = 0
      ver_re = ver
      gsub(/[][^$.*+?(){}|\\]/, "\\\\&", ver_re)
    }
    /^##[[:space:]]+/ {
      if (in_sec) {
        exit
      }
      heading = $0
      sub(/^##[[:space:]]+/, "", heading)
      # Match `1.6.8`, `v1.6.8`, `[1.6.8]`, `[v1.6.8]` followed by end-of-line, space, or `-`
      if (heading ~ "^\\[?v?" ver_re "\\]?([[:space:]]|$|-)") {
        in_sec = 1
        next
      }
    }
    in_sec { print }
  ' "$file" | sed -e '/./,$!d' -e :a -e '/^\n*$/{$d;N;ba' -e '}'
}

CHANGELOG_NOTES="$(extract_changelog_section "$CHANGELOG_PATH" "$VERSION" || true)"

TAG_NOTES=""
if git rev-parse -q --verify "refs/tags/${TAG}" >/dev/null 2>&1; then
  RAW_TAG_CONTENTS="$(git tag -l --format='%(contents)' "$TAG" 2>/dev/null || true)"
  TAG_NOTES="$(printf '%s\n' "$RAW_TAG_CONTENTS" | sed -e '/./,$!d' -e :a -e '/^\n*$/{$d;N;ba' -e '}')"
fi

PREV_TAG=""
if git rev-parse --git-dir >/dev/null 2>&1; then
  PREV_TAG="$(git tag --list 'v*' --sort=-version:refname | awk -v tag="$TAG" 'found { print; exit } $0 == tag { found = 1 }' || true)"
  if [ -z "$PREV_TAG" ] && ! git rev-parse -q --verify "refs/tags/${TAG}" >/dev/null 2>&1; then
    PREV_TAG="$(git tag --list 'v*' --sort=-version:refname | head -n 1 || true)"
  fi
fi

COMMITS=""
if [ "$INCLUDE_COMMITS" = "true" ] && git rev-parse --git-dir >/dev/null 2>&1; then
  TARGET_REF="HEAD"
  if git rev-parse -q --verify "refs/tags/${TAG}" >/dev/null 2>&1; then
    TARGET_REF="$TAG"
  fi
  if [ -n "$PREV_TAG" ]; then
    COMMITS="$(git log --no-merges --pretty=format:'- %s (%h)' "${PREV_TAG}..${TARGET_REF}" 2>/dev/null || true)"
  else
    COMMITS="$(git log -n 20 --no-merges --pretty=format:'- %s (%h)' "${TARGET_REF}" 2>/dev/null || true)"
  fi
fi

if [ -n "$CHANGELOG_NOTES" ]; then
  printf '## Release Notes\n\n%s\n' "$CHANGELOG_NOTES"
  if [ -n "$COMMITS" ]; then
    if [ -n "$PREV_TAG" ]; then
      printf '\n<details>\n<summary>Commits since %s</summary>\n\n%s\n\n</details>\n' "$PREV_TAG" "$COMMITS"
    else
      printf '\n<details>\n<summary>Commits</summary>\n\n%s\n\n</details>\n' "$COMMITS"
    fi
  fi
elif [ -n "$TAG_NOTES" ]; then
  printf '## Release Notes\n\n%s\n' "$TAG_NOTES"
  if [ -n "$COMMITS" ]; then
    printf '\n### Commits\n\n%s\n' "$COMMITS"
  fi
elif [ -n "$COMMITS" ]; then
  printf '## Changes\n\n%s\n' "$COMMITS"
fi
