#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then
	echo '1..0 # SKIP requires Format 2 and testing functions'
	exit 0
fi

plan 12
node_init derived 0 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.async_maintenance = on
sift.max_maint_workers = 0
max_worker_processes = 12
max_parallel_maintenance_workers = 2
statement_timeout = '15s'"
node_start derived || bail "start server"
d=$(dir derived)
sql derived <<'SQL' >/dev/null || bail "create fixture"
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_test;
CREATE TABLE facts (day date, id int, vendor_id int, amount int) WITH (parallel_workers = 2);
INSERT INTO facts SELECT DATE '2025-01-01' + (i - 1) / 8000, i, i % 8, i % 97 FROM generate_series(1, 32000) i;
VACUUM (FREEZE, ANALYZE) facts;
SET max_parallel_maintenance_workers = 0;
CREATE INDEX facts_col ON facts USING sift_col (day, id, vendor_id, amount)
	WITH (key_order = 'day, id', time_slice = '1 day', preagg = 'off');
RESET max_parallel_maintenance_workers;
SQL

out=$(sql derived "CREATE INDEX facts_first ON facts USING sift_preagg (vendor_id) INCLUDE (amount) WITH (populate = 'async')" 2>&1) ||
	bail "create async derived index"
check "disabled maintenance workers warn with a hint" bash -c '[[ $1 == *WARNING:*"no maintenance workers"*HINT:*sift.maintain* ]]' _ "$out"
out=$(sql derived "SELECT state FROM sift.status('facts_first')" \
	"SELECT count(*) FROM sift.health('facts_first') WHERE severity = 'warn' AND check_name = 'derived_building_starved'")
check "health reports the initial build is starved" test "$out" = $'building\n1'
sql derived "CREATE INDEX facts_second ON facts USING sift_preagg (vendor_id) WITH (populate = 'async', measures = 'count(*)')" \
	>/dev/null || bail "create second async derived index"

sess_open derived lock
sess_say lock "BEGIN; LOCK TABLE facts IN SHARE UPDATE EXCLUSIVE MODE; SELECT 'locked';"
wait_for "grep -qx locked '$d/lock.out'" 10 || bail "take vacuum-compatible fixture lock"
for index in first second; do
	sess_open derived "$index"
	sess_say "$index" "\set ON_ERROR_STOP on"
	sess_say "$index" "SELECT sift.maintain('facts_$index'); SELECT 'built:' || state FROM sift.status('facts_$index');"
	sess_say "$index" "SELECT 'workers:' || workers_launched FROM sift._test_build_stats();"
done
for index in first second; do
	check "async population of $index completes while the heap holds ShareUpdateExclusiveLock" \
		wait_for "grep -qx built:ready '$d/$index.out'" 10
	sess_close "$index"
done
out=$(grep -h '^workers:' "$d/first.out" "$d/second.out" || true)
check "initial population uses two parallel workers" test "$out" = $'workers:2\nworkers:2'
sess_close lock

out=$(sql derived <<'SQL'
SET client_min_messages = error;
CREATE TABLE budget_facts (day date, id int, amount int, body text) WITH (parallel_workers = 2);
INSERT INTO budget_facts
SELECT DATE '2025-01-01' + (id - 1) / 1024, id, id % 97,
	(SELECT string_agg(md5((id * 32 + j)::text), '' ORDER BY j) FROM generate_series(1, 10) j)
FROM generate_series(1, 16384) id;
VACUUM (FREEZE, ANALYZE) budget_facts;
SET max_parallel_maintenance_workers = 0;
CREATE INDEX budget_col ON budget_facts USING sift_col (day, id, amount, body)
WITH (key_order = 'day, id', time_slice = '1 day', preagg = 'off');
RESET max_parallel_maintenance_workers;
CREATE INDEX budget_pa ON budget_facts USING sift_preagg (day) INCLUDE (amount)
WITH (populate = 'async', granularity = 'global');
SET maintenance_work_mem = '1MB';
WITH source AS (
	SELECT rows, sum(bytes) OVER (ORDER BY part_gen) - bytes AS prior_bytes
	FROM sift.parts('budget_col') WHERE level > 0
)
SELECT count(*) AS step_parts, sum(rows) AS step_rows FROM source WHERE prior_bytes < 1048576 \gset
SELECT sift.stats_reset() \g /dev/null
CREATE FUNCTION pg_temp.budgeted_step(regclass, int, int, OUT more bool, OUT step_bytes bigint, OUT wal_bytes bigint, OUT busy bool)
	LANGUAGE C STRICT AS 'pg_sift', 'sift_test_maint_budgeted_step';
SELECT pg_temp.budgeted_step('budget_pa', 10, 0) \g /dev/null
SELECT state, :step_parts BETWEEN 3 AND 15 AND workers_launched = 2,
	(SELECT count(*) FROM sift.parts('budget_pa')) = :step_parts,
	(SELECT value FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned') = :step_rows
FROM sift.status('budget_pa'), sift._test_build_stats();
SQL
) || bail "build one budgeted parallel step"
check "one parallel step respects its scan budget and defers the global rollup" test "$(tail -n 1 <<<"$out")" = 'building|t|t|t'

sql derived <<'SQL' >/dev/null || bail "create partitioned base"
CREATE TABLE orders (id int, vendor_id int, amount int) PARTITION BY RANGE (id);
CREATE TABLE orders_first PARTITION OF orders FOR VALUES FROM (0) TO (1200) WITH (parallel_workers = 0);
INSERT INTO orders SELECT i, i % 8, i % 97 FROM generate_series(0, 1199) i;
VACUUM (FREEZE, ANALYZE) orders_first;
SET sift.test_limits = 'f2_granule_rows=128';
CREATE INDEX orders_col ON orders USING sift_col (id, vendor_id, amount)
	WITH (key_order = 'id', preagg = 'off');
ALTER TABLE orders_first SET (parallel_workers = 2);
ALTER SYSTEM SET sift.max_maint_workers = 2;
SELECT pg_reload_conf();
SQL
wait_for '[[ $(sql derived "SHOW sift.max_maint_workers") == 2 ]]' 10 || bail "enable maintenance workers"
out=$(sql derived <<'SQL'
SELECT count(*) = 1 AND min(granules) >= 4 FROM sift.parts(
	(SELECT relid FROM pg_partition_tree('orders_col') WHERE isleaf));
SELECT enqueued FROM sift._test_maint_stats() \gset
SET temp_file_limit = 0;
CREATE INDEX orders_pa ON orders USING sift_preagg (vendor_id) INCLUDE (amount)
	WITH (base = 'orders_col', granularity = 'granule');
SELECT enqueued = :enqueued FROM sift._test_maint_stats();
SELECT workers_launched = 2 AND parts_written = 1 AND ambuild_temp_bytes = 0 FROM sift._test_build_stats();
SQL
) || bail "build derived index on a single compressed part"
check "synchronous partitioned DDL enqueues zero jobs" test "$(sed -n '2p' <<<"$out")" = t
check "the leaf builds one output part across parallel workers" test "$(sed -n '1p;3p' <<<"$out")" = $'t\nt'

out=$(sql derived <<'SQL'
CREATE TABLE many_vendors (id int, vendor_id int, amount int) WITH (parallel_workers = 0);
INSERT INTO many_vendors SELECT i, CASE WHEN i <= 12000 THEN i % 8 ELSE i END, i % 97
FROM generate_series(1, 32768) i;
VACUUM (FREEZE, ANALYZE) many_vendors;
SET sift.test_limits = 'f2_granule_rows=128';
CREATE INDEX many_vendors_col ON many_vendors USING sift_col (id, vendor_id, amount)
	WITH (key_order = 'id', preagg = 'off');
ALTER TABLE many_vendors SET (parallel_workers = 2);
SET maintenance_work_mem = '1MB';
SET temp_file_limit = 0;
CREATE INDEX many_vendors_pa ON many_vendors USING sift_preagg (vendor_id) INCLUDE (amount)
	WITH (granularity = 'granule');
SELECT count(*) = 1 FROM sift.parts('many_vendors_col');
SELECT workers_launched = 2 AND parts_written BETWEEN 2 AND 20 AND ambuild_temp_bytes = 0 FROM sift._test_build_stats();
SELECT sum(rows) = 32768 AND sum(granules) = 256 FROM sift.parts('many_vendors_pa');
SELECT count(*) = 0 FROM sift.health('many_vendors_pa') WHERE severity = 'error';
\ir test/common/sql/col/f2/derived.sql
SET sift.agg_force = on;
SELECT pg_temp.derived_same(q), pg_temp.derived_uses(pg_temp.derived_plan(q), 'many_vendors_pa')
FROM (VALUES ('SELECT vendor_id, count(*), sum(amount) FROM many_vendors GROUP BY 1')) v(q);
SQL
) || bail "build a granule preaggregate under a small budget"
check "parallel batches cover the whole source part without temporary files" test "$out" = $'t\nt\nt\nt\nt|t'

out=$(sql derived <<'SQL'
CREATE TABLE wide_vendors (id int, vendor_id int, amount int) WITH (parallel_workers = 0);
INSERT INTO wide_vendors SELECT i, i % 400, i % 97 FROM generate_series(1, 32768) i;
VACUUM (FREEZE, ANALYZE) wide_vendors;
SET sift.test_limits = 'f2_granule_rows=128';
CREATE INDEX wide_vendors_col ON wide_vendors USING sift_col (id, vendor_id, amount)
	WITH (key_order = 'id', preagg = 'off');
ALTER TABLE wide_vendors SET (parallel_workers = 2);
SET maintenance_work_mem = '1MB';
SET temp_file_limit = 0;
CREATE INDEX wide_vendors_pa ON wide_vendors USING sift_preagg (vendor_id) INCLUDE (amount)
	WITH (granularity = 'part') WHERE amount >= 10;
SELECT workers_launched = 2 AND parts_written = 1 AND ambuild_temp_bytes = 0 FROM sift._test_build_stats();
\ir test/common/sql/col/f2/derived.sql
SET sift.agg_force = on;
SELECT pg_temp.derived_same(q), pg_temp.derived_uses(pg_temp.derived_plan(q), 'wide_vendors_pa')
FROM (VALUES ('SELECT vendor_id, count(*), sum(amount) FROM wide_vendors WHERE amount >= 10 GROUP BY 1')) v(q);
SQL
) || bail "build a part preaggregate of many keys under a small budget"
check "parallel ranges fold many keys into one part summary" test "$out" = $'t\nt|t'

sql derived "ALTER ROLE postgres SET sift.async_maintenance = off" >/dev/null || bail "set role maintenance default"
out=$(sql derived <<'SQL'
BEGIN;
SET LOCAL sift.async_maintenance = on;
CREATE INDEX facts_background ON facts USING sift_preagg (vendor_id) INCLUDE (amount)
WITH (populate = 'async');
SET LOCAL sift.async_maintenance = off;
SELECT state, NOT EXISTS (
	SELECT FROM sift.health('facts_background') WHERE check_name = 'derived_building_starved')
FROM sift.status('facts_background');
SET LOCAL sift.async_maintenance = on;
COMMIT;
SQL
) || bail "schedule background population"
check "a local maintenance override leaves launcher health unchanged" test "$out" = 'building|t'
wait_for_ready() { [[ $(sql derived "SELECT state FROM sift.status('facts_background')") == ready ]]; }
check "the background launcher populates the derived index" wait_for wait_for_ready 15
