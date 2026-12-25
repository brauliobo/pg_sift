#!/usr/bin/env bash
# tap: pooled
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

# More keys keep the packed summary large at the same scale of fact rows.
GROUPS_N=$(knob SIFT_SCOPE_SEEK_KEYS 24576 24576)
ROWS_PER_KEY=$(knob SIFT_SCOPE_SEEK_ROWS_PER_KEY 64 22)
DELETED_EVERY=$(knob SIFT_SCOPE_SEEK_DELETED_EVERY 31 11)
KEY=$((GROUPS_N / 2))
done_testing
node_init pg 0 "autovacuum = off
sift.test_create_format1 = off
sift.async_maintenance = off
sift.backend_cache_kb = '1MB'"
node_start pg || bail "start failed"
sql pg <<SQL || bail "setup failed"
CREATE EXTENSION pg_sift_test CASCADE;
CREATE TABLE group_entities (entity_id int NOT NULL, group_id int NOT NULL, deleted_at date);
INSERT INTO group_entities SELECT i, i FROM generate_series(1,$GROUPS_N) i;
CREATE UNIQUE INDEX group_entities_active ON group_entities (group_id, entity_id) WHERE deleted_at IS NULL;
CREATE INDEX group_entities_journal ON group_entities USING sift_col (entity_id, group_id) WITH (track_changes = 'ctid');

CREATE TABLE events (id int PRIMARY KEY, entity_id int NOT NULL, event_date date NOT NULL, metric int NOT NULL, deleted_at date);
INSERT INTO events
SELECT (i - 1) * $ROWS_PER_KEY + j, i, DATE '2025-01-01' + (j * 17 + i) % 365, hashint4((i - 1) * $ROWS_PER_KEY + j),
       CASE WHEN j % $DELETED_EVERY = 0 THEN CURRENT_DATE END
FROM generate_series(1,$GROUPS_N) i CROSS JOIN generate_series(1,$ROWS_PER_KEY) j;
SET maintenance_work_mem = '64MB';
CREATE INDEX events_scope ON events USING sift_col (id, entity_id, event_date, metric, deleted_at)
WITH (key_order = 'entity_id, event_date',
      scope = 'group_id: entity_id -> group_entities(entity_id, group_id) using group_entities_active');
VACUUM (FREEZE, ANALYZE) group_entities, events;

CREATE FUNCTION peak_kb() RETURNS int LANGUAGE sql AS \$\$
	WITH hwm AS (
		SELECT (regexp_match(pg_read_file('/proc/self/status', 0, 65536, true), 'VmHWM:\s+(\d+)'))[1]::int AS kb
	),
	so AS (
		SELECT coalesce(sum((regexp_match(b, 'Rss:\s+(\d+)'))[1]::int), 0) AS kb
		FROM regexp_split_to_table(pg_read_file('/proc/self/smaps', 0, 2000000, true), E'\n(?=[0-9a-f]+-[0-9a-f]+ )') b
		WHERE split_part(b, E'\n', 1) LIKE '%pg_sift%'
	)
	SELECT hwm.kb - so.kb FROM hwm, so
\$\$;

CREATE FUNCTION measure(query text, OUT provider text, OUT source text, OUT buffers int, OUT milliseconds numeric, OUT rss_kb int)
LANGUAGE plpgsql AS \$\$
DECLARE
	p jsonb;
	before_kb int := peak_kb();
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, COSTS OFF, TIMING OFF, FORMAT JSON) ' || query INTO p;
	rss_kb := peak_kb() - before_kb;
	provider := jsonb_path_query_first(p, '\$.**."Custom Plan Provider"') #>> '{}';
	source := jsonb_path_query_first(p, '\$.**."Scope Source"') #>> '{}';
	buffers := (p->0->'Plan'->>'Shared Hit Blocks')::int + (p->0->'Plan'->>'Shared Read Blocks')::int;
	milliseconds := (p->0->>'Execution Time')::numeric;
END \$\$;
SQL

settings="SET max_parallel_workers_per_gather = 0; SET jit = off"
on="$settings; SET sift.enable_agg = on; SET sift.enable_col_scan = on; SET sift.agg_force = on; SET seq_page_cost = 1000; SET random_page_cost = 1000; SET temp_file_limit = 0"
off="$settings; SET sift.enable_agg = off; SET sift.enable_col_scan = off"
joined="FROM events e JOIN group_entities g USING (entity_id) WHERE g.deleted_at IS NULL AND e.deleted_at IS NULL"
keyed="$joined AND g.group_id = $KEY"
member="SELECT count(*), sum(abs(e.metric::bigint)) $keyed"
filtered="SELECT count(*), sum(e.metric) $keyed AND e.metric > -1"
summary="SELECT count(*) $keyed"
monthly="SELECT count(*), sum(e.metric) $keyed AND e.event_date >= DATE '2025-05-01' AND e.event_date < DATE '2025-06-01'"
latest="SELECT id, event_date $keyed ORDER BY event_date DESC NULLS LAST LIMIT 12"
grouped="SELECT g.group_id, count(*) $joined GROUP BY g.group_id"
temp_before=$(sql pg "SELECT temp_files FROM pg_stat_database WHERE datname = current_database()") || bail "temp stats failed"

stats=$(sql pg "SELECT bytes, nkeys FROM sift.scope_stats('events_scope')") || bail "scope stats failed"
IFS='|' read -r bytes keys <<<"$stats"
diag "summary bytes=$bytes keys=$keys"
check "the scope summary spans thousands of keys and at least 2 MiB" test "$((bytes >= 2 * 1024 * 1024 && keys >= 2000))" = 1

same() {
	local actual expected
	actual=$(sql pg "$on" "SELECT md5(coalesce(string_agg(t::text, '|' ORDER BY t::text), '')) FROM ($1) t") &&
	expected=$(sql pg "$off" "SELECT md5(coalesce(string_agg(t::text, '|' ORDER BY t::text), '')) FROM ($1) t") &&
	[[ $actual == "$expected" ]]
}

bounded() {
	local label=$1 query=$2 want=$3 route=$4 got
	got=$(sql pg "LOAD 'pg_sift'" "$on" "SELECT * FROM measure(\$q\$$query\$q\$)") || return 1
	diag "$label | $got"
	awk -F'|' -v want="$want" -v route="$route" -v pages="$((bytes / 8192))" '
		$1 == want && $2 == route && $3 > 0 && $3 < pages / 8 && $3 <= 450 && ($5 == "" || $5 <= 32768) { pass = 1 }
		END { exit !pass }
	' <<<"$got"
}

check "the member scan reads a small fraction of the summary" bounded member "$member" "Sift Scope Scan" "Member scan"
check "the filtered scan reads a small fraction of the summary" bounded filtered "$filtered" "Sift Scope Scan" "Member scan"
check "the count reads a small fraction of the summary" bounded count "$summary" "Sift Scope Summary" "Stored summary"
check "the month count and sum read a small fraction of the summary" bounded month "$monthly" "Sift Scope Summary" "Stored summary"
check "the latest rows read a small fraction of the summary" bounded latest "$latest" "Sift Scope Summary" "Stored Top-N"
check "the keyed reads wrote no temporary files" test "$(sql pg "SELECT temp_files FROM pg_stat_database WHERE datname = current_database()")" = "$temp_before"
for query in member filtered summary monthly latest grouped; do
	check "$query matches the heap" same "${!query}"
done

sql pg <<SQL || bail "edits failed"
INSERT INTO events VALUES ($((GROUPS_N * ROWS_PER_KEY + 1)), $KEY, DATE '2025-05-10', 17, NULL);
DELETE FROM events WHERE id = ($KEY - 1) * $ROWS_PER_KEY + 2;
UPDATE events SET deleted_at = CURRENT_DATE WHERE id = ($KEY - 1) * $ROWS_PER_KEY + 3;
UPDATE group_entities SET deleted_at = CURRENT_DATE WHERE entity_id = $KEY;
INSERT INTO group_entities VALUES ($((GROUPS_N + 1)), $KEY, NULL);
SQL
for query in filtered summary monthly latest; do
	check "$query matches the heap after row and pair edits" same "${!query}"
done

sql pg "VACUUM (FREEZE, ANALYZE) group_entities, events" "SELECT sift.maintain('events_scope')" >/dev/null || bail "maintenance failed"
check "the maintained scope index verifies" test "$(sql pg "SELECT count(*) FROM sift.check('events_scope', true, 50)")" = 0
check "the maintained scope groups match the heap" same "$grouped"
check "the keyed summary matches after maintenance" same "$summary"

finish
