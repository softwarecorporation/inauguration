#!/bin/sh
set -eu
IN=${1:?absolute path to probe binary}
cd "${2:?path to clean source checkout}"
test "$(git rev-parse HEAD)" = 0762508e998f51f9b9bd9bfbb843dc55d739d1d8
exec "$IN" build --path in-cli/src/main.rs --module-id InCli --verbose
