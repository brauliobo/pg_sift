#!/usr/bin/env bash
# The unit tests of test/unit include the sources they cover and call their internal API, and only the sanitizer job of CI (ci-san.yml) built them: a change of src/ that broke a
# caller there passed every local check and failed after the push. Compiles every test and benchmark (make -C test/unit compile, 4 at a time) where the server's headers are
# installed, as scripts/check/pg-includes.sh does; the lint job of CI has none and the unit job compiles them there.
set -euo pipefail
command -v "${PG_CONFIG:-pg_config}" >/dev/null || { echo "no PostgreSQL headers: test/unit not compiled"; exit 0; }
out=$(mktemp -d)
trap 'rm -rf "$out"' EXIT
make -s -C "$(dirname "$0")/../../test/unit" -j4 OUT="$out" compile
echo "every test and benchmark of test/unit compiles"
