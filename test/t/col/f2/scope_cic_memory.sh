#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then
	echo '1..0 # SKIP requires Format 2 and testing functions'
	exit 0
fi

plan 9
node_init mem 0 "autovacuum = off
sift.async_maintenance = off
maintenance_work_mem = '6MB'
work_mem = '2MB'
max_worker_processes = 8
max_parallel_workers = 4
max_parallel_workers_per_gather = 0
max_parallel_maintenance_workers = 0"
node_start mem || bail "start server"
sql mem <<'SQL' >/dev/null || bail "create pairs"
CREATE EXTENSION pg_sift_test CASCADE;
CREATE TABLE links(entity_id int NOT NULL, group_id int NOT NULL, active boolean);
CREATE UNIQUE INDEX links_active_pairs ON links(entity_id, group_id) WHERE active;
INSERT INTO links SELECT i, i % 4, true FROM generate_series(0, 255) i;
VACUUM (FREEZE, ANALYZE) links;
SQL

small=8192
large=$((small * 4))
peaks=()
for rows in "$small" "$large"; do
	out=$(sql mem 2>&1 <<SQL
SET sift.test_limits = 'f2_granule_rows=64,scope_build_mem_min=1048576';
CREATE TABLE facts(id int, entity_id int, day date, a int, b int, c int, d int, amount int, j jsonb) WITH (parallel_workers = 2);
INSERT INTO facts SELECT i, ((i - 1) / 32) % 256, date '2025-01-01' + (i - 1) / 32, i % 2, i % 3, i % 4, i % 5, i % 97,
	jsonb_build_object('x', i % 10, 'y', i % 11) FROM generate_series(1, $rows) i;
VACUUM (FREEZE, ANALYZE) facts;
CREATE INDEX facts_base ON facts USING sift_col(id, entity_id, day, a, b, c, d, amount, j)
	WITH (key_order = 'day, id', time_slice = '1 day', paths = 'j.* float8', preagg = 'off', track_changes = 'ctid');
SET max_parallel_maintenance_workers = 2;
SET client_min_messages = debug1;
CREATE INDEX CONCURRENTLY facts_scope ON facts USING sift_scope(entity_id, day)
	WITH (pairs = 'links(entity_id, group_id) using links_active_pairs', dims = 'a, b, c, d', measures = 'amount, j.*: [6.0, 8.0]');
RESET client_min_messages;
CREATE TEMP VIEW cuts AS SELECT count(*) FILTER (WHERE (j->>'x')::float8 < 6) AS low,
	count(*) FILTER (WHERE (j->>'y')::float8 >= 8) AS high
	FROM facts WHERE entity_id IN (SELECT entity_id FROM links WHERE active AND group_id = 1);
SET sift.agg_force = on;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF) TABLE cuts;
CREATE TEMP TABLE actual AS TABLE cuts;
SET sift.enable_agg = off;
SET sift.enable_scan = off;
SELECT 'matches|' || (NOT EXISTS (TABLE cuts EXCEPT ALL TABLE actual) AND NOT EXISTS (SELECT FROM sift.check('facts_scope')));
DROP TABLE facts CASCADE;
SQL
	) || bail "$out"
	lines=$(sed -n 's/.*sift scope build: participant granules = [0-9]*, directory loads = [0-9]*, peak bytes = \([0-9]*\), budget = \([0-9]*\)/\1 \2/p' <<<"$out")
	read -r n peak over < <(awk 'NF {n++; if ($1 > peak) peak = $1; over += $1 <= 0 || $1 > $2 || $2 > 2097152}
		END {print n+0, peak+0, over+0}' <<<"$lines")
	peaks[$rows]=$peak
	diag "$rows rows, participant peaks and budgets: $(xargs <<<"$lines")"
	check "$rows rows use the leader and two workers" test "$n" = 3
	check "$rows rows stay within each participant budget" test "$over" = 0
	check "$rows rows use the stored summary" grep -q "Scope Source: Stored summary" <<<"$out"
	check "$rows rows match PostgreSQL and check clean" grep -qx 'matches|true' <<<"$out"
done
check "4x the rows and parts grow the peak by at most a quarter" test "$((4 * peaks[$large]))" -le "$((5 * peaks[$small]))"
finish
