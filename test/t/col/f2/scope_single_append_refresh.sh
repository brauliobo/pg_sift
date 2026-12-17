#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"
if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then echo '1..0 # SKIP Format 2 testing only'; exit 0; fi
plan 9
node_init sa 0 "autovacuum = off
sift.async_maintenance = off
max_parallel_maintenance_workers = 0"
node_start sa || bail "start failed"
out=$(sql sa <<'SQL'
CREATE EXTENSION pg_sift_test CASCADE;
CREATE TABLE links(member_id int,group_id int,PRIMARY KEY(member_id,group_id));
INSERT INTO links SELECT m,(m*31)%64 FROM generate_series(0,511)m;
CREATE TABLE facts AS SELECT i id,i%512 member_id,date '2024-01-01'+(i*7)%365 stamp,i%17 kind,i%101 val
 FROM generate_series(1,16384)i;
VACUUM (FREEZE,ANALYZE) facts,links;
CREATE INDEX facts_col ON facts USING sift_col(id,member_id,stamp,kind,val)
 WITH(key_order='member_id,stamp',preagg='off',track_changes='ctid');
CREATE INDEX facts_scope ON facts USING sift_scope(member_id,stamp)
 WITH(base='facts_col',pairs='links(member_id,group_id)',measures='val',dims='kind',refresh='manual');
SELECT full_builds FROM sift._test_f2_scope_refresh_stats(true) \g /dev/null
SELECT status FROM sift.maintain('facts_scope') \g /dev/null
SELECT 'noop',full_builds FROM sift._test_f2_scope_refresh_stats(true);
SELECT manifest_version AS initial FROM sift._test_f2_meta('facts_col') \gset
INSERT INTO facts VALUES(16385,1,'2025-01-01',3,7);
SELECT status FROM sift.maintain('facts_scope') \g /dev/null
SELECT 'append',manifest_version-:initial,full_builds,dirty_members
 FROM sift._test_f2_meta('facts_col'),sift._test_f2_scope_refresh_stats(true);
SELECT sift.merge('facts_col',true) \g /dev/null
SELECT status FROM sift.maintain('facts_scope') \g /dev/null
SELECT 'merge',full_builds,dirty_members,rebuild_reason FROM sift._test_f2_scope_refresh_stats(false);
SELECT 'errors',count(*) FROM sift.check('facts_scope',true);

-- Exact aggregate & TopK parity with heap (no double counting)
CREATE TEMP TABLE agg_idx AS
SELECT g, count(*) AS cnt, sum(val) AS s, max(val) AS mx
FROM generate_series(0, 63) g,
LATERAL (
	SELECT f.val FROM facts f
	WHERE f.member_id IN (SELECT member_id FROM links WHERE group_id = g)
) t
GROUP BY g;
CREATE TEMP TABLE topk_idx AS
SELECT f.id, f.stamp, f.val FROM facts f
WHERE f.member_id IN (SELECT member_id FROM links WHERE group_id = 31)
ORDER BY f.stamp DESC, f.id DESC LIMIT 10;

SET sift.enable_agg = off;
SET sift.enable_scan = off;
CREATE TEMP TABLE agg_heap AS
SELECT g, count(*) AS cnt, sum(val) AS s, max(val) AS mx
FROM generate_series(0, 63) g,
LATERAL (
	SELECT f.val FROM facts f
	WHERE f.member_id IN (SELECT member_id FROM links WHERE group_id = g)
) t
GROUP BY g;
CREATE TEMP TABLE topk_heap AS
SELECT f.id, f.stamp, f.val FROM facts f
WHERE f.member_id IN (SELECT member_id FROM links WHERE group_id = 31)
ORDER BY f.stamp DESC, f.id DESC LIMIT 10;
RESET sift.enable_agg;
RESET sift.enable_scan;

SELECT 'parity_merge',
	(SELECT count(*) FROM ((SELECT * FROM agg_idx EXCEPT ALL SELECT * FROM agg_heap)
		UNION ALL (SELECT * FROM agg_heap EXCEPT ALL SELECT * FROM agg_idx)) d),
	(SELECT count(*) FROM ((SELECT * FROM topk_idx EXCEPT ALL SELECT * FROM topk_heap)
		UNION ALL (SELECT * FROM topk_heap EXCEPT ALL SELECT * FROM topk_idx)) t);
SQL
) || bail "refresh failed"
while read -r line; do diag "$line"; done <<<"$out"
check "unchanged scope avoids full build" grep -Fxq 'noop|0' <<<"$out"
check "one manifest advance with no pair edits avoids full build" grep -Fxq 'append|1|0|0' <<<"$out"
check "compacting the single append preserves the existing scope" grep -q '^merge|0|0|' <<<"$out"
check "scope verifies after maintenance" grep -Fxq 'errors|0' <<<"$out"
check "exact aggregate and TopK parity after merge" grep -Fxq 'parity_merge|0|0' <<<"$out"

# Stale snapshot + deletes + bounded staging
sess_open sa snap
sess_say snap "BEGIN ISOLATION LEVEL REPEATABLE READ;" \
	"SELECT 'snap_before', count(*), sum(val) FROM facts WHERE member_id IN (SELECT member_id FROM links WHERE group_id = 31);" \
	"\echo snap_ready"
wait_for "grep -qx snap_ready '$(dir sa)/snap.out'" 10 || bail "snapshot session not ready"

out2=$(sql sa <<'SQL'
-- Delete rows touching granule 0 and append a new row, then compact and maintain
SELECT full_builds FROM sift._test_f2_scope_refresh_stats(true) \g /dev/null
DELETE FROM facts WHERE member_id = 1 AND id <= 4096;
INSERT INTO facts VALUES (16386, 1, '2025-01-02', 4, 99);
SELECT sift.merge('facts_col', true) \g /dev/null
SELECT status FROM sift.maintain('facts_scope') \g /dev/null
SELECT 'del_merge', full_builds, dirty_members, count_err
FROM sift._test_f2_scope_refresh_stats(true),
LATERAL (SELECT count(*) AS count_err FROM sift.check('facts_scope', true)) c;

-- Verify TopK & aggregate parity after delete + merge
CREATE TEMP TABLE agg_idx AS
SELECT g, count(*) AS cnt, sum(val) AS s, max(val) AS mx
FROM generate_series(0, 63) g,
LATERAL (SELECT f.val FROM facts f WHERE f.member_id IN (SELECT member_id FROM links WHERE group_id = g)) t
GROUP BY g;
CREATE TEMP TABLE topk_idx AS
SELECT f.id, f.stamp, f.val FROM facts f
WHERE f.member_id IN (SELECT member_id FROM links WHERE group_id = 31)
ORDER BY f.stamp DESC, f.id DESC LIMIT 10;
SET sift.enable_agg = off;
SET sift.enable_scan = off;
CREATE TEMP TABLE agg_heap AS
SELECT g, count(*) AS cnt, sum(val) AS s, max(val) AS mx
FROM generate_series(0, 63) g,
LATERAL (SELECT f.val FROM facts f WHERE f.member_id IN (SELECT member_id FROM links WHERE group_id = g)) t
GROUP BY g;
CREATE TEMP TABLE topk_heap AS
SELECT f.id, f.stamp, f.val FROM facts f
WHERE f.member_id IN (SELECT member_id FROM links WHERE group_id = 31)
ORDER BY f.stamp DESC, f.id DESC LIMIT 10;
RESET sift.enable_agg;
RESET sift.enable_scan;
SELECT 'parity_del',
	(SELECT count(*) FROM ((SELECT * FROM agg_idx EXCEPT ALL SELECT * FROM agg_heap)
		UNION ALL (SELECT * FROM agg_heap EXCEPT ALL SELECT * FROM agg_idx)) d),
	(SELECT count(*) FROM ((SELECT * FROM topk_idx EXCEPT ALL SELECT * FROM topk_heap)
		UNION ALL (SELECT * FROM topk_heap EXCEPT ALL SELECT * FROM topk_idx)) t);

-- Bounded staging during mixed compaction + extra append
INSERT INTO facts VALUES (16387, 2, '2025-01-03', 5, 50);
SELECT sift.merge('facts_col', true) \g /dev/null
INSERT INTO facts VALUES (16388, 300, '2025-01-04', 6, 60);
SELECT sift.promote('facts_col') \g /dev/null
DO $$
DECLARE r text; i int := 0;
BEGIN
	LOOP
		SELECT status INTO r FROM sift.maintain('facts_scope');
		i := i + 1;
		EXIT WHEN r = 'done' OR i >= 32;
	END LOOP;
END $$;
SELECT 'staged', count(*) FROM sift.check('facts_scope', true);
SQL
) || bail "extended checks failed"
while read -r line; do diag "$line"; done <<<"$out2"

sess_say snap \
	"SELECT 'snap_after', count(*), sum(val) FROM facts WHERE member_id IN (SELECT member_id FROM links WHERE group_id = 31);" \
	"SET LOCAL sift.enable_agg = off; SET LOCAL sift.enable_scan = off;" \
	"SELECT 'snap_heap', count(*), sum(val) FROM facts WHERE member_id IN (SELECT member_id FROM links WHERE group_id = 31);" \
	"COMMIT;"
sess_close snap || bail "snapshot session failed"
snap_before=$(grep '^snap_before|' "$(dir sa)/snap.out" | cut -d'|' -f2-)
snap_after=$(grep '^snap_after|' "$(dir sa)/snap.out" | cut -d'|' -f2-)
snap_heap=$(grep '^snap_heap|' "$(dir sa)/snap.out" | cut -d'|' -f2-)
diag "snap before=$snap_before after=$snap_after heap=$snap_heap"

# Fallback rebuild when no exact remap exists (every granule overlapped & rewritten) logs precise reason=rebuild_cost
out3=$(sql sa <<'SQL'
DO $$ BEGIN WHILE sift.merge('facts_col', true) > 0 LOOP END LOOP; END $$;
CREATE INDEX facts_scope_fb ON facts USING sift_scope(member_id,stamp)
 WITH(base='facts_col',pairs='links(member_id,group_id)',measures='val',dims='kind',refresh='manual');
INSERT INTO facts SELECT 20000+m, m, '2024-06-15', 1, 10 FROM generate_series(0, 511) m;
SELECT sift.merge('facts_col', true) \g /dev/null
SELECT full_builds FROM sift._test_f2_scope_refresh_stats(true) \g /dev/null
SELECT status FROM sift.maintain('facts_scope_fb') \g /dev/null
SELECT 'no_remap', full_builds, rebuild_reason FROM sift._test_f2_scope_refresh_stats(false);
SQL
) || bail "no_remap check failed"
while read -r line; do diag "$line"; done <<<"$out3"

check "deletes + merge preserves scope and verifies" grep -Fxq 'del_merge|0|0|0' <<<"$out2"
check "exact aggregate and TopK parity after deletes + merge" grep -Fxq 'parity_del|0|0' <<<"$out2"
check "stale snapshot stays isolated and matches heap" test "$snap_before" = "$snap_after" -a "$snap_after" = "$snap_heap"
log_sa=$(node_log sa)
check "bounded staging converges with exact parity and fallback logs rebuild_cost" bash -c '
	grep -Fxq "staged|0" <<<"$1" &&
	grep -Fxq "no_remap|1|rebuild_cost" <<<"$2" &&
	grep -q "scope incremental refresh fallback rebuild (reason=rebuild_cost)" <<<"$3"
' _ "$out2" "$out3" "$log_sa"
finish
