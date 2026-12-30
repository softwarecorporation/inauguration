#!/bin/sh
set -eu
IN=${1:?absolute path to matching compiler binary}
cd "${2:?path to clean source checkout}"
case $(git rev-parse HEAD) in
    3c200b3671ce727b9c365713be7e452333d0734e|cdf35d731dcfb04e9f1ab67f9e951e5d99f4e194) ;;
    *) echo 'Expected the depth-fixed #829 base or verified round-four head' >&2; exit 2 ;;
esac
git diff --quiet HEAD -- in-cli/src
export IN_COMPILE_CACHE=0
exec "$IN" build --path in-cli/src/main.rs --module-id InCli --verbose
