#!/usr/bin/env bash
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
# RC13 P0 Bottleneck A: direct 1-hop and indirect 2-hop scopes on the same base table
# maintain independent localized deltas without widening across partitions or scopes.
. "${SIFT_REPO:?}/test/t/lib/common.bash"
. "${SIFT_REPO:?}/test/t/col/f2/scope_repair_fixture.bash"

if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then
	echo '1..0 # SKIP requires Format 2 and SIFT_TESTING=1'
	exit 0
fi

plan 8

node_init hop12 0 "autovacuum = off
sift.async_maintenance = off
jit = off
max_parallel_workers_per_gather = 0
max_parallel_maintenance_workers = 0"
node_start hop12 || bail "start failed"

scope_repair_setup hop12

# Edit 1 member in partition 2 (member_id = 10) for direct 1-hop scope_id=1,
# and 1 member in partition 5 (member_id = 35, mid_id = 5) for indirect 2-hop upper_scope_id=1.
out1=$(sql hop12 <<'SQL'
SET sift.test_limits = 'f2_granule_rows=64';
DELETE FROM direct_pairs WHERE scope_id = 1 AND member_id = 10;
DELETE FROM mid_links WHERE mid_id = 5 AND member_id = 35;

SELECT full_builds FROM sift._test_f2_scope_refresh_stats(true) \g /dev/null
SELECT * FROM sift.maintain('facts_scope_direct') \g /dev/null
WITH st AS (SELECT * FROM sift._test_f2_scope_refresh_stats(false)),
dec AS (
	SELECT k::bigint AS pid, v::bigint AS rows
	FROM st, jsonb_each_text(COALESCE(st.decoded_rows_by_partition, '{}'::jsonb)) AS e(k, v)
)
SELECT format('direct|%s|%s|%s|%s|%s|%s',
	st.full_builds,
	COALESCE((SELECT sum(rows) FROM dec), 0),
	COALESCE((SELECT sum(rows) FROM dec WHERE pid <> 2), 0),
	st.exact_posting_hit_granules,
	st.granules_after_part_expand,
	st.granules_after_key_expand)
FROM st;
SQL
) || bail "direct maintain failed: $out1"

d_line=$(grep '^direct|' <<<"$out1")
d_full=$(cut -d'|' -f2 <<<"$d_line")
d_rows=$(cut -d'|' -f3 <<<"$d_line")
d_unrel=$(cut -d'|' -f4 <<<"$d_line")
d_exact=$(cut -d'|' -f5 <<<"$d_line")
d_part=$(cut -d'|' -f6 <<<"$d_line")
d_key=$(cut -d'|' -f7 <<<"$d_line")

check "1-hop direct delta: full_builds = 0 and scanned_rows <= 64 (full=$d_full rows=$d_rows)" \
	test "$d_full" -eq 0 -a "$d_rows" -le 64
check "1-hop direct delta: unrelated_partition_decodes = 0 (got $d_unrel)" test "$d_unrel" -eq 0
check "1-hop direct delta: zero widening (exact=$d_exact part=$d_part key=$d_key)" \
	test "$d_exact" -eq 1 -a "$d_part" -eq 1 -a "$d_key" -eq 1

p1=$(scope_repair_verify_direct hop12 1) || bail "direct parity failed: $p1"
check "1-hop direct delta: exact EXCEPT ALL parity and sift.check() = 0 ($p1)" \
	grep -qx 'parity|t|t|0' <<<"$p1"

out2=$(sql hop12 <<'SQL'
SET sift.test_limits = 'f2_granule_rows=64';
SELECT full_builds FROM sift._test_f2_scope_refresh_stats(true) \g /dev/null
SELECT * FROM sift.maintain('facts_scope_indirect') \g /dev/null
WITH st AS (SELECT * FROM sift._test_f2_scope_refresh_stats(false)),
dec AS (
	SELECT k::bigint AS pid, v::bigint AS rows
	FROM st, jsonb_each_text(COALESCE(st.decoded_rows_by_partition, '{}'::jsonb)) AS e(k, v)
)
SELECT format('indirect|%s|%s|%s|%s|%s|%s',
	st.full_builds,
	COALESCE((SELECT sum(rows) FROM dec), 0),
	COALESCE((SELECT sum(rows) FROM dec WHERE pid <> 5), 0),
	st.exact_posting_hit_granules,
	st.granules_after_part_expand,
	st.granules_after_key_expand)
FROM st;
SQL
) || bail "indirect maintain failed: $out2"

i_line=$(grep '^indirect|' <<<"$out2")
i_full=$(cut -d'|' -f2 <<<"$i_line")
i_rows=$(cut -d'|' -f3 <<<"$i_line")
i_unrel=$(cut -d'|' -f4 <<<"$i_line")
i_exact=$(cut -d'|' -f5 <<<"$i_line")
i_part=$(cut -d'|' -f6 <<<"$i_line")
i_key=$(cut -d'|' -f7 <<<"$i_line")

check "2-hop indirect delta: full_builds = 0 and scanned_rows <= 128 (full=$i_full rows=$i_rows)" \
	test "$i_full" -eq 0 -a "$i_rows" -le 128
check "2-hop indirect delta: unrelated_partition_decodes = 0 (got $i_unrel)" test "$i_unrel" -eq 0
check "2-hop indirect delta: zero widening (exact=$i_exact part=$i_part key=$i_key)" \
	test "$i_exact" -gt 0 -a "$i_exact" -eq "$i_part" -a "$i_exact" -eq "$i_key"

p2=$(scope_repair_verify_indirect hop12 1) || bail "indirect parity failed: $p2"
check "2-hop indirect delta: exact EXCEPT ALL parity and sift.check() = 0 ($p2)" \
	grep -qx 'parity|t|0' <<<"$p2"
