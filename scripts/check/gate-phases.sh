#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
registry=src/core/test_phase.h
waits=$(git grep --untracked -hoE '^#define[[:space:]]+[A-Za-z_][A-Za-z0-9_]*\([a-z_]+\)[[:space:]].*sift_test_phase_wait\(' -- src |
	sed -E 's/^#define[[:space:]]+([A-Za-z0-9_]+)\(.*/\1/' | sort -u | paste -sd'|' -)
calls=$(git grep --untracked -nE "(^|[^A-Za-z0-9_])(sift_test_phase_wait|${waits})\(" -- 'src/*.c' 'src/*.h' |
	grep -vE '^[^:]+:[0-9]+:[[:space:]]*#define' || true)
bad=0
awk -v registry="$registry" '
	FILENAME == registry && $1 == "#define" && $2 ~ /^SIFT_(F2_GATE|TEST_PHASE)_/ {
		if ($3 in id) {
			id[$2] = id[$3]
			next
		}
		if ($3 !~ /^[1-9][0-9]*$/) {
			printf "%s:%d: assign %s a decimal phase ID (or name an entry above it: an alias)\n", FILENAME, FNR, $2
			bad = 1
		} else if ($3 in phase) {
			printf "%s:%d: assign %s an unused phase ID (%s uses %s)\n", FILENAME, FNR, $2, phase[$3], $3
			bad = 1
		}
		phase[$3] = $2
		id[$2] = $3
		next
	}
	FILENAME != registry {
		line = $0
		sub(/^[^:]+:[0-9]+:/, "", line)
		where = substr($0, 1, length($0) - length(line) - 1)
		while (match(line, "(^|[^A-Za-z0-9_])(" waits ")\\(")) {
			name = substr(line, RSTART, RLENGTH - 1); sub(/^[^A-Za-z_]/, "", name)
			line = substr(line, RSTART + RLENGTH)
			arg = line; sub(/\).*/, "", arg); gsub(/^[ \t]+|[ \t]+$/, "", arg)
			if (arg ~ /^int [a-z_]+$/)
				continue
			if (!(arg in id)) {
				printf "%s: assign %s an unused phase ID in %s and wait on its name (%s waits on it)\n", where, arg, registry, name
				bad = 1
			}
		}
	}
	END { exit bad }
' waits="sift_test_phase_wait|$waits" "$registry" - <<<"$calls" || bad=1
names=$(sed -nE 's/^#define[[:space:]]+(SIFT_(F2_GATE|TEST_PHASE)_[A-Za-z0-9_]+)[[:space:]].*/\1/p' "$registry" | paste -sd'|' -)
if git grep --untracked -nE "^[[:space:]]*#[[:space:]]*define[[:space:]]+($names)([^A-Za-z0-9_]|$)" -- src ":!$registry" |
	sed -E 's/^([^:]+:[0-9]+):[[:space:]]*#[[:space:]]*define[[:space:]]+([A-Za-z0-9_]+).*/\1: define \2 only in the registry src\/core\/test_phase.h/' | grep .; then
	bad=1
fi
if git grep --untracked -nE 'sift_test_phase_gate[[:space:]]*[-+]|[-+][[:space:]]*sift_test_phase_gate' -- 'src/*.c' 'src/*.h' |
	grep -vE '^src/bm25/build/test\.c:[0-9]+:[[:space:]]*sift_test_hold\(sift_test_phase_gate \+ phase\);$' |
	sed -E 's/^([^:]+:[0-9]+):.*/\1: wait with sift_test_phase_wait() on a registry name, not on an offset of sift.test_phase_gate/' | grep .; then
	bad=1
fi
exit "$bad"
