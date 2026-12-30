#!/usr/bin/env bash
# A sift.test_* setting is defined only in the testing flavour (needs no PostgreSQL and no build): a Define*Variable("sift.test_..") of src/ outside #ifdef SIFT_TESTING
# puts a setting that only tests use in the library users get. The settings in scripts/check/test-settings-shipped.allow are the exceptions, each with its reason.
#
#   scripts/check/test-settings.sh
#   scripts/check/test-settings.sh --selftest
#   scripts/check/test-settings.sh --testing     the settings src/ defines only under SIFT_TESTING, one name for each line (scripts/check/testing-regress.sh)
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
set -euo pipefail
cd "$(dirname "$0")/../.."

# defs FILE...: "testing|release NAME FILE:LINE" for each sift.* setting defined; a conditional is a testing one from `#ifdef SIFT_TESTING` or `#if defined(SIFT_TESTING)` to its
# #else, and from the #else of `#ifndef SIFT_TESTING`. In Rust it is a row of pg_settings! in the item or block after `#[cfg(feature = "testing")]`, or in a src/test/ module.
defs() {
	awk '
		FNR == 1 { d = 0; depth = 0; from = -1; next_is = 0; rust = FILENAME ~ /\.rs$/; module = FILENAME ~ /\/src\/test\// }
		rust {
			if ($0 ~ /^[ \t]*#\[/) { if ($0 ~ /cfg\(.*feature = "testing"/ && $0 !~ /not\(feature = "testing"/) next_is = 1; next }
			code = $0; gsub(/"([^"\\]|\\.)*"/, "", code); sub(/\/\/.*/, "", code); opened = gsub(/\{/, "", code) - gsub(/\}/, "", code)
			row = match($0, /^[ \t]*(Bool|Int|Real|Text|Choice)\(c"sift\.[a-z0-9_]+"/)
			if (row) { name = substr($0, RSTART, RLENGTH); sub(/.*\(c"/, "", name); sub(/"$/, "", name)
				print (module || next_is || from >= 0 ? "testing" : "release"), name, FILENAME ":" FNR }
			if (next_is && opened > 0 && from < 0) from = depth
			if (row || opened > 0 || code ~ /[;,}][ \t]*$/) next_is = 0
			depth += opened; if (from >= 0 && depth <= from) from = -1
			next
		}
		/^[ \t]*#[ \t]*(ifdef|ifndef|if)[ \t]/ {
			d++; neg[d] = ($0 ~ /ifndef[ \t]+SIFT_TESTING/); on[d] = ($0 ~ /ifdef[ \t]+SIFT_TESTING/ || $0 ~ /if[ \t]+defined[ \t]*\(SIFT_TESTING\)/); next
		}
		/^[ \t]*#[ \t]*(else|elif)/ { on[d] = neg[d] && $0 ~ /else/; neg[d] = 0; next }
		/^[ \t]*#[ \t]*endif/ { d--; next }
		match($0, /Define[A-Za-z]*Variable\("sift\.[a-z0-9_]+"/) {
			t = 0; for (i = 1; i <= d; i++) t += on[i]
			name = substr($0, RSTART, RLENGTH); sub(/.*\("/, "", name); sub(/"$/, "", name)
			print (t ? "testing" : "release"), name, FILENAME ":" FNR
		}
		match($0, /^[ \t]*\{[ \t]*"sift\.test_[a-z0-9_]+"/) {
			t = 0; for (i = 1; i <= d; i++) t += on[i]
			name = substr($0, RSTART, RLENGTH); sub(/^[ \t]*\{[ \t]*"/, "", name); sub(/"$/, "", name)
			print (t ? "testing" : "release"), name, FILENAME ":" FNR
		}' "$@"
}

# the files that define settings
sources() { git ls-files 'postgres/*.c'; git grep -lE 'pg_settings! *\{' -- 'rust/*.rs'; }

# outside ALLOW FILE...: file:line name of each sift.test_ setting defined where SIFT_TESTING is not defined, but those of ALLOW
outside() {
	local allow=$1; shift
	defs "$@" | awk -v allow="$allow" 'BEGIN { n = split(allow, a, " "); for (i = 1; i <= n; i++) ok[a[i]] = 1 }
		$1 == "release" && $2 ~ /^sift\.test_/ && !($2 in ok) { print $3 " " $2 }'
}

# testing FILE...: the settings defined only in the testing flavour, whatever their names
testing() { defs "$@" | awk '{ seen[$2] = seen[$2] " " $1 } END { for (n in seen) if (seen[n] !~ /release/) print n }' | LC_ALL=C sort; }

if [[ ${1:-} == --selftest ]]; then
	d=$(mktemp -d)
	trap 'rm -rf "$d"' EXIT
	printf '%s\n' '#ifdef SIFT_TESTING' 'DefineCustomBoolVariable("sift.test_a", 1);' '#endif' >"$d/in.c"
	printf '%s\n' '#ifdef SIFT_TESTING' '#ifdef X' '#endif' 'DefineCustomBoolVariable("sift.test_a", 1);' '#else' 'DefineCustomBoolVariable("sift.test_b", 1);' '#endif' >"$d/else.c"
	printf '%s\n' '#ifndef SIFT_TESTING' '#else' 'DefineCustomBoolVariable("sift.test_a", 1);' '#endif' 'DefineCustomIntVariable("sift.test_c",' >"$d/out.c"
	printf '%s\n' 'DefineCustomIntVariable("sift.test_shipped", 1);' 'DefineCustomIntVariable("sift.plain", 1);' >"$d/allowed.c"
	printf '%s\n' '#ifdef SIFT_TESTING' $'\t{"sift.test_tbl_a", "desc", &v},' '#endif' >"$d/tbl_in.c"
	printf '%s\n' $'\t{"sift.test_tbl_out", "desc", &v},' >"$d/tbl_out.c"
	[[ -z $(outside "" "$d/in.c") ]] || { echo "check-test-settings: selftest: a setting inside #ifdef SIFT_TESTING was reported"; exit 1; }
	(( $(outside "" "$d/else.c" | wc -l) == 1 )) || { echo "check-test-settings: selftest: the #else of #ifdef SIFT_TESTING is not testing"; exit 1; }
	[[ -z $(outside "" "$d/out.c" | grep -v sift.test_c) ]] || { echo "check-test-settings: selftest: the #else of #ifndef SIFT_TESTING was reported"; exit 1; }
	[[ -n $(outside "" "$d/allowed.c") && -z $(outside "sift.test_shipped" "$d/allowed.c") ]] || { echo "check-test-settings: selftest: the allow list does not work"; exit 1; }
	[[ $(testing "$d/in.c" "$d/else.c" "$d/allowed.c" | paste -sd' ' -) == "sift.test_a" ]] || { echo "check-test-settings: selftest: --testing lists a setting the release defines"; exit 1; }
	[[ -z $(outside "" "$d/tbl_in.c") && $(testing "$d/tbl_in.c") == "sift.test_tbl_a" ]] || { echo "check-test-settings: selftest: table-driven setting inside #ifdef SIFT_TESTING"; exit 1; }
	[[ $(outside "" "$d/tbl_out.c") == "$d/tbl_out.c:1 sift.test_tbl_out" && -z $(testing "$d/tbl_out.c") ]] || { echo "check-test-settings: selftest: table-driven setting outside #ifdef SIFT_TESTING"; exit 1; }
	printf '%s\n' 'fn a() {' '    pg_settings! {' '        #[cfg(feature = "testing")]' '        Bool(c"sift.test_row", c"a {", x);' '        Bool(c"sift.plain", c"a", x);' '    }' '    #[cfg(feature = "testing")]' '    pg_settings! {' \
		'        Int(c"sift.test_block", c"a", x)' '            .long(c"b");' '        Int(c"sift.block", c"a", x);' '    }' '}' '#[cfg(not(feature = "testing"))]' 'fn b() {' '    pg_settings! {' '        Text(c"sift.test_out", c"a", x);' '    }' '}' >"$d/rows.rs"
	[[ $(outside "" "$d/rows.rs") == "$d/rows.rs:17 sift.test_out" && $(testing "$d/rows.rs" | paste -sd' ' -) == "sift.block sift.test_block sift.test_row" ]] ||
		{ echo "check-test-settings: selftest: the rows of pg_settings! in Rust"; exit 1; }
	echo "check-test-settings: selftest ok"
	exit 0
fi

if [[ ${1:-} == --testing ]]; then
	mapfile -t files < <(sources)
	testing "${files[@]}"
	exit 0
fi

allow=$(sed -n 's/^\(sift\.test_[a-z0-9_]*\)\t.*/\1/p' scripts/check/test-settings-shipped.allow | tr '\n' ' ')
mapfile -t files < <(sources)
bad=$(outside "$allow" "${files[@]}")
[[ -z $bad ]] || { echo "$bad"; echo "check-test-settings: a sift.test_ setting defined outside #ifdef SIFT_TESTING or #[cfg(feature = \"testing\")]: move it into the testing block, or name it in scripts/check/test-settings-shipped.allow with its reason"; exit 1; }
echo "check-test-settings: every sift.test_ setting of src/ is defined under SIFT_TESTING or named in scripts/check/test-settings-shipped.allow"
