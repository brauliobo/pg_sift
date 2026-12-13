#!/usr/bin/env bash
# tap: pooled
# Regression test for parallel sift_scope build memory bound across leader and workers:
# builds a parallel sift_scope index (max_parallel_maintenance_workers = 4,
# maintenance_work_mem = 16MB) on a multi-part F2 sift_col base with dims,
# binned map measures, partial filter (WHERE deleted_at IS NULL), and many-to-many
# pairs triggering heavy L1 flushes. Asserts every participant's peak memory stays
# bounded relative to its share (and combined peak stays bounded relative to
# maintenance_work_mem), and summary answers match exact SQL.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP Format 2 only'; exit 0; fi
[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }

plan 8
node_init spb 0 "autovacuum = off
sift.async_maintenance = off
sift.test_create_format1 = off
max_worker_processes = 12
max_parallel_workers = 6
max_parallel_maintenance_workers = 4
min_parallel_table_scan_size = 0
log_min_messages = debug1"
node_start spb || bail "start failed"

sql spb <<'SQL' >/dev/null || bail "fixture setup failed"
CREATE EXTENSION pg_sift_test CASCADE;
SET TimeZone = 'UTC';

CREATE TABLE entity_groups (
	entity_id int NOT NULL,
	group_id int NOT NULL,
	PRIMARY KEY (entity_id, group_id)
) WITH (autovacuum_enabled = false);

-- 250 entities across 250 groups, each entity in 12 groups (many-to-many -> heavy L1 flushes)
INSERT INTO entity_groups
SELECT e, 1 + ((e * 13 + k * 47) % 250)
FROM generate_series(1, 250) e, generate_series(0, 11) k
ON CONFLICT DO NOTHING;

CREATE TABLE facts (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	event_date date NOT NULL,
	deleted_at timestamptz,
	flag_a bool NOT NULL,
	kind_id int2 NOT NULL,
	status_id int2 NOT NULL,
	code text NOT NULL,
	region text NOT NULL,
	val1 float8 NOT NULL,
	val2 float8 NOT NULL,
	metrics jsonb NOT NULL
) WITH (autovacuum_enabled = false, parallel_workers = 4);

INSERT INTO facts
SELECT
	i,
	1 + ((i * 257) % 250),
	date '2023-01-01' + (((i * 13) % 18) || ' months')::interval + ((i % 25) || ' days')::interval,
	CASE WHEN i % 25 = 0 THEN timestamptz '2025-01-01 00:00:00+00' ELSE NULL END,
	(i % 2 = 0),
	(i % 8)::int2,
	(i % 16)::int2,
	'c' || lpad((i % 16)::text, 2, '0'),
	'r' || lpad((i % 16)::text, 2, '0'),
	((i % 50) + 1) * 0.5,
	((i % 40) + 1) * 0.25,
	jsonb_build_object(
		'm' || lpad((i % 8)::text, 2, '0'), ((i % 10) + 1)::float8,
		'm' || lpad(((i + 3) % 8)::text, 2, '0'), (((i * 3) % 10) + 1)::float8
	)
FROM generate_series(1, 30000) i;

VACUUM (FREEZE, ANALYZE) facts, entity_groups;

SET maintenance_work_mem = '32MB';
SET sift.test_limits = 'f2_granule_rows=64,rowbuf_rows=6000';
CREATE INDEX facts_base ON facts USING sift_col (
	id, entity_id, event_date, deleted_at, flag_a, kind_id, status_id, code, region, val1, val2, metrics
) WITH (
	key_order = 'id',
	paths = 'metrics.* float8',
	preagg = 'off'
);
RESET sift.test_limits;
SQL

nparts=$(sql spb "SELECT count(*) FROM sift.parts('facts_base')")
check "base sift_col has multiple parts (got $nparts)" test "${nparts:-0}" -ge 3

# Parallel sift_scope build under tight maintenance_work_mem = 16MB, pausing once on granule 0
# to inspect live build telemetry (mem_bytes, mem_budget, spills, temp_bytes) in sift.progress.
gate=6300
lookup_gate=$((gate + $(phase SIFT_F2_GATE_SCOPE_LOOKUP)))
tap_tx_hold spb lookup_gate "SELECT pg_advisory_lock($lookup_gate)"
sess_open spb build
sess_say build "\\set ON_ERROR_STOP on"
sess_say build "SET maintenance_work_mem = '16MB'; SET max_parallel_maintenance_workers = 4; SET min_parallel_table_scan_size = 0;" \
	"SET sift.test_limits = 'scope_build_mem_min=1048576'; SET sift.test_phase_gate = $gate;" \
	"CREATE INDEX CONCURRENTLY facts_scope ON facts USING sift_scope (entity_id, event_date)
	WITH (
		base = 'facts_base',
		pairs = 'entity_groups(entity_id, group_id)',
		dims = 'flag_a, kind_id, status_id, code, region',
		measures = 'val1, val2, metrics.*: [6.0, 8.0]'
	) WHERE (deleted_at IS NULL);" \
	"SELECT 'build_done';"

wait_for "[[ \$(sql spb \"SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND classid = 0 AND objid = $lookup_gate AND objsubid = 1 AND NOT granted\") -ge 1 ]]" 30 ||
	bail "build did not reach lookup gate"

prog_row=$(sql spb "SELECT job || '|' || (mem_bytes > 0) || '|' || (mem_budget > 0) || '|' || (spills IS NOT NULL AND spills >= 0) || '|' || (temp_bytes IS NOT NULL AND temp_bytes >= 0) FROM sift.progress WHERE index = 'facts_scope'::regclass")
diag "sift.progress live row: $prog_row"
check "sift.progress reports live mem_bytes, mem_budget, spills and temp_bytes during build ($prog_row)" \
	test "$prog_row" = "build|true|true|true|true"

tap_tx_release lookup_gate
sess_close build || bail "CREATE INDEX USING sift_scope failed"
check "sift.progress clears after build completes" test "$(sql spb "SELECT count(*) FROM sift.progress WHERE index = 'facts_scope'::regclass")" = 0

# Parse per-participant peak bytes and budget from server debug1 logs
participants=$(node_log spb | sed -n 's/.*id=\([0-9]*\) pid=\([0-9]*\) sift scope build: .*peak bytes = \([0-9]*\), budget = \([0-9]*\).*/\1 \2 \3 \4/p')
npart_logged=$(grep -c . <<<"$participants" || true)
check "parallel sift_scope build ran with >= 3 participants (got $npart_logged)" test "$npart_logged" -ge 3

max_peak=0
sum_peak=0
max_ratio_pct=0
budget_limit=$((16 * 1024 * 1024))
per_ok=true
while read -r id pid peak budget; do
	[[ -n $id ]] || continue
	ratio_pct=$(( peak * 100 / budget ))
	diag "participant id=$id pid=$pid peak=${peak}B budget=${budget}B (${ratio_pct}% of share)"
	(( peak > max_peak )) && max_peak=$peak
	(( sum_peak += peak ))
	(( ratio_pct > max_ratio_pct )) && max_ratio_pct=$ratio_pct
	(( peak <= budget * 11 / 10 )) || per_ok=false
done <<<"$participants"
diag "total_peak=${sum_peak}B (mwm=${budget_limit}B, max_participant=${max_ratio_pct}% of share)"

check "each participant peak stays within 1.1x its share (max=${max_ratio_pct}%)" test "$per_ok" = true
check "combined peak across participants stays within maintenance_work_mem (${sum_peak}B <= ${budget_limit}B)" \
	test "$sum_peak" -le "$budget_limit"

# Summary answers must match exact SQL and pass sift.check
parity_ok=$(sql spb <<'SQL'
SET TimeZone = 'UTC';
SET max_parallel_workers_per_gather = 0;
SET jit = off;
CREATE FUNCTION pg_temp.same_rows(q text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE a jsonb; b jsonb;
BEGIN
	EXECUTE 'SELECT coalesce(jsonb_agg(to_jsonb(r) ORDER BY to_jsonb(r)::text), ''[]''::jsonb) FROM (' || q || ') r' INTO a;
	SET LOCAL sift.enable_agg = off;
	SET LOCAL sift.enable_col_scan = off;
	SET LOCAL enable_indexscan = off;
	SET LOCAL enable_bitmapscan = off;
	SET LOCAL enable_indexonlyscan = off;
	EXECUTE 'SELECT coalesce(jsonb_agg(to_jsonb(r) ORDER BY to_jsonb(r)::text), ''[]''::jsonb) FROM (' || q || ') r' INTO b;
	RETURN a IS NOT DISTINCT FROM b;
END $$;
SELECT
	pg_temp.same_rows(
		'SELECT f.flag_a, count(*), sum(f.val1), sum((f.metrics->>''m00'')::float8), count(*) FILTER (WHERE (f.metrics->>''m00'')::float8 >= 8.0) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE f.deleted_at IS NULL AND g.group_id = 7 GROUP BY f.flag_a ORDER BY f.flag_a'
	)
	AND pg_temp.same_rows(
		'SELECT date_trunc(''month'', f.event_date) AS mo, count(*), sum(f.val2), sum((f.metrics->>''m03'')::float8) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE f.deleted_at IS NULL AND g.group_id = 11 GROUP BY 1 ORDER BY 1'
	)
	AND pg_temp.same_rows(
		'SELECT g.group_id, count(*), sum(f.val1) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE f.deleted_at IS NULL AND g.group_id IN (1, 15, 42, 99) GROUP BY 1 ORDER BY 1'
	);
SQL
)
check "summary queries match exact SQL" test "$(tail -n 1 <<<"$parity_ok")" = t
check "sift.check('facts_scope') reports 0 problems" test "$(sql spb "SELECT count(*) FROM sift.check('facts_scope')")" = 0

finish
