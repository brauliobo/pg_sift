#!/usr/bin/env bash
# Fast CI gate for fused SIMD set & dict-membership compressed filter kernels:
# ISA parity across scalar/avx2/auto, 1 packed pass for multi-value sets, 0 full decoded arrays.
. "${SIFT_REPO:?}/test/t/lib/common.bash"
. "$SIFT_REPO/test/t/col/f2/exec_simd_fixture.bash"

plan 10
node_init simd 2 "shared_preload_libraries = 'pg_sift'
sift.test_create_format1 = off
sift.async_maintenance = off
statement_timeout = '30s'
autovacuum = off"
node_start simd || bail "start failed"

exec_fixture_setup simd

Q_SET6="SELECT k_blk, count(*), sum(val_i) FROM exec_t WHERE k_wide IN (37, 370, 1480, 7400, 18500, 37000) GROUP BY k_blk ORDER BY k_blk"
Q_DICT="SELECT d7, count(*), sum(val_i) FROM exec_t WHERE d7 IN ('c7_1', 'c7_4', 'c7_6') AND d257 IN ('c257_3', 'c257_99', 'c257_200', 'c257_250') AND d4097 IN ('c4097_11', 'c4097_1500', 'c4097_3999') GROUP BY d7 ORDER BY d7"
Q_SET12="SELECT k_small % 8 AS b, count(*), sum(val_i) FROM exec_t WHERE k_wide IN (37, 74, 111, 148, 185, 222, 259, 296, 333, 370, 407, 444) GROUP BY 1 ORDER BY 1"

# 1-3: ISA parity (scalar, avx2, auto) on multi-value sets and dict memberships
for lvl in scalar avx2 auto; do
	p1=$(sql simd "SELECT exec_parity(\$\$ $Q_SET6 \$\$, '$lvl', 0) AND exec_parity(\$\$ $Q_DICT \$\$, '$lvl', 0) AND exec_parity(\$\$ $Q_SET12 \$\$, '$lvl', 0)" | tail -n 1)
	check "ISA parity ($lvl): bidirectional EXCEPT ALL matches heap oracle" test "$p1" == t
done

# 4-6: 1 packed pass per granule for 6-value set and 0 full decoded arrays
res=$(sql simd \
	"SELECT sift._test_cfilt_stats(true), sift._test_f2_scan_counters(true)" \
	"SET sift.enable_agg = on" \
	"SET enable_seqscan = off" \
	"SET max_parallel_workers_per_gather = 0" \
	"$Q_SET6" \
	"SELECT (sift._test_f2_scan_counters(true))[4] || '=' || packed_passes || '|' || full_decoded_arrays || '|' || blocks_touched || '|' || blocks_decoded || '|' || blocks_skipped || '|' || empty_mask_evals || '|' || dict_recheck_emitted || '|' || simd_vert_set || '|' || simd_vert_bm FROM sift._test_cfilt_stats(true)" | tail -n 1)
gread=${res%%=*}
stats=${res#*=}
IFS='|' read -r packed_passes full_decoded blocks_touched blocks_decoded blocks_skipped empty_evals dict_rc vert_set vert_bm <<<"$stats"
out="stats=$stats gread=$gread"
check "6-value set: packed_passes > 0" test "$packed_passes" -gt 0
check "6-value set: 1 packed pass per granule (packed_passes <= granules_read)" test "$packed_passes" -le "$gread" -a "$gread" -gt 0
check "6-value set: 0 full decoded arrays" test "$full_decoded" -eq 0

# 7-8: Dict membership (cards 7 / 257 / 4097) uses fused bitmap probes with 0 full decoded arrays
sql simd "SELECT sift._test_cfilt_stats(true)" >/dev/null
sql simd "SET sift.enable_agg = on; SET enable_seqscan = off; SET max_parallel_workers_per_gather = 0; $Q_DICT" >/dev/null
stats=$(exec_cfilt_stats simd true)
IFS='|' read -r packed_passes full_decoded blocks_touched blocks_decoded blocks_skipped empty_evals dict_rc vert_set vert_bm <<<"$stats"
out="stats=$stats"
check "dict membership (7/257/4097): packed_passes > 0" test "$packed_passes" -gt 0
check "dict membership (7/257/4097): 0 full decoded arrays" test "$full_decoded" -eq 0

# 9-10: Parallel execution parity + parallel-merged counters
sql simd "SELECT sift._test_cfilt_stats(true)" >/dev/null
ppar=$(sql simd "SELECT exec_parity(\$\$ $Q_SET6 \$\$, 'auto', 2) AND exec_parity(\$\$ $Q_DICT \$\$, 'auto', 2)" | tail -n 1)
stats=$(exec_cfilt_stats simd true)
IFS='|' read -r packed_passes full_decoded blocks_touched blocks_decoded blocks_skipped empty_evals dict_rc vert_set vert_bm <<<"$stats"
out="ppar=$ppar stats=$stats"
check "parallel execution: bidirectional EXCEPT ALL parity" test "$ppar" == t
check "parallel execution: merged counters report packed_passes > 0 and 0 full decoded arrays" test "$packed_passes" -gt 0 -a "$full_decoded" -eq 0

finish
