#!/usr/bin/env bash
# The crates of the SQLite extension and the MariaDB plugin hold unsafe code only in the modules that are the interface of their host. The compiler refuses it elsewhere
# until a file allows it, so this lists the files that may.
#   scripts/check/rust-host-edges.sh              exit 1 and the list of the files that may not
#   scripts/check/rust-host-edges.sh --selftest
# bridge.rs is today's text engine behind safe types and goes with it.
EDGES='rust/crates/(sift-sqlite/src/sys/|sift-mariadb/src/(server/|bridge\.rs:))'
outside() { grep -E 'allow\([^)]*unsafe_code|expect\([^)]*unsafe_code' | grep -vE "^$EDGES"; }
if [[ ${1:-} == --selftest ]]; then
	line='1:#![allow(unsafe_code)]'
	for file in sift-sqlite/src/sys/chunks.rs sift-mariadb/src/server/mod.rs sift-mariadb/src/bridge.rs; do
		! outside <<<"rust/crates/$file:$line" || { echo "FAIL: $file is an edge"; exit 1; }
	done
	for file in sift-sqlite/src/facets.rs sift-sqlite/src/system.rs sift-mariadb/src/index.rs sift-mariadb/src/bridge.rs.rs; do
		outside <<<"rust/crates/$file:$line" >/dev/null || { echo "FAIL: $file is no edge"; exit 1; }
	done
	echo 'rust-host-edges selftest ok'
	exit 0
fi
cd "$(dirname "$0")/../.." || exit 2
if found=$(git grep -nE 'unsafe_code' -- rust/crates/sift-sqlite/src rust/crates/sift-mariadb/src | outside); then
	echo "$found"
	echo 'Unsafe code of these crates belongs into the interface of the host (src/sys, src/server), behind a safe type that the rest uses.'
	exit 1
fi
echo 'rust-host-edges: ok'
