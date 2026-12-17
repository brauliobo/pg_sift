#!/usr/bin/env bash
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
# RC13 P0 Bottleneck A: removing 1 member from a 65%-coverage scope across 64 logical
# partitions must use exact subtraction (full_builds=0, scanned_rows <= exact affected
# granule rows, 0 unrelated partition decodes, no part-local or key-wide widening).
. "${SIFT_REPO:?}/test/t/lib/common.bash"
. "${SIFT_REPO:?}/test/t/col/f2/scope_repair_fixture.bash"

if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then
	echo '1..0 # SKIP requires Format 2 and SIFT_TESTING=1'
	exit 0
fi

plan 6

node_init spp 0 "autovacuum = off
sift.async_maintenance = off
jit = off
max_parallel_workers_per_gather = 0
max_parallel_maintenance_workers = 0"
node_start spp || bail "start failed"

scope_repair_setup spp

# Verify fixture shape: 64 partitions, >= 256 granules.
shape=$(sql spp "SELECT format('%s|%s', (SELECT count(*) FROM sift._test_f2_partitions('facts_base')), live_granules) FROM sift._test_f2_scope_v3_info('facts_scope_direct', 0)") || bail "shape failed"
nparts=$(cut -d'|' -f1 <<<"$shape")
ngrans=$(cut -d'|' -f2 <<<"$shape")
check "fixture has 64 logical partitions and >= 256 granules (parts=$nparts granules=$ngrans)" \
	test "$nparts" -eq 64 -a "$ngrans" -ge 256

# Remove 1 member (member_id = 5, 1 pure granule = 64 rows in partition 1) from 65%-coverage scope_id=1.
out=$(sql spp <<'SQL'
SET sift.test_limits = 'f2_granule_rows=64';
DELETE FROM direct_pairs WHERE scope_id = 1 AND member_id = 5;
SELECT full_builds FROM sift._test_f2_scope_refresh_stats(true) \g /dev/null
SELECT granules FROM sift._test_f2_scope_build_stats(true) \g /dev/null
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

check "sparse 1-member removal: full_builds = 0 (got $full_builds)" test "$full_builds" -eq 0
check "sparse 1-member removal: scanned_rows <= exact affected granule rows 64 (got $scanned_rows)" test "$scanned_rows" -le 64
check "sparse 1-member removal: unrelated_partition_decodes = 0 (got $unrel_decodes)" test "$unrel_decodes" -eq 0
check "sparse 1-member removal: zero widening (exact=$exact_hits after_part=$after_part after_key=$after_key)" \
	test "$exact_hits" -eq 1 -a "$after_part" -eq 1 -a "$after_key" -eq 1

parity=$(scope_repair_verify_direct spp 1) || bail "parity failed: $parity"
check "sparse 1-member removal: exact EXCEPT ALL parity and sift.check() = 0 ($parity)" \
	grep -qx 'parity|t|t|0' <<<"$parity"
