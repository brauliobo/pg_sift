#!/usr/bin/env bash
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
# RC13 P0 Bottleneck A: injecting an unavailable cold partition contribution during
# repair planning must leave original exact reference masks unchanged (atomic candidate
# evaluation, zero widening to partition or key), with exact parity and sift.check() = 0.
. "${SIFT_REPO:?}/test/t/lib/common.bash"
. "${SIFT_REPO:?}/test/t/col/f2/scope_repair_fixture.bash"

if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then
	echo '1..0 # SKIP requires Format 2 and SIFT_TESTING=1'
	exit 0
fi

plan 5

node_init rpa 0 "autovacuum = off
sift.async_maintenance = off
jit = off
max_parallel_workers_per_gather = 0
max_parallel_maintenance_workers = 0"
node_start rpa || bail "start failed"

scope_repair_setup rpa

# Remove 5 of 8 members in partition 1 from the 65%-coverage scope (scope_id=1):
# part_local_cost (8) <= sub_cost (10), so part_local is evaluated first.
# With sift.test_scope_fail_cold_contrib = on, part_local fails to load cold
# contributions and must leave the exact 5-granule reference mask intact for
# exact subtraction (no widening to all 8 granules of partition 1 or all 336 of key 1).
out=$(sql rpa <<'SQL'
SET sift.test_limits = 'f2_granule_rows=64';
SET sift.test_scope_fail_cold_contrib = on;
DELETE FROM direct_pairs WHERE scope_id = 1 AND member_id IN (1, 2, 3, 4, 5);
SELECT full_builds FROM sift._test_f2_scope_refresh_stats(true) \g /dev/null
SELECT * FROM sift.maintain('facts_scope_direct') \g /dev/null
WITH st AS (SELECT * FROM sift._test_f2_scope_refresh_stats(false)),
dec AS (
	SELECT k::bigint AS pid, v::bigint AS rows
	FROM st, jsonb_each_text(COALESCE(st.decoded_rows_by_partition, '{}'::jsonb)) AS e(k, v)
)
SELECT format('stats|%s|%s|%s|%s|%s|%s',
	st.full_builds,
	COALESCE((SELECT sum(rows) FROM dec), 0),
	COALESCE((SELECT sum(rows) FROM dec WHERE pid <> 1), 0),
	st.exact_posting_hit_granules,
	st.granules_after_part_expand,
	st.granules_after_key_expand)
FROM st;
SQL
) || bail "maintain failed: $out"

st_line=$(grep '^stats|' <<<"$out")
full_builds=$(cut -d'|' -f2 <<<"$st_line")
scanned_rows=$(cut -d'|' -f3 <<<"$st_line")
unrel_decodes=$(cut -d'|' -f4 <<<"$st_line")
exact_hits=$(cut -d'|' -f5 <<<"$st_line")
after_part=$(cut -d'|' -f6 <<<"$st_line")
after_key=$(cut -d'|' -f7 <<<"$st_line")

check "atomic cold-contrib failure: full_builds = 0 (got $full_builds)" test "$full_builds" -eq 0
check "atomic cold-contrib failure: exact masks preserved without widening (exact=$exact_hits after_part=$after_part after_key=$after_key)" \
	test "$exact_hits" -eq 5 -a "$after_part" -eq 5 -a "$after_key" -eq 5
check "atomic cold-contrib failure: scanned_rows <= 5 exact granules (320 rows, got $scanned_rows)" test "$scanned_rows" -le 320
check "atomic cold-contrib failure: unrelated_partition_decodes = 0 (got $unrel_decodes)" test "$unrel_decodes" -eq 0

parity=$(scope_repair_verify_direct rpa 1) || bail "parity failed: $parity"
check "atomic cold-contrib failure: exact EXCEPT ALL parity and sift.check() = 0 ($parity)" \
	grep -qx 'parity|t|t|0' <<<"$parity"
