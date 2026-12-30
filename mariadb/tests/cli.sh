#!/usr/bin/env bash
# sift_cli, the indexes without a server: every command. With OTHER_BUILD=<dir>, also that both builds print the same and read each other's files.
#   SIFT_BUILD=<dir> mariadb/tests/cli.sh        exit status 1 if any check fails
set -uo pipefail
. "$(dirname "$0")/lib.sh"
NAME=cli
CLI=${SIFT_BUILD:?the build output}/sift_cli
TMP=$(mktemp -d "${TMPDIR:-/tmp}/sift-mdb-cli.XXXXXX")
trap 'rm -rf "$TMP"' EXIT
export SIFT_TMP=$TMP
python3 -I "$HERE/tools/corpus.py" docs 2000 >"$TMP/docs"
python3 -I "$HERE/tools/corpus.py" queries 140 | nl -ba -w1 >"$TMP/queries"
printf '2001\tI\t7\tnew\\ttabbed\\nlines\n2002\tD\t8\t\n2003\tI\t9000\tanother new row\n' >"$TMP/events"
all() {   # binary directory: what every command prints
  local c=("$1" "$2")
  "${c[@]}" create a $'dpp=32\nk1=1.4'; "${c[@]}" create a 2>&1 | sed 's/^[a-z_]*: //'
  "${c[@]}" load a "$TMP/docs"; "${c[@]}" stats a
  "${c[@]}" feed a "$TMP/events"; "${c[@]}" stats a
  "${c[@]}" topk a 5 'new OR lines'; "${c[@]}" count a new; "${c[@]}" matches a 'another OR tabbed'
  "${c[@]}" tokens a 'The Quick, brown'; "${c[@]}" run a "$TMP/queries" 10
  "${c[@]}" merge a full; "${c[@]}" stats a; "${c[@]}" run a "$TMP/queries" 10
}
mkdir "$TMP/this"
all "$CLI" "$TMP/this" >"$TMP/out.this"
check "load and feed" "fed 2000 rows, up to 2000 fed 3 rows, up to 2003" "$(grep '^fed' "$TMP/out.this" | xargs)"
check "documents after updates and a merge" "segments 1 docs 2000 dead 0 live 2000 drained 2003" "$(grep '^segments' "$TMP/out.this" | tail -1 | sed 's/ bytes.*//')"
check "an index that exists" 1 "$(grep -c 'index "a" already exists' "$TMP/out.this")"
check "queries of the corpus" 280 "$(grep -cE '^[0-9]+	([0-9]+|error)	' "$TMP/out.this")"
check_match "time" '^queries [0-9]+  topk median [0-9.]+ us' "$("$CLI" "$TMP/this" time a "$TMP/queries" 10)"
check "a wrong command" 2 "$("$CLI" "$TMP/this" nothing a 2>/dev/null; echo $?)"
check "no index" 1 "$("$CLI" "$TMP/this" count none x 2>/dev/null; echo $?)"
if [[ -x ${OTHER_BUILD:-}/sift_cli ]]; then
  mkdir "$TMP/other"
  all "$OTHER_BUILD/sift_cli" "$TMP/other" >"$TMP/out.other"
  check "both builds print the same" "" "$(diff "$TMP/out.other" "$TMP/out.this" | head -4)"
  check "and write the same files" "" "$(diff -rq "$TMP/other" "$TMP/this")"
  check "the other build reads these files" "$("$CLI" "$TMP/other" run a "$TMP/queries" 10 | md5sum)" "$("$OTHER_BUILD/sift_cli" "$TMP/this" run a "$TMP/queries" 10 | md5sum)"
fi
finish
