#!/usr/bin/env bash
# COPY ... TO PROGRAM writes its rows into the stdin of the program: a program that exits without reading them (rm, mkdir, true) closes the pipe under the server, whose write or
# close then fails with "Broken pipe" on some runs (about one in sixteen for one row, every run for many). A test's program reads its input first: 'cat >/dev/null && ...', in the
# literal or in the psql variable (\set NAME 'cat >/dev/null && ...') that TO PROGRAM :'NAME' names.
#   scripts/check/copy-program.sh [--selftest]
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
set -uo pipefail
cd "$(dirname "$0")/../.." || exit 1

FIX="<- the program must read its input first ('cat >/dev/null && ...'): one that exits without reading it breaks the pipe under the server"
check() { # DIR: the lines of the tests whose COPY TO PROGRAM runs a program that does not read its input
	local f name kinds=(--include='*.sql' --include='*.spec' --include='*.sh' --include='*.bash' --include='*.pl' --exclude-dir=expected)
	(cd "$1" && grep -rniE "${kinds[@]}" "to program '" test) | grep -viE "to program 'cat >/dev/null" | while IFS= read -r l; do echo "$l $FIX"; done
	(cd "$1" && grep -rioE "${kinds[@]}" "to program :'[A-Za-z_][A-Za-z0-9_]*'" test) | sed -E "s/:[^:]*:'([^']*)'$/ \1/" | LC_ALL=C sort -u | while read -r f name; do
		grep -qE "^\\\\set $name 'cat >/dev/null" "$1/$f" || echo "$f: TO PROGRAM :'$name' $FIX"
	done
}
if [[ ${1:-} == --selftest ]]; then
	d=$(mktemp -d "${TMPDIR:-/tmp}/check-copy-program.XXXXXX") && trap 'rm -rf "$d"' EXIT
	mkdir -p "$d/test/sql" "$d/test/t/lib" "$d/test/expected"
	printf "COPY (SELECT 1) TO PROGRAM 'rm -rf /x && mkdir -p /x';\n" >"$d/test/t/lib/a.bash"
	printf "\\\\set mk 'rm -rf ' :dir\nCOPY (SELECT 1) TO PROGRAM :'mk';\n" >"$d/test/sql/b.sql"
	printf "\\\\set mk 'cat >/dev/null && mkdir -p ' :dir\nCOPY (SELECT 1) TO PROGRAM :'mk';\ncopy (select 1) to program 'cat >/dev/null; true';\n" >"$d/test/sql/c.sql"
	printf "COPY (SELECT 1) TO PROGRAM 'true';\n" >"$d/test/expected/c.out"
	got=$(check "$d")
	grep -q '^test/t/lib/a.bash:1:' <<<"$got" || { echo "selftest: a literal program that does not read its input was not refused: $got"; exit 1; }
	grep -q "^test/sql/b.sql: TO PROGRAM :'mk'" <<<"$got" || { echo "selftest: a psql variable program that does not read its input was not refused: $got"; exit 1; }
	! grep -qE '^test/(sql/c.sql|expected)' <<<"$got" || { echo "selftest: a program that reads its input, or an expected file, was refused: $got"; exit 1; }
	echo "check-copy-program: selftest ok"
	exit 0
fi
out=$(check .)
[[ -z $out ]] || { echo "$out"; exit 1; }
echo "copy-program: every COPY TO PROGRAM of the tests reads its input"
