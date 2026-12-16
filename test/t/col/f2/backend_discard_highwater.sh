#!/usr/bin/env bash
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

# DISCARD ALL tears down empty dynahash containers (part pins, plan snapshots,
# dictionaries) and compacts cache tracking structures, releasing high-water memory.

plan 7
node_init hw 0 "autovacuum = off
sift.async_maintenance = off
max_parallel_workers_per_gather = 0
sift.test_create_format1 = off"
node_start hw || bail "start failed"
sql hw "CREATE EXTENSION pg_sift" >/dev/null || bail "extension failed"

sql hw <<'SQL' >/dev/null || bail "fixture failed"
DO $$
BEGIN
	FOR i IN 1..20 LOOP
		EXECUTE format(
			'CREATE TABLE t_%s (id int NOT NULL, grp int NOT NULL, tag text NOT NULL, val int NOT NULL) WITH (autovacuum_enabled = false)',
			i);
		EXECUTE format(
			'INSERT INTO t_%s SELECT g, g %% 8, ''tag_%s_'' || (g %% 64), g %% 100 FROM generate_series(1, 512) g',
			i, i);
		EXECUTE format(
			'CREATE INDEX t_%s_col ON t_%s USING sift_col (id, grp, tag, val)',
			i, i);
		EXECUTE format('ANALYZE t_%s', i);
	END LOOP;
END $$;
SQL

out=$(psql -XqAt -v ON_ERROR_STOP=1 -h "$(node_sock hw)" -p "$(port hw)" -U postgres -d "$(node_db hw)" <<'SQL'
SET enable_seqscan = off;
SET sift.backend_cache_kb = 8192;

DO $$
DECLARE
	c bigint;
BEGIN
	FOR i IN 1..20 LOOP
		EXECUTE format('SELECT count(*) FROM t_%s WHERE tag <> ''''', i) INTO c;
	END LOOP;
END $$;

SELECT 'before',
	count(*) FILTER (WHERE name = 'sift cache f2 table part pins' AND level = 4),
	count(*) FILTER (WHERE name = 'sift cache f2 table part pins by relation'),
	count(*) FILTER (WHERE name = 'sift cache plan snapshots' AND level = 4),
	coalesce(sum(used_bytes) FILTER (WHERE name = 'SiftCacheBudgetTrack'), 0),
	coalesce(sum(total_bytes) FILTER (WHERE name = 'SiftBackendCacheContext'
		OR name LIKE 'sift cache%'
		OR name LIKE 'sift column dictionaries%'
		OR name = 'SiftCacheBudgetTrack'), 0)
FROM pg_backend_memory_contexts;

DISCARD ALL;

SELECT 'after',
	count(*) FILTER (WHERE name = 'sift cache f2 table part pins' AND level = 4),
	count(*) FILTER (WHERE name = 'sift cache f2 table part pins by relation'),
	count(*) FILTER (WHERE name = 'sift cache plan snapshots' AND level = 4),
	coalesce(sum(used_bytes) FILTER (WHERE name = 'SiftCacheBudgetTrack'), 0),
	coalesce(sum(total_bytes) FILTER (WHERE name = 'SiftBackendCacheContext'
		OR name LIKE 'sift cache%'
		OR name LIKE 'sift column dictionaries%'
		OR name = 'SiftCacheBudgetTrack'), 0)
FROM pg_backend_memory_contexts;

SET enable_seqscan = off;
SELECT 'requery', count(*), sum(val) FROM t_1;
SQL
) || bail "session failed"

IFS='|' read -r _ b_pin b_rel b_plan b_track b_bytes < <(awk -F'|' '$1 == "before" { print }' <<<"$out")
IFS='|' read -r _ a_pin a_rel a_plan a_track a_bytes < <(awk -F'|' '$1 == "after" { print }' <<<"$out")
IFS='|' read -r _ rq_cnt rq_sum < <(awk -F'|' '$1 == "requery" { print }' <<<"$out")
diag "discard_highwater before(pin=$b_pin rel=$b_rel plan=$b_plan track_used=$b_track bytes=$b_bytes) after(pin=$a_pin rel=$a_rel plan=$a_plan track_used=$a_track bytes=$a_bytes)"

check "dynahash containers exist before DISCARD ALL (pin=$b_pin rel=$b_rel plan=$b_plan)" test "$b_pin" -gt 0 -a "$b_rel" -gt 0 -a "$b_plan" -gt 0
check "SiftCacheBudgetTrack populated before DISCARD ALL ($b_track > 0)" test "$b_track" -gt 0
check "part-pin dynahash containers torn down on DISCARD ALL (pin=$a_pin rel=$a_rel)" test "$a_pin" -eq 0 -a "$a_rel" -eq 0
check "plan-snapshot dynahash container torn down on DISCARD ALL (plan=$a_plan)" test "$a_plan" -eq 0
check "SiftCacheBudgetTrack compacted on DISCARD ALL ($a_track < $b_track)" test "$a_track" -lt "$b_track"
check "high-water cache memory released on DISCARD ALL ($a_bytes < $b_bytes / 2)" test "$a_bytes" -lt "$((b_bytes / 2))"
check "lazy re-init after DISCARD ALL returns exact rows (cnt=$rq_cnt sum=$rq_sum)" test "$rq_cnt" -eq 512 -a "$rq_sum" -eq 24828

finish
