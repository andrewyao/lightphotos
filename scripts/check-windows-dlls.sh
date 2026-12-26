#!/usr/bin/env bash
# SPDX-License-Identifier: MIT OR Apache-2.0

# Fail if a Windows program needs a DLL that is not part of Windows, which
# the download would have to include. release.yml runs it on the Windows build.
#
#   rustup component add llvm-tools
#   ./scripts/check-windows-dlls.sh <program.exe>...
#
# It reads the DLLs Windows loads before the program starts. It cannot see one
# the program opens later by name, such as vulkan-1.dll.

set -euo pipefail

# DLLs that every Windows 10 and later has. To add one, check that Windows
# itself installs it. A runner's System32 also holds files from other software.
WINDOWS_DLLS=" advapi32 bcrypt bcryptprimitives combase dwmapi gdi32 imm32
  kernel32 ntdll ole32 oleaut32 opengl32 setupapi shell32 shlwapi user32
  uxtheme ws2_32 "

if [[ $# -eq 0 ]]; then
  echo "usage: $0 <program.exe>..." >&2
  exit 2
fi

host="$(rustc -vV | sed -n 's/^host: //p' | tr -d '\r')"
readobj="$(rustc --print sysroot | tr -d '\r')/lib/rustlib/$host/bin/llvm-readobj"

status=0
for program in "$@"; do
  dlls="$("$readobj" --coff-imports "$program" \
    | tr -d '\r' | sed -nE 's/^  Name: (.+)$/\1/p' | tr '[:upper:]' '[:lower:]' | sort -u)"
  if [[ -z "$dlls" ]]; then
    echo "error: $program: found no DLLs to check" >&2
    status=1
    continue
  fi

  bad=()
  while read -r dll; do
    case "$dll" in
      api-ms-win-*.dll) ;;
      *) [[ "$dll" == *.dll && "$WINDOWS_DLLS" =~ [[:space:]]"${dll%.dll}"[[:space:]] ]] || bad+=("$dll") ;;
    esac
  done <<<"$dlls"

  if [[ ${#bad[@]} -gt 0 ]]; then
    echo "error: $program needs a DLL that is not on the list of Windows DLLs: ${bad[*]}" >&2
    status=1
  else
    echo "$program needs only Windows DLLs: $(tr '\n' ' ' <<<"$dlls")"
  fi
done
exit "$status"
