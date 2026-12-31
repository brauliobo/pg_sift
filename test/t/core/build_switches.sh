#!/usr/bin/env bash
# tap: pooled
# A build switch is off when it is empty and on with any value, so a build given SWITCH=0 stops and says so instead of building what was switched off.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

read -ra switches < <(sed -n 's/^SIFT_SWITCHES := //p' "$SIFT_REPO/scripts/build/rust.mk")
tested=$(sed -nE 's/^[[:space:]]*(else )?ifn?def ([A-Z_]+).*/\2/p' "$SIFT_REPO/Makefile" "$SIFT_REPO"/scripts/build/*.mk | sort -u | grep -vx SIFT_SB_SHIFT)
plan $((2 * ${#switches[@]} + 2))

check "every variable a makefile only tests for being set is a switch" test -z "$(comm -13 <(printf '%s\n' "${switches[@]}" | sort) <(echo "$tested"))"
rust_mk() { env "$1" make -s --no-print-directory -C "$SIFT_REPO" -f - switches <<<$'include scripts/build/rust.mk\nswitches: ;' 2>&1; }
for s in "${switches[@]}"; do
	check "make stops at $s=0" grep -q "$s=0 does not switch it off" <<<"$(rust_mk "$s=0")"
	check "pgtest.sh stops at $s=0" grep -q "$s=0 does not switch it off" <<<"$(env "$s=0" "$SIFT_REPO/scripts/pgtest.sh" stop 2>&1)"
done
check "make takes an empty switch" test -z "$(rust_mk SIFT_TESTING= | grep 'does not switch')"
finish
