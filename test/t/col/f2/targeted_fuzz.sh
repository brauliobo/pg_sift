#!/usr/bin/env bash
# The targeted differential fuzzers of the classes of the round 6 and 7 P0 findings (test/fuzz/pgdiff.py drives them), each against the heap or a heap twin under a REPEATABLE READ
# reader: the buckets of a sift_col index (buckets.py), the projections of a sift_table (proj_mvcc.py), a scope of two paths (scope_twohop.py) and a partitioned sift_table
# with reordered attnums (tbl_part_delta.py) and the exact distinct sets of a summary under deletes (preagg_distinct.py). SIFT_FUZZ_SEEDS (default 1-3; quick tier 1-2) and SIFT_FUZZ_ROUNDS (6; quick 2) select the run, SIFT_FUZZ_SIZE (full; quick --quick, the smaller tables) the size; a failed seed prints its log.
. "${SIFT_REPO:?}/test/t/lib/common.bash"
REPO=${SIFT_REPO:?}
SEEDS=$(knob SIFT_FUZZ_SEEDS 1-3 1-2)
ROUNDS=$(knob SIFT_FUZZ_ROUNDS 6 2)
SIZE=$(knob SIFT_FUZZ_SIZE "" --quick)
FUZZERS=(buckets proj_mvcc scope_twohop tbl_part_delta preagg_distinct)

plan ${#FUZZERS[@]}
node_init tf 44 "autovacuum = off
max_locks_per_transaction = 256"
node_start tf || bail "start failed"
for f in "${FUZZERS[@]}"; do
	out=$(PGHOST="$(dir tf)/sock" PGPORT="$(port tf)" SIFT_FUZZ_OUT="$(dir tf)/fuzz" python3 -I "$REPO/test/fuzz/$f.py" --seeds "$SEEDS" --rounds "$ROUNDS" \
		$SIZE 2>&1)
	rc=$?
	while IFS= read -r l; do diag "$(tail -n 25 "$l" | cut -c1-300)"; done < <(grep -o 'log=.*' <<<"$out" | cut -d= -f2-)
	check "$f: sift and the oracle agree in every seed ($SEEDS, $ROUNDS rounds): $(tail -n 1 <<<"$out")" test "$rc" == 0
done
finish
