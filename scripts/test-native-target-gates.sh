#!/usr/bin/env bash
set -euo pipefail

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
mkdir "$tmp/scripts"
cp "$(dirname "$0")"/check-native-{arm-linux-executables,answer-sample,linkable-objects}.sh "$tmp/scripts/"
# Hide any installed emulators, Docker and compiler.
for tool in bash cat chmod dirname env mkdir mktemp python3 rm; do
  ln -s "$(command -v "$tool")" "$tmp/$tool"
done

cat > "$tmp/in" <<'SH'
#!/bin/bash
set -eu
while [[ $1 != --out ]]; do shift; done
out=$2
reason=answer-sample
case $out in
  */answer-sample) printf '#!/bin/sh\nexit %s\n' "$RESULT" > "$out"; chmod +x "$out" ;;
  */answer-aarch64) reason=native-aarch64-linux-exit-subset; printf '\177ELF\002%011d\002\000\267\000' 0 > "$out" ;;
  */answer-armv7) reason=native-armv7-linux-exit-subset; printf '\177ELF\001%011d\002\000\050\000' 0 > "$out" ;;
  */x86_64.o) echo 'reached fake compiler' >&2; exit 99 ;;
  *) exit 1 ;;
esac
printf '{"success":true,"owned":true,"external_invocations":[],"eval_exit_code":42,"reason_code":"%s"}\n' "$reason"
SH
cat > "$tmp/uname" <<'SH'
#!/bin/sh
case $1 in
  -s) echo "${FAKE_OS:-Darwin}" ;;
  -m) echo "${FAKE_ARCH:-arm64}" ;;
esac
SH
printf '{"success":true}\n' > "$tmp/lends.json"
: > "$tmp/lends.o"
cat > "$tmp/nm" <<'SH'
#!/bin/sh
test "$1" = -u && test -f "$2" || exit 2
case $RESULT in
  corrupt) echo 'invalid object' >&2; exit 1 ;;
  weak) echo '                 w missing' ;;
  strong) echo '                 U missing' ;;
  clean) exit 0 ;;
  *) exit 2 ;;
esac
SH
cat > "$tmp/docker" <<'SH'
#!/bin/bash
case ${!#} in
  info) exit 0 ;;
  'exit 42')
    if [[ $4 == linux/arm64 ]]; then exit "${PROBE64:-42}"; fi
    exit "${PROBE7:-42}" ;;
  /work/answer-aarch64) exit "${ARM64:-42}" ;;
  /work/answer-armv7) exit "$RESULT" ;;
  *) exit 125 ;;
esac
SH
chmod +x "$tmp"/{in,uname,nm,docker}

check() {
  local output status=0
  local run=(bash "$tmp/scripts/check-native-$1.sh")
  if [[ $1 == lends ]]; then
    run=(python3 "$(dirname "$0")/check-native-lends.py" "$tmp/lends.json" "$tmp/lends.o")
  fi
  output=$(PATH="$tmp" IN_BIN="$tmp/in" RESULT="$2" "${run[@]}" 2>&1) || status=$?
  if [[ $output == *skipped* && $output == *'checks passed'* ]]; then
    echo "unexpected pass after skip: $output" >&2
    exit 1
  fi
  if [[ $status != "$3" || $output != *"$4"* || $output != *"${5:-}"* ]]; then
    printf '%s (%s): expected status %s and %s, got %s: %s\n' "$1" "$2" "$3" "$4" "$status" "$output" >&2
    exit 1
  fi
}

check answer-sample 7 1 'binary=7'
check answer-sample 42 0 'binary exited 42'
check lends corrupt 1 'invalid object'
check lends weak 1 'w missing'
check lends strong 1 'U missing'
check lends clean 0 ''
unset IN_REQUIRE_ARM_LINUX_RUNTIME PROBE64 PROBE7 ARM64
ARM64=7 check arm-linux-executables 42 1 'linux/arm64 exit mismatch: 7'
check arm-linux-executables 7 1 'linux/arm/v7 exit mismatch: 7'
PROBE64=126 ARM64=7 check arm-linux-executables 42 0 'linux/arm64 skipped (Docker probe status 126)' 'linux/arm/v7 ran'
PROBE7=125 check arm-linux-executables 7 0 'linux/arm/v7 skipped (Docker probe status 125)' 'linux/arm64 ran'
PROBE64=0 check arm-linux-executables 7 1 'linux/arm/v7 exit mismatch: 7'
IN_REQUIRE_ARM_LINUX_RUNTIME=1 PROBE7=126 check arm-linux-executables 42 1 'linux/arm/v7 skipped' 'required'
IN_REQUIRE_ARM_LINUX_RUNTIME=1 check arm-linux-executables 42 0 'executable checks passed'
check arm-linux-executables 42 0 'executable checks passed'
rm "$tmp/docker"
check arm-linux-executables 42 0 'linux/arm64 skipped' 'linux/arm/v7 skipped'
IN_REQUIRE_ARM_LINUX_RUNTIME=1 check arm-linux-executables 42 1 'required'
cat > "$tmp/qemu-arm" <<'SH'
#!/bin/sh
exit "$RESULT"
SH
chmod +x "$tmp/qemu-arm"
check arm-linux-executables 7 1 'qemu-arm exit mismatch: 7'
ln -s "$tmp/qemu-arm" "$tmp/qemu-aarch64"
check arm-linux-executables 7 1 'qemu-aarch64 exit mismatch: 7'
check arm-linux-executables 42 0 'executable checks passed'

FAKE_OS=Darwin FAKE_ARCH=x86_64 check linkable-objects skip 0 'requires Linux x86_64'
FAKE_OS=Linux FAKE_ARCH=aarch64 check linkable-objects skip 0 'requires Linux x86_64'
for tool in cc clang ld.lld; do
  ln -s "$tmp/qemu-arm" "$tmp/$tool"
done
for tool in cc clang ld.lld qemu-aarch64; do
  rm "$tmp/$tool"
  FAKE_OS=Linux FAKE_ARCH=x86_64 check linkable-objects "$tool" 1 "Missing required native probe tool: $tool"
  ln -s "$tmp/qemu-arm" "$tmp/$tool"
done
FAKE_OS=Linux FAKE_ARCH=x86_64 check linkable-objects ready 99 'reached fake compiler'
