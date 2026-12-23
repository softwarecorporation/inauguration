#!/usr/bin/env bash
# Run on an ephemeral GitHub Ubuntu runner with a pre-authorized Android SDK.
set -euo pipefail
image='system-images;android-35;default;x86_64'
export PATH="$ANDROID_HOME/cmdline-tools/latest/bin:$ANDROID_HOME/platform-tools:$ANDROID_HOME/emulator:$PATH"
# The stable emulator and default image use the same license as platform 35.
# Never answer an SDK license prompt, even if the terms change.
sdkmanager --install emulator "$image" </dev/null
test -x "$ANDROID_HOME/emulator/emulator"
test -f "$ANDROID_HOME/system-images/android-35/default/x86_64/system.img"
sudo setfacl -m "u:$USER:rw" /dev/kvm
export ANDROID_AVD_HOME="$RUNNER_TEMP/avd"
mkdir -p "$ANDROID_AVD_HOME"
avdmanager create avd --name painter --package "$image" --device pixel --path "$ANDROID_AVD_HOME/painter.avd"
emulator -list-avds | grep -Fx painter
emulator -avd painter -port 5554 -accel on -no-window -no-audio -no-boot-anim -no-snapshot -gpu off &
pid=$!
trap 'kill "$pid" 2>/dev/null || true' EXIT
export ANDROID_SERIAL=emulator-5554
for ((i=0; i<180; i++)); do
    kill -0 "$pid"
    if [[ $(adb shell getprop sys.boot_completed 2>/dev/null) == 1 ]]; then break; fi
    sleep 2
done
[[ $(adb shell getprop sys.boot_completed) == 1 ]]
[[ $(adb shell getprop ro.build.version.sdk) == 35 ]]
[[ $(adb shell getprop ro.product.cpu.abi) == x86_64 ]]
probe=/data/local/tmp/inuit-painter
adb push in-cli/target/paint-android "$probe"
adb shell chmod 755 "$probe"
adb shell "$probe"
echo 'All six painter comparisons passed'
rc=0
adb shell "$probe --negative" || rc=$?
if [[ $rc != 14 ]]; then
    echo "Expected a border mismatch (14) after flipping a pixel bit, got $rc" >&2
    exit 1
fi
echo 'The painter detected the damaged pixel'
