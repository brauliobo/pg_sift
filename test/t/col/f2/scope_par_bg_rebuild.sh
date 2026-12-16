#!/usr/bin/env bash
# Paced parallel background rebuilds for standalone sift_scope indexes (including
# scalar + shredded JSONB map measures):
#   1. Background maintenance worker rebuilds a standalone sift_scope index with
#      scalar + map measures in parallel when max_parallel_maintenance_workers > 0
#      and sift.max_maint_workers > 0; verifies parallel worker engagement > 0,
#      Stored summary plan, exact EXCEPT ALL parity against heap, sift.check = 0,
#      and clean pg_ls_tmpdir().
#   2. Async initial build (populate = 'async') of a standalone sift_scope index
#      with scalar + map measures also engages parallel workers cleanly.
#   3. Setting max_parallel_maintenance_workers = 0 falls back cleanly to serial
#      background rebuilds (0 new parallel launches) with exact EXCEPT ALL parity
#      and sift.check = 0.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then
	echo '1..0 # SKIP needs Format 2 and pg_sift_test'
	exit 0
fi

plan 18

node_init spb 1 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.async_maintenance = off
sift.maintenance_naptime = 200
sift.max_maint_workers = 2
sift.test_create_format1 = off
max_worker_processes = 12
max_parallel_workers = 8
max_parallel_maintenance_workers = 2
max_parallel_workers_per_gather = 2
maintenance_work_mem = '64MB'
log_min_messages = debug1
log_line_prefix = '%b %a [%p] '"
node_start spb || bail "start failed"
D=$(dir spb)
LOG="$D/postgres.log"

psql_fresh() {
	PGOPTIONS="-c client_min_messages=warning" psql -X -At -q -v ON_ERROR_STOP=1 \
		-h "$(node_sock spb)" -p "$(port spb)" -U postgres -d "$(node_db spb)" "$@"
}

sql spb "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "extension failed"

# Seed multi-part base sift_col index with scalar + shredded JSONB map measures,
# plus standalone sift_scope index built serially first so background rebuilds are isolated.
psql_fresh <<'SQL' >/dev/null || bail "fixture setup failed"
SET TimeZone = 'UTC';
SET jit = off;
SET maintenance_work_mem = '64MB';
SET max_parallel_maintenance_workers = 0;
SET sift.test_limits = 'f2_granule_rows=256';

CREATE TABLE links (
	member_id int NOT NULL,
	group_id int NOT NULL,
	PRIMARY KEY (member_id, group_id)
) WITH (autovacuum_enabled = false);
CREATE INDEX links_journal ON links USING sift_col (member_id, group_id)
	WITH (track_changes = 'ctid');

INSERT INTO links
SELECT m, 1 + ((m - 1) / 8)
FROM generate_series(1, 256) m;

CREATE TABLE facts (
	id int NOT NULL,
	member_id int NOT NULL,
	event_day date NOT NULL,
	kind int2 NOT NULL,
	score float8 NOT NULL,
	metrics jsonb NOT NULL
) WITH (autovacuum_enabled = false);

CREATE INDEX facts_base ON facts
	USING sift_col (id, member_id, event_day, kind, score, metrics)
	WITH (
		key_order = 'member_id, event_day',
		paths = 'metrics.* float8',
		preagg = 'off',
		track_changes = 'ctid'
	);

SELECT sift._test_f2_split_many('facts_base', 1, NULL, 3, 64);

INSERT INTO facts
SELECT
	i,
	1 + ((i * 37) % 256),
	date '2025-01-01' + (i % 120),
	(i % 4)::int2,
	((i % 25) + 1) * 0.5,
	jsonb_build_object(
		'k1', 4.0 + (i % 7) * 1.0,
		'k2', 3.0 + ((i * 3) % 8) * 1.0
	) || CASE WHEN i % 3 <> 0 THEN jsonb_build_object('k3', 5.0 + (i % 6) * 0.5) ELSE '{}'::jsonb END
FROM generate_series(1, 8192) i;

VACUUM (FREEZE, ANALYZE) facts, links;

CREATE INDEX facts_scope ON facts
	USING sift_scope (member_id, event_day)
	WITH (
		base = 'facts_base',
		pairs = 'links(member_id, group_id)',
		dims = 'kind',
		measures = 'score, metrics.*: [6.0, 8.0]',
		refresh = 'async'
	);
SQL

scope_gen() {
	local idx=$1
	psql_fresh -c "SELECT coalesce(max(part_gen), 0) FROM sift.parts('$idx')"
}

verify_parity() {
	local label=$1 idx=$2 diff_cnt plan_ok
	diff_cnt=$(psql_fresh <<'SQL'
SET TimeZone = 'UTC';
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET sift.agg_force = on;

SET sift.enable_agg = on;
CREATE TEMP TABLE got_whole AS
SELECT
	l.group_id,
	count(*) AS c,
	round(sum(f.score)::numeric, 2) AS s_score,
	round(sum((f.metrics->>'k1')::float8)::numeric, 2) AS s_k1,
	round(sum((f.metrics->>'k2')::float8)::numeric, 2) AS s_k2,
	count((f.metrics->>'k3')::float8) AS c_k3,
	round(sum((f.metrics->>'k3')::float8)::numeric, 2) AS s_k3
FROM facts f JOIN links l ON l.member_id = f.member_id
WHERE l.group_id IN (1, 5, 12, 24, 32)
GROUP BY l.group_id;

CREATE TEMP TABLE got_monthly AS
SELECT
	l.group_id,
	date_trunc('month', f.event_day) AS mo,
	f.kind,
	count(*) AS c,
	round(sum(f.score)::numeric, 2) AS s_score,
	round(sum((f.metrics->>'k1')::float8)::numeric, 2) AS s_k1,
	count(*) FILTER (WHERE (f.metrics->>'k1')::float8 >= 8.0) AS hi_k1
FROM facts f JOIN links l ON l.member_id = f.member_id
WHERE l.group_id IN (1, 10, 20)
GROUP BY 1, 2, 3;

SET sift.enable_agg = off;
SET sift.enable_col_scan = off;
SET enable_indexscan = off;
SET enable_bitmapscan = off;
SET enable_indexonlyscan = off;

CREATE TEMP TABLE want_whole AS
SELECT
	l.group_id,
	count(*) AS c,
	round(sum(f.score)::numeric, 2) AS s_score,
	round(sum((f.metrics->>'k1')::float8)::numeric, 2) AS s_k1,
	round(sum((f.metrics->>'k2')::float8)::numeric, 2) AS s_k2,
	count((f.metrics->>'k3')::float8) AS c_k3,
	round(sum((f.metrics->>'k3')::float8)::numeric, 2) AS s_k3
FROM facts f JOIN links l ON l.member_id = f.member_id
WHERE l.group_id IN (1, 5, 12, 24, 32)
GROUP BY l.group_id;

CREATE TEMP TABLE want_monthly AS
SELECT
	l.group_id,
	date_trunc('month', f.event_day) AS mo,
	f.kind,
	count(*) AS c,
	round(sum(f.score)::numeric, 2) AS s_score,
	round(sum((f.metrics->>'k1')::float8)::numeric, 2) AS s_k1,
	count(*) FILTER (WHERE (f.metrics->>'k1')::float8 >= 8.0) AS hi_k1
FROM facts f JOIN links l ON l.member_id = f.member_id
WHERE l.group_id IN (1, 10, 20)
GROUP BY 1, 2, 3;

SELECT
	(SELECT count(*) FROM (TABLE got_whole EXCEPT ALL TABLE want_whole) a) +
	(SELECT count(*) FROM (TABLE want_whole EXCEPT ALL TABLE got_whole) b) +
	(SELECT count(*) FROM (TABLE got_monthly EXCEPT ALL TABLE want_monthly) c) +
	(SELECT count(*) FROM (TABLE want_monthly EXCEPT ALL TABLE got_monthly) d);
SQL
)
	plan_ok=$(psql_fresh <<'SQL'
SET TimeZone = 'UTC';
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET sift.agg_force = on;
SET sift.enable_agg = on;
DO $$
DECLARE j jsonb;
BEGIN
	EXECUTE $q$EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, FORMAT JSON)
		SELECT l.group_id, count(*), sum(f.score), sum((f.metrics->>'k1')::float8)
		FROM facts f JOIN links l ON l.member_id = f.member_id
		WHERE l.group_id = 1
		GROUP BY l.group_id$q$ INTO j;
	IF NOT (jsonb_path_exists(j, '$.**."Scope Source" ? (@ == "Stored summary")')
		AND NOT jsonb_path_exists(j, '$.**."Scope Fallback"')) THEN
		RAISE EXCEPTION 'expected Stored summary without fallback: %', j;
	END IF;
END $$;
SELECT 'ok';
SQL
)
	check "$label ($idx): 0 EXCEPT ALL diffs vs heap and Stored summary active (diff=${diff_cnt:-err} plan=${plan_ok:-err})" \
		test "${diff_cnt:-1}" = "0" -a "${plan_ok:-}" = "ok"
}

rotate_links() {
	local shift=$1
	psql_fresh <<SQL >/dev/null || bail "rotate_links $shift failed"
TRUNCATE links;
INSERT INTO links
SELECT m, 1 + ((((m - 1) / 8) + $shift) % 32)
FROM generate_series(1, 256) m;
SQL
}

par_launches_for() {
	local idx=$1
	grep -cE "^sift maintenance .*building sift_scope index \"$idx\" with [1-9][0-9]* parallel workers" "$LOG" || true
}

pg_helper_launches() {
	grep -cE '^sift maintenance .*sift test: launched [1-9][0-9]* PG parallel helpers' "$LOG" || true
}

# Enable async maintenance background workers.
sql spb "ALTER SYSTEM SET sift.async_maintenance = on" "SELECT pg_reload_conf()" >/dev/null || bail "enable async_maintenance failed"
wait_for "[[ \$(sql spb 'SHOW sift.async_maintenance') == on ]]" 15 || bail "async_maintenance reload timed out"

# ============================================================================
# Part 1: Parallel background rebuild of sift_scope with scalar + map measures
# ============================================================================
gen_before=$(scope_gen facts_scope)
par_before=$(par_launches_for facts_scope)
helpers_before=$(pg_helper_launches)

rotate_links 1
sql spb "SELECT sift._test_maint_enqueue('facts_scope'::regclass::oid, 10)" >/dev/null || bail "enqueue facts_scope failed"

wait_for "[[ \$(scope_gen facts_scope) -gt $gen_before && \$(sql spb 'SELECT pending FROM sift._test_maint_stats()') == 0 ]]" 30 \
	|| bail "facts_scope background rebuild did not complete"

gen_after=$(scope_gen facts_scope)
par_after=$(par_launches_for facts_scope)
helpers_after=$(pg_helper_launches)
par_delta=$((par_after - par_before))
helpers_delta=$((helpers_after - helpers_before))
diag "Part 1 (bg parallel rebuild w/ maps): gen $gen_before -> $gen_after, par_launches=$par_delta, pg_helpers=$helpers_delta"

check "Part 1: background rebuild published new facts_scope summary ($gen_before -> $gen_after)" \
	test "$gen_after" -gt "$gen_before"
check "Part 1: background rebuild engaged parallel workers (launches=$par_delta > 0)" \
	test "$par_delta" -ge 1
check "Part 1: PG parallel helpers launched by maintenance worker (helpers=$helpers_delta > 0)" \
	test "$helpers_delta" -ge 1
verify_parity "Part 1" facts_scope
check "Part 1: sift.check('facts_scope', true) = 0" \
	test "$(sql spb "SELECT count(*) FROM sift.check('facts_scope', true)")" = "0"
check "Part 1: pg_ls_tmpdir() = 0" \
	test "$(sql spb "SELECT count(*) FROM pg_ls_tmpdir()")" = "0"

# ============================================================================
# Part 2: Parallel async initial build (populate = 'async') with map measures
# ============================================================================
async_par_before=$(par_launches_for facts_scope_async)
psql_fresh <<'SQL' >/dev/null || bail "create facts_scope_async failed"
CREATE INDEX facts_scope_async ON facts
	USING sift_scope (member_id, event_day)
	WITH (
		base = 'facts_base',
		pairs = 'links(member_id, group_id)',
		dims = 'kind',
		measures = 'score, metrics.*: [6.0, 8.0]',
		refresh = 'async',
		populate = 'async'
	);
SQL

wait_for "[[ \$(scope_gen facts_scope_async) -gt 0 && \$(sql spb 'SELECT pending FROM sift._test_maint_stats()') == 0 ]]" 30 \
	|| bail "facts_scope_async initial background build did not complete"

async_gen=$(scope_gen facts_scope_async)
async_par_after=$(par_launches_for facts_scope_async)
async_par_delta=$((async_par_after - async_par_before))
diag "Part 2 (async initial build w/ maps): gen=$async_gen, par_launches=$async_par_delta"

check "Part 2: async initial build populated facts_scope_async (gen=$async_gen > 0)" \
	test "$async_gen" -gt 0
check "Part 2: async initial build engaged parallel workers (launches=$async_par_delta > 0)" \
	test "$async_par_delta" -ge 1
check "Part 2: sift.check('facts_scope_async', true) = 0" \
	test "$(sql spb "SELECT count(*) FROM sift.check('facts_scope_async', true)")" = "0"
verify_parity "Part 2" facts_scope_async

sql spb "DROP INDEX facts_scope_async" >/dev/null || bail "drop facts_scope_async failed"

# ============================================================================
# Part 3: Clean serial fallback when max_parallel_maintenance_workers = 0
# ============================================================================
sql spb "ALTER SYSTEM SET max_parallel_maintenance_workers = 0" "SELECT pg_reload_conf()" >/dev/null \
	|| bail "disable max_parallel_maintenance_workers failed"
wait_for "[[ \$(sql spb 'SHOW max_parallel_maintenance_workers') == 0 ]]" 15 \
	|| bail "max_parallel_maintenance_workers reload timed out"

ser_gen_before=$(scope_gen facts_scope)
ser_par_before=$(par_launches_for facts_scope)
ser_helpers_before=$(pg_helper_launches)

rotate_links 2
sql spb "SELECT sift._test_maint_enqueue('facts_scope'::regclass::oid, 10)" >/dev/null || bail "enqueue serial facts_scope failed"

wait_for "[[ \$(scope_gen facts_scope) -gt $ser_gen_before && \$(sql spb 'SELECT pending FROM sift._test_maint_stats()') == 0 ]]" 30 \
	|| bail "facts_scope serial background rebuild did not complete"

ser_gen_after=$(scope_gen facts_scope)
ser_par_after=$(par_launches_for facts_scope)
ser_helpers_after=$(pg_helper_launches)
ser_par_delta=$((ser_par_after - ser_par_before))
ser_helpers_delta=$((ser_helpers_after - ser_helpers_before))
diag "Part 3 (serial fallback): gen $ser_gen_before -> $ser_gen_after, par_launches=$ser_par_delta, pg_helpers=$ser_helpers_delta"

check "Part 3: serial fallback published new facts_scope summary ($ser_gen_before -> $ser_gen_after)" \
	test "$ser_gen_after" -gt "$ser_gen_before"
check "Part 3: serial fallback launched 0 parallel scope builds (launches=$ser_par_delta)" \
	test "$ser_par_delta" -eq 0
check "Part 3: serial fallback launched 0 PG parallel helpers (helpers=$ser_helpers_delta)" \
	test "$ser_helpers_delta" -eq 0
verify_parity "Part 3" facts_scope
check "Part 3: sift.check('facts_scope', true) = 0" \
	test "$(sql spb "SELECT count(*) FROM sift.check('facts_scope', true)")" = "0"
check "Part 3: pg_ls_tmpdir() = 0" \
	test "$(sql spb "SELECT count(*) FROM pg_ls_tmpdir()")" = "0"

# ============================================================================
# Part 4: Clean cluster stop and zero log errors
# ============================================================================
t_stop=$SECONDS
node_stop spb
stop_rc=$?
stop_s=$((SECONDS - t_stop))
check "Part 4: clean pg_ctl -m fast stop (rc=$stop_rc, ${stop_s}s)" \
	test "$stop_rc" -eq 0 -a "$stop_s" -lt 30

err_lines=$(grep -cE '^(ERROR|FATAL|PANIC|TRAP|WARNING):|ERROR:.*parallel|failed to join|AddressSanitizer|LeakSanitizer' "$LOG" || true)
check "Part 4: zero error/warning/crash lines in postgres.log (got $err_lines)" \
	test "$err_lines" -eq 0

finish
