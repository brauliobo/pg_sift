#!/usr/bin/env bash
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then
	echo '1..0 # SKIP requires Format 2 and testing functions'
	exit 0
fi

plan 26
node_init maps 0 "autovacuum = off
sift.async_maintenance = off
max_worker_processes = 8
max_parallel_workers = 4
max_parallel_workers_per_gather = 0
max_parallel_maintenance_workers = 0"
node_start maps || bail "start server"
sql maps <<'SQL' >/dev/null || bail "create pairs"
CREATE EXTENSION pg_sift_test CASCADE;
CREATE TABLE links(entity_id int NOT NULL, group_id int NOT NULL, active boolean);
CREATE UNIQUE INDEX links_active_pairs ON links(entity_id, group_id) WHERE active;
INSERT INTO links SELECT i, i % 4, true FROM generate_series(0, 255) i;
VACUUM (FREEZE, ANALYZE) links;
SQL

declare -A prev
for width in 1 4 16; do
	aggs=
	for ((k = 1; k <= width; k++)); do
		v="(j->>'k$k')::float8"
		aggs+="sum($v) AS s$k, count($v) AS c$k, "
	done
	out=$(sql maps 2>&1 <<SQL
SET sift.test_limits = 'f2_granule_rows=64';
CREATE TABLE facts(id int, entity_id int, day date, j jsonb) WITH (parallel_workers = 2);
INSERT INTO facts SELECT i, i % 256, date '2025-01-01' + (i - 1) / 256,
	CASE WHEN i % 37 <> 0 THEN
		(SELECT jsonb_object_agg('k' || k, i * k)
			FROM generate_series(1, $width) k WHERE (i + k) % 17 <> 0)
		|| CASE WHEN i <= 1024 THEN '{}'::jsonb ELSE
			(SELECT jsonb_object_agg('other' || i || '_' || k, k) FROM generate_series(1, 2 * $width) k) END
		|| CASE WHEN i % 13 = 0 THEN '{"k1":-1,"k1":0}'::jsonb ELSE '{}'::jsonb END
	END FROM generate_series(1, 2048) i;
VACUUM (FREEZE, ANALYZE) facts;
SELECT CASE WHEN id <= 1024 THEN 'codes' ELSE 'bytes' END, count(*)
	FROM facts, jsonb_object_keys(j) GROUP BY 1;
CREATE INDEX facts_base ON facts USING sift_col(id, entity_id, day, j)
	WITH (key_order = 'day, id', time_slice = '1 day', paths = 'j.* float8', preagg = 'off', track_changes = 'ctid');
SET max_parallel_maintenance_workers = 2;
SET client_min_messages = debug1;
CREATE INDEX CONCURRENTLY facts_scope ON facts USING sift_scope(entity_id, day)
	WITH (pairs = 'links(entity_id, group_id) using links_active_pairs', measures = 'j.*');
RESET client_min_messages;
CREATE TEMP VIEW totals AS SELECT ${aggs}count(*) AS rows
	FROM facts WHERE entity_id IN (SELECT entity_id FROM links WHERE active AND group_id = 1);
SET sift.agg_force = on;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF) TABLE totals;
CREATE TEMP TABLE actual AS TABLE totals;
SET sift.enable_agg = off;
SET sift.enable_scan = off;
SELECT 'matches|' || (NOT EXISTS (TABLE totals EXCEPT ALL TABLE actual) AND NOT EXISTS (SELECT FROM sift.check('facts_scope')));
DROP TABLE facts CASCADE;
SQL
	) || bail "$out"
	check "$width keys use all three participants" test "$(grep -c 'sift scope build: participant granules' <<<"$out")" = 3
	check "$width keys use the stored summary" grep -q 'Scope Source: Stored summary' <<<"$out"
	check "$width keys match PostgreSQL and check clean" grep -qx 'matches|true' <<<"$out"
	for path in codes bytes; do
		read -r elements probes wrong < <(awk -v mode="$path" -v w="$width" '
			/sift scope map probes/ && $6 == mode {e += $8; p += $9; bad += $7 != w}
			END {print e+0, p+0, bad+0}' <<<"$out")
		diag "$path width=$width elements=$elements probes=$probes wrong_width=$wrong"
		expected=$(awk -F'|' -v mode="$path" '$1 == mode {print $2 * 3}' <<<"$out")
		check "$path projects $width dense keys" test "$elements" = "$expected" -a "$wrong" = 0
		check "$path bounded probes at width $width" test "$elements" -gt 0 -a "$probes" -ge "$elements" -a "$probes" -le "$((2 * elements))"
		if ((width > 1)); then
			check "$path 4x width costs at most 5x probes" test "$probes" -le "$((5 * prev[$path]))"
		fi
		prev[$path]=$probes
	done
done

out=$(sql maps 2>&1 <<'SQL'
CREATE UNIQUE INDEX all_pairs ON links(entity_id, group_id);
CREATE TABLE nullable(id int, entity_id int, day date, j jsonb, other jsonb);
INSERT INTO nullable SELECT i, i % 256, date '2025-01-01',
	jsonb_build_object('k', CASE WHEN i % 3 <> 0 THEN i END), jsonb_build_object('k', -i) FROM generate_series(1, 512) i;
CREATE INDEX nullable_scope ON nullable USING sift_col(id, entity_id, day, j, other)
	WITH (key_order = 'day, id', paths = 'j.* float8, other.* float8', preagg = 'off',
		scope = 'group_id: entity_id -> links(entity_id, group_id)', track_changes = 'ctid');
SET sift.enable_agg = off;
SET sift.enable_scan = off;
SELECT count(*) = 4 AND bool_and(sums = ARRAY[total, other_total])
	FROM sift._test_f2_scope_keys('nullable_scope', 0)
	JOIN (SELECT group_id, sum((j->>'k')::float8) total, sum((other->>'k')::float8) other_total
		FROM nullable JOIN links USING (entity_id) GROUP BY 1) q
	ON scope_key = group_id;
SQL
) || bail "$out"
check "identical keys in different maps stay separate and skip JSON nulls" grep -qx t <<<"$out"
finish
