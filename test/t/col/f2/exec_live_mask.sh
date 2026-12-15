#!/usr/bin/env bash
# Fast CI gate for live-mask-aware compressed filtering:
# 0 predicate evals after empty mask, decoded blocks <= touched blocks, empty blocks skipped.
. "${SIFT_REPO:?}/test/t/lib/common.bash"
. "$SIFT_REPO/test/t/col/f2/exec_simd_fixture.bash"

plan 8
node_init lmask 2 "shared_preload_libraries = 'pg_sift'
sift.test_create_format1 = off
sift.async_maintenance = off
statement_timeout = '30s'
autovacuum = off"
node_start lmask || bail "start failed"

exec_fixture_setup lmask

# 1-2: Multi-predicate empty-mask short-circuit (serial)
Q_EMPTY="SELECT d7, count(*) FROM exec_t WHERE k_small = 7 AND k_wide = 49999 AND d7 = 'c7_0' AND d257 = 'c257_0' AND val_f > 10.0 GROUP BY d7 ORDER BY d7"
sql lmask "SELECT sift._test_cfilt_stats(true)" >/dev/null
p_empty=$(sql lmask "SELECT exec_parity(\$\$ $Q_EMPTY \$\$, 'auto', 0)" | tail -n 1)
stats=$(exec_cfilt_stats lmask true)
IFS='|' read -r packed_passes full_decoded blocks_touched blocks_decoded blocks_skipped empty_evals dict_rc vert_set vert_bm <<<"$stats"
out="p_empty=$p_empty stats=$stats"
check "empty-mask conjunction (serial): bidirectional EXCEPT ALL parity" test "$p_empty" == t
check "empty-mask conjunction (serial): 0 predicate evals after empty mask" test "$empty_evals" -eq 0

# 3-4: Multi-predicate empty-mask short-circuit (parallel)
sql lmask "SELECT sift._test_cfilt_stats(true)" >/dev/null
p_empty_par=$(sql lmask "SELECT exec_parity(\$\$ $Q_EMPTY \$\$, 'auto', 2)" | tail -n 1)
stats=$(exec_cfilt_stats lmask true)
IFS='|' read -r packed_passes full_decoded blocks_touched blocks_decoded blocks_skipped empty_evals dict_rc vert_set vert_bm <<<"$stats"
out="p_empty_par=$p_empty_par stats=$stats"
check "empty-mask conjunction (parallel): bidirectional EXCEPT ALL parity" test "$p_empty_par" == t
check "empty-mask conjunction (parallel): 0 predicate evals after empty mask" test "$empty_evals" -eq 0

# 5-8: Sparse live mask skips empty 1024-value packed blocks and 256-value float frames
Q_SPARSE="SELECT d7, count(*), sum(val_i) FROM exec_t WHERE k_blk = 0 AND k_wide IN (37, 370, 740, 1110) AND d257 IN ('c257_1', 'c257_50', 'c257_100', 'c257_200') AND val_f BETWEEN 10.0 AND 50.0 GROUP BY d7 ORDER BY d7"
sql lmask "SELECT sift._test_cfilt_stats(true)" >/dev/null
p_sparse=$(sql lmask "SELECT exec_parity(\$\$ $Q_SPARSE \$\$, 'auto', 0)" | tail -n 1)
stats=$(exec_cfilt_stats lmask true)
IFS='|' read -r packed_passes full_decoded blocks_touched blocks_decoded blocks_skipped empty_evals dict_rc vert_set vert_bm <<<"$stats"
out="p_sparse=$p_sparse stats=$stats"
check "sparse live mask: bidirectional EXCEPT ALL parity" test "$p_sparse" == t
check "sparse live mask: 0 predicate evals after empty mask" test "$empty_evals" -eq 0
check "sparse live mask: blocks_decoded <= blocks_touched" test "$blocks_decoded" -le "$blocks_touched"
check "sparse live mask: empty packed blocks / float frames skipped (blocks_skipped > 0)" test "$blocks_skipped" -gt 0

finish
