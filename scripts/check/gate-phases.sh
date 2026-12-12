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
# a TAP test holds the gate of a phase by its name (phase NAME, test/t/lib/common.bash), never by a number added to its sift.test_phase_gate
if git grep --untracked -nE '(\$\(phase|(^|[^A-Za-z0-9_])phase_gate) +[A-Za-z0-9_]+' -- test/t | grep -vE '^[^:]+:[0-9]+:[[:space:]]*#' |
	sed -nE 's/^([^:]+:[0-9]+):.*(\$\(phase|(^|[^A-Za-z0-9_])phase_gate) +([A-Za-z0-9_]+).*/\1 \4/p' |
	awk -v names="|$names|" 'index(names, "|" $2 "|") == 0 { printf "%s: phase %s is not in the registry src/core/test_phase.h\n", $1, $2; bad = 1 } END { exit !bad }'; then
	bad=1
fi
if git grep --untracked -l 'test_phase_gate' -- 'test/t/*.sh' 'test/t/*.bash' | xargs awk '
	FNR == 1 { delete var; delete lit; nlit = 0; while ((getline l < FILENAME) > 0) {
		while (match(l, /test_phase_gate *= *\$\{?[A-Za-z_][A-Za-z0-9_]*/)) { v = substr(l, RSTART, RLENGTH); sub(/.*\$\{?/, "", v); var[v] = 1; l = substr(l, RSTART + RLENGTH) }
		while (match(l, /test_phase_gate *= *[1-9][0-9]*/)) { v = substr(l, RSTART, RLENGTH); sub(/.*= */, "", v); lit[++nlit] = v + 0; l = substr(l, RSTART + RLENGTH) }
	} close(FILENAME) }
	{
		l = $0
		while (match(l, /\$\(\( *\$?[A-Za-z_][A-Za-z0-9_]* *\+ */)) {
			e = substr(l, RSTART, RLENGTH); l = substr(l, RSTART + RLENGTH); v = e; gsub(/[$( ]|\+.*/, "", v)
			if ((v in var) && l !~ /^\$\(phase /) { printf "%s:%d: name the phase added to %s: $((%s + $(phase NAME))), NAME from src/core/test_phase.h\n", FILENAME, FNR, v, v; bad = 1 }
		}
		l = $0
		if (l !~ /advisory|objid|[Gg][Aa][Tt][Ee][A-Za-z0-9_]*=/)
			next
		while (match(l, /[0-9]+/)) {
			k = substr(l, RSTART, RLENGTH) + 0; pre = substr(l, RSTART - 1, 1); l = substr(l, RSTART + RLENGTH)
			if (pre ~ /[A-Za-z_.]/) continue
			for (i = 1; i <= nlit; i++) if (k > lit[i] && k < lit[i] + 100) {
				printf "%s:%d: name the phase of the lock %d: $((%d + $(phase NAME))), NAME from src/core/test_phase.h\n", FILENAME, FNR, k, lit[i]; bad = 1
			}
		}
	}
	END { exit bad }'; then
	:
else
	bad=1
fi
exit "$bad"
