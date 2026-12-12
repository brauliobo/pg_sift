#!/usr/bin/env bash
# The entries of the registry of phase gates src/core/test_phase.h, one "NAME VALUE ID LINE" line each: VALUE as written (an ID, or the entry an alias names), ID the
# phase it waits on. What a TAP test (phase NAME, test/t/lib/common.bash) and scripts/check/gate-phases.sh read of the registry.
set -euo pipefail
awk 'match($0, /^[[:space:]]*X\([A-Za-z0-9_]+, *[A-Za-z0-9_]+\)/) {
	e = substr($0, RSTART, RLENGTH); sub(/^[[:space:]]*X\(/, "", e); sub(/\)$/, "", e); split(e, f, /, */)
	id[f[1]] = (f[2] in id) ? id[f[2]] : f[2]
	print f[1], f[2], id[f[1]], FNR
}' "$(dirname "$0")/../../src/core/test_phase.h"
