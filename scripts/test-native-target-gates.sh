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
reason=native-object-subset
case $out in
  */answer-sample) printf '#!/bin/sh\nexit %s\n' "$RESULT" > "$out"; chmod +x "$out" ;;
  */answer-aarch64) reason=native-aarch64-linux-exit-subset; printf '\177ELF\002%011d\002\000\267\000' 0 > "$out" ;;
  */answer-armv7) reason=native-armv7-linux-exit-subset; printf '\177ELF\001%011d\002\000\050\000' 0 > "$out" ;;
  */answer.o) printf '\177ELF\002%011d\001\000\076\000' 0 > "$out" ;;
  *) echo fixture > "$out" ;;
esac
printf '{"success":true,"owned":true,"external_invocations":[],"eval_exit_code":42,"reason_code":"%s"}\n' "$reason"
SH
cat > "$tmp/uname" <<'SH'
#!/bin/sh
case $GATE:$1 in
  answer-sample:-s) echo Darwin ;; answer-sample:-m) echo arm64 ;;
  *:-s) echo Linux ;; *:-m) echo x86_64 ;;
esac
SH
cat > "$tmp/cc" <<'SH'
#!/bin/bash
out=${!#}
case $out in */harness|*/global-harness) code=42 ;; *) code=0 ;; esac
printf '#!/bin/sh\nexit %s\n' "$code" > "$out"
chmod +x "$out"
SH
cat > "$tmp/nm" <<'SH'
#!/bin/sh
case $RESULT in
  corrupt) echo 'invalid object' >&2; exit 1 ;;
  weak) echo '                 w missing' ;;
  strong) echo '                 U missing' ;;
  clean) test "$1" = -u || echo '0000000000000000 T defined' ;;
esac
SH
cat > "$tmp/docker" <<'SH'
#!/bin/bash
case ${!#} in
  info) exit 0 ;;
  'exit 42') exit "${PROBE:-42}" ;;
  /work/answer-aarch64) exit "${ARM64:-42}" ;;
  /work/answer-armv7) exit "$RESULT" ;;
  *) exit 125 ;;
esac
SH
chmod +x "$tmp"/{in,uname,cc,nm,docker}

check() {
  local output status=0
  output=$(PATH="$tmp" IN_BIN="$tmp/in" GATE="$1" RESULT="$2" bash "$tmp/scripts/check-native-$1.sh" 2>&1) || status=$?
  if [[ $status != "$3" || $output != *"$4"* ]]; then
    printf '%s (%s): expected status %s and %s, got %s: %s\n' "$1" "$2" "$3" "$4" "$status" "$output" >&2
    exit 1
  fi
}

check answer-sample 7 1 'binary=7'
check answer-sample 42 0 'binary exited 42'
check linkable-objects corrupt 1 'invalid object'
check linkable-objects weak 1 'w missing'
check linkable-objects strong 1 'U missing'
check linkable-objects clean 0 'object checks passed'
ARM64=7 check arm-linux-executables 42 1 'linux/arm64 exit mismatch: 7'
check arm-linux-executables 7 1 'linux/arm/v7 exit mismatch: 7'
PROBE=0 check arm-linux-executables 42 1 'probe'
PROBE=125 check arm-linux-executables 42 1 'probe exit mismatch: 125'
check arm-linux-executables 42 0 'executable checks passed'
rm "$tmp/docker"
check arm-linux-executables 42 0 'qemu-aarch64 and Docker unavailable'
check arm-linux-executables 42 0 'qemu-arm and Docker unavailable'
cat > "$tmp/qemu-arm" <<'SH'
#!/bin/sh
exit "$RESULT"
SH
chmod +x "$tmp/qemu-arm"
check arm-linux-executables 7 1 'qemu-arm exit mismatch: 7'
ln -s "$tmp/qemu-arm" "$tmp/qemu-aarch64"
check arm-linux-executables 7 1 'qemu-aarch64 exit mismatch: 7'
check arm-linux-executables 42 0 'executable checks passed'
