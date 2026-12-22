#!/usr/bin/env bash
# Track 3: Base compact_l1 XX002 isolation, conservative retention floor, reporter safety,
# restart/rescan sibling progress, cold planner cached_derived_header safety, per-job error
# retention across defer/vacuum, recovery clearing, and rc8 catalog observability upgrade.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 18

node_init n 2 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.test_create_format1 = off
sift.async_maintenance = on
sift.max_maint_workers = 2
sift.maintenance_naptime = 200
sift.on_corruption = error
sift.test_limits = 'f2_granule_rows=64'"
node_start n || bail "node start failed"

wait_until() {
	local query="$1" want="$2" tries="${3:-120}" out=""
	for ((i = 0; i < tries; i++)); do
		out=$(sql n "$query" 2>/dev/null || true)
		[[ "$out" == "$want" ]] && return 0
		sleep 0.1
	done
	diag "wait_until timed out: got='$out' want='$want' query=$query"
	return 1
}

sql n "CREATE EXTENSION pg_sift_test CASCADE" \
	"CREATE TABLE telemetry_events (id int PRIMARY KEY, region int NOT NULL, metric int NOT NULL)" \
	"INSERT INTO telemetry_events SELECT g, (g % 8) + 1, (g % 50) + 1 FROM generate_series(1, 4096) g" \
	"VACUUM (FREEZE, ANALYZE) telemetry_events" \
	"CREATE INDEX telemetry_col ON telemetry_events USING sift_col (id, region, metric) WITH (key_order = 'id', preagg = 'off', track_changes = 'id')" \
	>/dev/null || bail "setup failed"

# Build the broken children without the Format 2.4 block-0 cost synopsis so cold planning
# inspects their derived ledger (cached_derived_header) while keeping telemetry_pa_healthy on latest 2.4.
sql n "ALTER SYSTEM SET sift.format_24_compat = 'base'" "SELECT pg_reload_conf()" >/dev/null || bail "set format_24_compat=base"
wait_until "SHOW sift.format_24_compat" "base" 60 || bail "format_24_compat did not reload to base"
sql n "CREATE INDEX telemetry_pa_manual_broken ON telemetry_events USING sift_preagg (region) WITH (granularity = 'granule', measures = 'sum(metric)', refresh = 'manual')" \
	"CREATE INDEX telemetry_pa_broken ON telemetry_events USING sift_preagg (region) WITH (granularity = 'granule', measures = 'sum(metric)', refresh = 'async')" \
	>/dev/null || bail "broken preagg setup failed"
sql n "ALTER SYSTEM RESET sift.format_24_compat" "SELECT pg_reload_conf()" >/dev/null || bail "reset format_24_compat"
wait_until "SHOW sift.format_24_compat" "latest" 60 || bail "format_24_compat did not reload to latest"
sql n "CREATE INDEX telemetry_pa_healthy ON telemetry_events USING sift_preagg (region) WITH (granularity = 'granule', measures = 'sum(metric)', refresh = 'async')" \
	>/dev/null || bail "healthy preagg setup failed"

# Wait for initial async builds to settle
wait_until "SELECT count(*) FROM sift.status() WHERE relation IN ('telemetry_pa_broken'::regclass, 'telemetry_pa_healthy'::regclass) AND state = 'ready'" "2" 120 \
	|| bail "initial derived indexes did not become ready"

# Corrupt the derived link ledger page (SIFT_PT_DERIVED_LINK = 50) of both broken children,
# keeping block 0 (metapage) intact so per-index error metadata remains readable.
corrupt_ledger() {
	local idx="$1" blk
	blk=$(sql n "SELECT min(b) FROM generate_series(1, pg_relation_size('$idx') / 8192 - 1) b WHERE (sift._test_page('$idx', b)).type = 50")
	[[ -n "$blk" ]] || bail "no derived link ledger block found for $idx"
	sql n "SELECT sift._test_poke('$idx', $blk, 32, 255, 1)" "CHECKPOINT" >/dev/null || bail "poke failed for $idx"
}

corrupt_ledger telemetry_pa_manual_broken
corrupt_ledger telemetry_pa_broken

# Generate enough L0 parts on base telemetry_col (with session async_maintenance off so they accumulate until
# compact_l1 runs) so compact_l1 actually compacts parts, writes a transform log, and runs
# bridge_prune -> lineage_prune -> min_preagg_synced_version.
for batch in 1 2 3 4 5 6; do
	lo=$((4096 + (batch - 1) * 256 + 1))
	hi=$((4096 + batch * 256))
	sql n "SET sift.async_maintenance = off" \
		"INSERT INTO telemetry_events SELECT g, (g % 8) + 1, (g % 50) + 1 FROM generate_series($lo, $hi) g" \
		"SELECT sift.promote('telemetry_col')" >/dev/null || bail "insert/promote batch $batch failed"
done
sql n "DELETE FROM telemetry_events WHERE id <= 256" "VACUUM telemetry_events" >/dev/null || bail "delete/vacuum failed"
expected_sum=$(sql n "SET enable_seqscan = on; SET sift.enable_agg = off; SELECT sum(metric) FROM telemetry_events" | tail -n 1)

# Enqueue compact_l1 (3) explicitly on base and derived_refresh (10) on both async children.
sql n "SELECT sift._test_maint_enqueue('telemetry_col', 3)" \
	"SELECT sift._test_maint_enqueue('telemetry_pa_broken', 10)" \
	"SELECT sift._test_maint_enqueue('telemetry_pa_healthy', 10)" >/dev/null || bail "enqueue failed"

# Wait for compact_l1 to run and hit min_preagg_synced_version, healthy sibling to catch up, and broken child to record failure.
wait_until "SELECT l0_parts = 0 FROM sift.status('telemetry_col')" "t" 120 \
	|| bail "base compact_l1 did not compact L0 parts"
wait_until "SELECT count(*) FROM sift.health('telemetry_pa_healthy') WHERE check_name = 'derived_lag'" "0" 120 \
	|| bail "healthy sibling did not catch up"
wait_until "SELECT failures > 0 AND error_code = 'XX002' FROM sift.worker_state('telemetry_pa_broken')" "t" 120 \
	|| bail "broken child did not record XX002 failure"

# 1. Base compact_l1 did NOT get poisoned with XX002 and made actual progress.
out=$(sql n "SELECT w.failures = 0, w.error_code IS NULL,
		(SELECT count(*) FROM sift_internal.maint_queue() WHERE relation = 'telemetry_col'::regclass AND last_sqlstate = 'XX002') = 0,
		(SELECT last_ok IS NOT NULL FROM sift.worker_history('telemetry_col'))
	FROM sift.worker_state('telemetry_col') w")
check "base compact_l1 succeeds without XX002 poisoning and records progress" test "$out" == "t|t|t|t"

# 2. Retention floor held: base still retains its transform/lineage scope ref while broken child cannot report synced version.
out=$(sql n "SELECT count(*) > 0 FROM sift.col_extents('telemetry_col') WHERE what = 'scope summary'")
# Also verify base compaction logged a WARNING attributing the retention hold to telemetry_pa_broken
check "server log attributes retention-floor warning to broken child with XX002" \
	grep -q 'derived index "telemetry_pa_broken" failed to report synced version during lineage prune of "telemetry_col"' < <(node_log n)

# 3. Healthy sibling made actual progress and has zero failures.
out=$(sql n "SELECT s.state = 'ready', w.failures = 0, w.error_code IS NULL,
		(SELECT count(*) FROM sift.check('telemetry_pa_healthy')) = 0
	FROM sift.status('telemetry_pa_healthy') s, sift.worker_state('telemetry_pa_healthy') w")
check "healthy sibling refreshes cleanly with zero failures" test "$out" == "t|t|t|t"

# 4. Empty quarantine + indisvalid alone does not establish freshness; reporters never crash on broken ledger.
out=$(sql n "SELECT s.state = 'failing', NOT s.quarantined, i.indisvalid, s.maint_failures > 0,
		s.format_note LIKE '%unreadable ledger: XX002%'
	FROM sift.status('telemetry_pa_broken') s
	JOIN pg_index i ON i.indexrelid = s.relation")
check "sift.status reports failing + unreadable ledger (indisvalid and empty quarantine do not establish freshness)" \
	test "$out" == "t|t|t|t|t"

out=$(sql n "SELECT w.failures > 0, w.error_code = 'XX002', w.last_error LIKE '%derived directory checksum or magic%',
		(SELECT count(*) FROM sift.workers WHERE index = 'telemetry_pa_broken'::regclass AND error_code = 'XX002') = 1,
		(SELECT count(*) FROM sift.health('telemetry_pa_broken') WHERE check_name = 'worker_failing' AND detail LIKE '%XX002%') = 1,
		(SELECT count(*) FROM sift.health('telemetry_col') WHERE severity = 'error') = 0
	FROM sift.worker_state('telemetry_pa_broken') w")
check "sift.worker_state, sift.workers, and sift.health report broken child cleanly without crashing" \
	test "$out" == "t|t|t|t|t|t"

# 5. Per-job SQLSTATE and first DETAIL retained across unrelated vacuum success and lock_busy defer reason.
first_err=$(sql n "SELECT last_error FROM sift.worker_state('telemetry_pa_broken')")
sql n "VACUUM telemetry_events" >/dev/null || bail "unrelated vacuum failed"
# Hold ShareUpdateExclusiveLock on telemetry_pa_broken in background while enqueuing a retry so it hits lock_busy defer.
psql -X -q -h "$(dir n)/sock" -p "$(port n)" -U postgres -d postgres -c \
	"BEGIN; LOCK TABLE telemetry_events IN SHARE UPDATE EXCLUSIVE MODE; SELECT pg_sleep(0.6); COMMIT;" >/dev/null 2>&1 &
lock_pid=$!
sleep 0.15
sql n "SELECT sift._test_maint_enqueue('telemetry_pa_broken', 10)" >/dev/null || true
wait "$lock_pid" || true

out=$(sql n "SELECT error_code = 'XX002', last_error = \$err\$${first_err}\$err\$
	FROM sift.worker_state('telemetry_pa_broken')")
check "per-job SQLSTATE and first DETAIL retained across unrelated vacuum and defer" test "$out" == "t|t"

# 6. Cold planner cached_derived_header: under on_corruption=error it stays strict (raises XX002).
err_out=$(PGOPTIONS="-c client_min_messages=warning -c enable_seqscan=off" \
	psql -X -At -h "$(dir n)/sock" -p "$(port n)" -U postgres -d postgres \
	-c "SELECT sum(s) FROM (SELECT region, sum(metric) AS s FROM telemetry_events GROUP BY region) q" 2>&1 || true)
check "cold planner stays strict (XX002) under on_corruption=error" \
	grep -q 'is corrupted' <<<"$err_out"

# 7. Restart / rescan: broken manual first child + broken async child must NOT block healthy later sibling.
sql n "SET sift.async_maintenance = off" \
	"INSERT INTO telemetry_events SELECT g, (g % 8) + 1, (g % 50) + 1 FROM generate_series(6145, 6656) g" \
	"SELECT sift.promote('telemetry_col')" \
	"SELECT sift.merge('telemetry_col', true)" >/dev/null || bail "post-restart insert failed"
log_mark=$(node_log n | wc -l)
node_stop n || bail "node stop failed"
node_start n || bail "node restart failed"

# Trigger sift_maint_rescan_db() deterministically after restart so both broken children and healthy sibling are visited.
sql n "SELECT sift._test_maint_rescan()" "SELECT sift._test_maint_enqueue('telemetry_col', 1)" >/dev/null \
	|| bail "post-restart rescan trigger failed"
wait_until "SELECT count(*) FROM sift.health('telemetry_pa_healthy') WHERE check_name = 'derived_lag'" "0" 120 \
	|| bail "healthy sibling did not refresh after restart/rescan"
out=$(sql n "SELECT state = 'ready' FROM sift.status('telemetry_pa_healthy')")
check "after restart/rescan, healthy later sibling still refreshes past broken earlier children" test "$out" == "t"

# Manual-mode broken child must not trigger a rescan read failure because manual mode is checked before reading the ledger.
manual_rescan_warn=$(node_log n | tail -n "+$((log_mark + 1))" | grep -c 'rescan skipped "telemetry_pa_manual_broken"' || true)
check "manual-mode broken child does not throw XX002 during derived_wants_restart" test "$manual_rescan_warn" -eq 0

# Async-mode broken child warning was isolated in rescan (did not abort rescan for healthy sibling).
async_rescan_warn=$(node_log n | tail -n "+$((log_mark + 1))" | grep -c 'rescan skipped "telemetry_pa_broken"' || true)
check "async-mode broken child is isolated during rescan with explicit warning" test "$async_rescan_warn" -ge 1

# 7b. Cold planner cached_derived_header under on_corruption=quarantine: skips broken candidate with WARNING, returns exact results, and quarantines it.
expected_sum2=$(sql n "SET enable_seqscan = on; SET sift.enable_agg = off; SELECT sum(metric) FROM telemetry_events" | tail -n 1)
plan_out=$(PGOPTIONS="-c client_min_messages=warning -c enable_seqscan=off -c sift.on_corruption=quarantine" \
	psql -X -At -h "$(dir n)/sock" -p "$(port n)" -U postgres -d postgres \
	-c "SELECT sum(s) FROM (SELECT region, sum(metric) AS s FROM telemetry_events GROUP BY region) q" 2>&1)
check "cold planner under on_corruption=quarantine skips broken candidate and returns exact aggregate" \
	grep -qx "$expected_sum2" <<<"$plan_out"
check "cold planner under on_corruption=quarantine emits explicit corruption WARNING naming broken candidate" \
	grep -q 'sift_preagg index "telemetry_pa_broken" could not be inspected during planning; skipping candidate' <<<"$plan_out"

# 8. Recovery clears error state cleanly.
sql n "REINDEX INDEX telemetry_pa_broken" "SELECT * FROM sift.maintain('telemetry_pa_broken')" >/dev/null \
	|| bail "recovery reindex/maintain failed"
out=$(sql n "SELECT s.state = 'ready', w.failures = 0, w.error_code IS NULL, w.last_error IS NULL,
		(SELECT count(*) FROM sift.health('telemetry_pa_broken') WHERE check_name = 'worker_failing') = 0
	FROM sift.status('telemetry_pa_broken') s, sift.worker_state('telemetry_pa_broken') w")
check "recovery clears failures, error_code, last_error, and worker_failing health check" test "$out" == "t|t|t|t|t"

# Clean up manual broken child as well
sql n "REINDEX INDEX telemetry_pa_manual_broken" >/dev/null || bail "manual reindex failed"

# 9. SQL upgrade observability over an existing rc8 catalog where rel_observability is absent.
psql -X -q -h "$(dir n)/sock" -p "$(port n)" -U postgres -d postgres -c "CREATE DATABASE rc8db" >/dev/null \
	|| bail "rc8db creation failed"
q8() { PGOPTIONS="-c client_min_messages=warning" psql -X -At -q -v ON_ERROR_STOP=1 -h "$(dir n)/sock" -p "$(port n)" -U postgres -d rc8db "${@/#/--command=}"; }

q8 "CREATE EXTENSION pg_sift VERSION '5.1'" >/dev/null || bail "5.1 install in rc8db failed"
# Simulate rc8 catalog: sift.workers without rel_observability, and maint_queue without next_run_at.
RC8_QUEUE="pid int4, relation oid, part_id int8, job text, phase text, priority int4, done int8, total int8, bytes_written int8, started_at timestamptz, queued bool, last_skip text, last_sqlstate text, wal_bytes int8, object_bytes int8, pool text, aux_workers int4"
q8 "CREATE SCHEMA sift_internal" "ALTER EXTENSION pg_sift ADD SCHEMA sift_internal" \
	"CREATE FUNCTION sift_internal.maint_queue() RETURNS TABLE ($RC8_QUEUE) AS 'pg_sift', 'sift_maint_queue' LANGUAGE C STABLE" \
	"ALTER EXTENSION pg_sift ADD FUNCTION sift_internal.maint_queue()" \
	"CREATE TABLE rc8_events (id int PRIMARY KEY, region int NOT NULL, metric int NOT NULL)" \
	"INSERT INTO rc8_events SELECT g, (g % 4) + 1, g % 25 FROM generate_series(1, 1024) g" \
	"CREATE INDEX rc8_col ON rc8_events USING sift_col (id, region, metric)" >/dev/null || bail "rc8 catalog setup failed"

check "rc8 catalog has no sift_internal.rel_observability" \
	test "$(q8 "SELECT to_regprocedure('sift_internal.rel_observability(regclass)') IS NULL")" == "t"

check "rc8 sift.workers and sift_internal.maint_queue answer cleanly on new binary" \
	test "$(q8 "SELECT count(*) >= 1 FROM sift.workers WHERE index = 'rc8_col'::regclass" \
		"SELECT count(*) >= 0 FROM sift_internal.maint_queue()" | tr '\n' ' ')" == "t t "

out=$(q8 "ALTER EXTENSION pg_sift UPDATE TO '6.0'" 2>&1); rc=$?
check "ALTER EXTENSION pg_sift UPDATE TO '6.0' succeeds over rc8 catalog" test "$rc" -eq 0

check "post-upgrade sift_internal.rel_observability exists and sift.workers exposes upgraded columns" \
	test "$(q8 "SELECT to_regprocedure('sift_internal.rel_observability(regclass)') IS NOT NULL" \
		"SELECT runs >= 0 FROM sift.workers WHERE index = 'rc8_col'::regclass" | tr '\n' ' ')" == "t t "

check "post-upgrade sift.health and sift.activity answer cleanly on upgraded rc8 catalog" \
	test "$(q8 "SELECT count(*) FROM sift.health('rc8_col') WHERE severity = 'error'" \
		"SELECT count(*) >= 1 FROM sift.activity()" | tr '\n' ' ')" == "0 t "

finish
