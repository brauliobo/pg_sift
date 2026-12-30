#!/usr/bin/env bash
# Every C function an extension script names is a symbol the library exports, with its pg_finfo record: a missing one fails only when CREATE EXTENSION, an update or a call reaches it.
# Retired versions count too: their scripts run on the way to the current one, and pg_upgrade restores the names. Runs after the link, in `pgtest.sh install`.
#   scripts/check/sql-symbols.sh LIB [SQL_DIR]   pg_sift_test scripts are checked for a test build only (SIFT_TESTING); prints `not exported: SYMBOL`, exit 1 if any
#   scripts/check/sql-symbols.sh --selftest
set -euo pipefail
export LC_ALL=C

exported() {
	local names=(-D --defined-only)
	[[ $(uname) != Darwin ]] || names=(-gU)
	nm "${names[@]}" "$1" | awk -v mac="$(uname)" 'NF >= 3 { sub(/@.*/, "", $3); if (mac == "Darwin") sub(/^_/, "", $3); print $3 }' | sort -u
}

named() {
	local skip=pg_sift_test--*.sql
	[[ -z ${SIFT_TESTING:-} ]] || skip=
	find "$1" -name '*.sql' ! -name "$skip" -exec cat {} + | tr '\n' ' ' |
		grep -oE "'MODULE_PATHNAME'[[:space:]]*,[[:space:]]*'[A-Za-z0-9_]+'" | sed -E "s/.*'([A-Za-z0-9_]+)'$/\1/" | sort -u
}

check() {
	local names; names=$(named "$2")
	[[ -n $names ]] || { echo "sql-symbols: no C function in $2" >&2; return 2; }
	comm -23 <(sed 'p; s/^/pg_finfo_/' <<<"$names" | sort -u) <(exported "$1")
}

selftest() {
	local t; t=$(mktemp -d); trap "rm -rf '$t'" EXIT
	mkdir "$t/sql"
	printf 'int f_one(void) { return 1; }\nint pg_finfo_f_one(void) { return 1; }\nint f_two(void) { return 1; }\n' >"$t/l.c"
	${CC:-cc} -shared -fPIC -o "$t/l.so" "$t/l.c"
	echo "CREATE FUNCTION one() RETURNS int AS 'MODULE_PATHNAME', 'f_one' LANGUAGE C;" >"$t/sql/a.sql"
	[[ -z $(check "$t/l.so" "$t/sql") ]] || { echo 'sql-symbols selftest: a complete library was refused'; return 1; }
	printf "CREATE FUNCTION two() RETURNS int AS 'MODULE_PATHNAME',\n 'f_two' LANGUAGE C;\n" >"$t/sql/b.sql"
	[[ $(check "$t/l.so" "$t/sql") == pg_finfo_f_two ]] || { echo 'sql-symbols selftest: a function without its pg_finfo record was accepted'; return 1; }
	echo "CREATE FUNCTION t() RETURNS int AS 'MODULE_PATHNAME', 'f_test' LANGUAGE C;" >"$t/sql/pg_sift_test--1.0.sql"
	[[ $(SIFT_TESTING= check "$t/l.so" "$t/sql" | xargs) == pg_finfo_f_two ]] || { echo 'sql-symbols selftest: a release library was checked for the test functions'; return 1; }
	[[ $(SIFT_TESTING=1 check "$t/l.so" "$t/sql" | xargs) == 'f_test pg_finfo_f_test pg_finfo_f_two' ]] || { echo 'sql-symbols selftest: a missing test function was accepted'; return 1; }
	echo 'sql-symbols selftest: ok'
}

[[ ${1:-} != --selftest ]] || { selftest; exit; }
lib=${1:?usage: sql-symbols.sh LIB [SQL_DIR]}
missing=$(check "$lib" "${2:-$(cd "$(dirname "$0")/../.." && pwd)/sql}")
[[ -z $missing ]] || { sed 's/^/not exported: /' <<<"$missing"; exit 1; }
echo "sql-symbols: $(basename "$lib"): every C function of the extension scripts is exported"
