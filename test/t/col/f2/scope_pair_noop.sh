#!/usr/bin/env bash
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
# RC13 P0 Bottleneck A: no-op pair journal edits (insert+delete of new member,
# delete+reinsert of existing member) must perform 0 historical fact scans,
# with exact EXCEPT ALL parity and sift.check() = 0.
. "${SIFT_REPO:?}/test/t/lib/common.bash"
. "${SIFT_REPO:?}/test/t/col/f2/scope_repair_fixture.bash"

if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then
	echo '1..0 # SKIP requires Format 2 and SIFT_TESTING=1'
	exit 0
fi

plan 5

node_init pnoop 0 "autovacuum = off
sift.async_maintenance = off
jit = off
max_parallel_workers_per_gather = 0
max_parallel_maintenance_workers = 0"
node_start pnoop || bail "start failed"

scope_repair_setup pnoop

out=$(sql pnoop <<'SQL'
SET sift.test_limits = 'f2_granule_rows=64';
-- No-op 1: insert + delete of a member not in scope_id=1.
INSERT INTO direct_pairs (member_id, scope_id) VALUES (400, 1);
DELETE FROM direct_pairs WHERE member_id = 400 AND scope_id = 1;
-- No-op 2: delete + re-insert of an existing member in scope_id=1.
DELETE FROM direct_pairs WHERE member_id = 5 AND scope_id = 1;
INSERT INTO direct_pairs (member_id, scope_id) VALUES (5, 1);

SELECT full_builds FROM sift._test_f2_scope_refresh_stats(true) \g /dev/null
SELECT granules FROM sift._test_f2_scope_build_stats(true) \g /dev/null
SELECT * FROM sift.maintain('facts_scope_direct') \g /dev/null
WITH st AS (SELECT * FROM sift._test_f2_scope_refresh_stats(false)),
bs AS (SELECT * FROM sift._test_f2_scope_build_stats(false)),
dec AS (
	SELECT k::bigint AS pid, v::bigint AS rows
	FROM st, jsonb_each_text(COALESCE(st.decoded_rows_by_partition, '{}'::jsonb)) AS e(k, v)
)
SELECT format('stats|%s|%s|%s|%s|%s',
	st.full_builds,
	COALESCE((SELECT sum(rows) FROM dec), 0),
	bs.granules,
	bs.row_decodes,
	st.exact_posting_hit_granules)
FROM st, bs;
SQL
) || bail "maintain failed: $out"

st_line=$(grep '^stats|' <<<"$out")
full_builds=$(cut -d'|' -f2 <<<"$st_line")
scanned_rows=$(cut -d'|' -f3 <<<"$st_line")
granules=$(cut -d'|' -f4 <<<"$st_line")
row_decodes=$(cut -d'|' -f5 <<<"$st_line")
exact_hits=$(cut -d'|' -f6 <<<"$st_line")

check "noop pair edits: full_builds = 0 (got $full_builds)" test "$full_builds" -eq 0
check "noop pair edits: 0 historical fact rows decoded (got $scanned_rows)" test "$scanned_rows" -eq 0
check "noop pair edits: 0 builder granules/row_decodes (granules=$granules decodes=$row_decodes)" \
	test "$granules" -eq 0 -a "$row_decodes" -eq 0
check "noop pair edits: 0 posting hits (got $exact_hits)" test "$exact_hits" -eq 0

parity=$(scope_repair_verify_direct pnoop 1) || bail "parity failed: $parity"
check "noop pair edits: exact EXCEPT ALL parity and sift.check() = 0 ($parity)" \
	grep -qx 'parity|t|t|0' <<<"$parity"
