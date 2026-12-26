#!/usr/bin/env bash
# SPDX-License-Identifier: MIT OR Apache-2.0

# Fail if a Linux program needs a newer glibc than the oldest system the
# downloads support. release.yml runs it on every Linux build.
#
#   ./scripts/check-glibc.sh <program>...
#
# Needs readelf (binutils), which reads x86-64 and arm64 files on either.

set -euo pipefail

# Ubuntu 24.04 and Fedora 40 have 2.39. Debian 13 has 2.41.
MAX_GLIBC=2.39

if [[ $# -eq 0 ]]; then
  echo "usage: $0 <program>..." >&2
  exit 2
fi

status=0
for program in "$@"; do
  # A weak version is optional: Rust's std looks for some newer functions this
  # way and falls back, and the loader starts the program without them.
  versions="$(LC_ALL=C readelf --version-info --wide "$program" \
    | sed -nE 's/.*Name: GLIBC_([^ ]+) +Flags: none .*/\1/p' | sort -Vu)"
  if [[ -z "$versions" ]]; then
    echo "error: $program: found no glibc versions to check" >&2
    status=1
    continue
  fi

  # A name that is not a number, such as GLIBC_PRIVATE, has no place in the
  # order, so it fails too.
  too_new=()
  while read -r version; do
    if [[ ! "$version" =~ ^[0-9.]+$ ]] \
      || [[ "$(printf '%s\n' "$version" "$MAX_GLIBC" | sort -V | tail -1)" != "$MAX_GLIBC" ]]; then
      too_new+=("GLIBC_$version")
    fi
  done <<<"$versions"

  if [[ ${#too_new[@]} -gt 0 ]]; then
    echo "error: $program needs ${too_new[*]}, but the limit is GLIBC_$MAX_GLIBC:" >&2
    for version in "${too_new[@]}"; do
      LC_ALL=C readelf --dyn-syms --wide "$program" | grep -F "@$version " >&2 || true
    done
    status=1
  else
    echo "$program needs GLIBC_$(tail -1 <<<"$versions") (limit GLIBC_$MAX_GLIBC)"
  fi
done
exit "$status"
