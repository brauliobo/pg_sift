#!/usr/bin/env bash
# Maintenance outcome classification and isolation:
#   1. Transient operational outcomes (lock_busy, dep_quarantined) defer cleanly without
#      incrementing failures, escalating failure backoff, or marking healthy indexes 'failing'.
#   2. Derived vacuum cleanup protects metapage reads on a damaged child so base VACUUM
#      completes cleanly while emitting a warning and preserving healthy siblings.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 9

node_init n 2 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.test_create_format1 = off
sift.async_maintenance = on
sift.max_maint_workers = 2
sift.maintenance_naptime = 200
sift.on_corruption = quarantine
sift.test_limits = 'f2_granule_rows=64'"
node_start n || bail "node start failed"

D=$(dir n)

sql n "CREATE EXTENSION pg_sift_test CASCADE" \
	"CREATE TABLE metrics (id int PRIMARY KEY, bucket int NOT NULL, val int NOT NULL)" \
	"INSERT INTO metrics SELECT g, (g % 8) + 1, (g % 50) + 1 FROM generate_series(1, 2048) g" \
	"VACUUM (FREEZE, ANALYZE) metrics" \
	"CREATE INDEX metrics_col ON metrics USING sift_col (id, bucket, val) WITH (key_order = 'id', preagg = 'off')" \
	"CREATE INDEX metrics_pa_a ON metrics USING sift_preagg (bucket) WITH (granularity = 'granule', measures = 'sum(val)', refresh = 'async')" \
	"CREATE INDEX metrics_pa_b ON metrics USING sift_preagg (bucket) WITH (granularity = 'granule', measures = 'sum(val)', refresh = 'async')" \
	>/dev/null || bail "setup failed"

pa_ready() { [[ $(sql n "SELECT count(*) FROM sift.status() WHERE relation IN ('metrics_pa_a'::regclass, 'metrics_pa_b'::regclass) AND state = 'ready'") == 2 ]]; }
wait_for pa_ready 30 || bail "initial derived indexes did not become ready"

# 1. Transient lock_busy deferral: hold ShareUpdateExclusiveLock on base table while enqueuing refresh + compact.
sess_open n lock_h
sess_say lock_h "BEGIN; LOCK TABLE metrics IN SHARE UPDATE EXCLUSIVE MODE; \\echo @@locked"
wait_for "grep -qx '@@locked' '$D/lock_h.out'" 15 || bail "lock holder did not acquire lock"

sql n "SELECT sift._test_maint_enqueue('metrics_col', 3)" \
	"SELECT sift._test_maint_enqueue('metrics_pa_a', 10)" >/dev/null || bail "enqueue under lock failed"

saw_lock_busy() { [[ $(sql n "SELECT count(*) FROM sift_internal.maint_queue() WHERE relation = 'metrics_col'::regclass AND last_skip = 'lock_busy'") -ge 1 ]]; }
check "lock contention records last_skip = lock_busy" wait_for saw_lock_busy 20

out=$(sql n "SELECT s.state <> 'failing', w.failures = 0, w.error_code IS NULL, w.last_error IS NULL,
		(SELECT failures = 0 FROM sift.workers WHERE index = 'metrics_col'::regclass)
	FROM sift.status('metrics_col') s, sift.worker_state('metrics_col') w")
check "lock_busy does not increment failures or mark base index failing" test "$out" == "t|t|t|t|t"

sess_say lock_h "COMMIT;"
sess_close lock_h

queue_drained() { [[ $(sql n "SELECT count(*) FROM sift_internal.maint_queue() WHERE relation IN ('metrics_col'::regclass, 'metrics_pa_a'::regclass)") == 0 ]]; }
wait_for queue_drained 30 || bail "queue did not drain after lock release"

# 2. Transient dep_quarantined deferral: quarantine base index metrics_col and enqueue derived refresh on metrics_pa_a.
sql n "SET sift.async_maintenance = off" \
	"SELECT sift._test_poke('metrics_col', min(first_block), 8176, 9, 2) FROM sift.col_extents('metrics_col') WHERE what IN ('segment extent', 'part')" >/dev/null || bail "poke base failed"
sql n "SET sift.async_maintenance = off" "SET enable_seqscan = off" "SELECT count(*) FROM metrics WHERE val = 10" >/dev/null 2>&1 || true
base_quar() { [[ $(sql n "SELECT quarantined FROM sift.status('metrics_col')") == t ]]; }
wait_for base_quar 20 || bail "base index was not quarantined"

sql n "SELECT sift._test_maint_enqueue('metrics_pa_a', 10)" >/dev/null || bail "enqueue derived under quarantined base failed"
saw_dep_quar() { [[ $(sql n "SELECT count(*) FROM sift_internal.maint_queue() WHERE relation = 'metrics_pa_a'::regclass AND last_skip = 'dep_quarantined'") -ge 1 ]]; }
check "quarantined base records last_skip = dep_quarantined on derived refresh" wait_for saw_dep_quar 20

out=$(sql n "SELECT s.state <> 'failing', w.failures = 0, w.error_code IS NULL, w.last_error IS NULL,
		(SELECT failures = 0 FROM sift.workers WHERE index = 'metrics_pa_a'::regclass)
	FROM sift.status('metrics_pa_a') s, sift.worker_state('metrics_pa_a') w")
check "dep_quarantined does not increment failures or mark derived index failing" test "$out" == "t|t|t|t|t"

# Recover base index and verify derived index drains back to ready with 0 failures.
sql n "REINDEX INDEX metrics_col" >/dev/null || bail "reindex base failed"
sql n "SELECT sift._test_maint_enqueue('metrics_pa_a', 10)" >/dev/null || bail "re-enqueue derived failed"
wait_for queue_drained 30 || bail "derived refresh did not drain after base recovery"
out=$(sql n "SELECT s.state = 'ready', w.failures = 0 FROM sift.status('metrics_pa_a') s, sift.worker_state('metrics_pa_a') w")
check "derived index recovers cleanly to ready with zero failures after base reindex" test "$out" == "t|t"

# 3. Derived vacuum cleanup isolation: corrupt block 0 (metapage) of metrics_pa_b and run base VACUUM.
log_mark=$(node_log n | wc -l)
sql n "SELECT sift._test_poke('metrics_pa_b', 0, 24, 255, 4)" "CHECKPOINT" >/dev/null || bail "poke block 0 failed"
sql n "DELETE FROM metrics WHERE id <= 128" >/dev/null || bail "delete failed"

vac_out=$(sql n "VACUUM metrics" 2>&1); vac_rc=$?
check "base VACUUM succeeds despite damaged derived child metapage" test "$vac_rc" -eq 0

check "server log warns about unreadable derived child metadata during vacuum cleanup" \
	grep -Eq 'derived index "metrics_pa_b" (could not be checked|metadata could not be read) during vacuum cleanup' < <(node_log n | tail -n "+$((log_mark + 1))")

expected_sum=$(sql n "SET enable_seqscan = on; SET sift.enable_agg = off; SELECT sum(val) FROM metrics" | tail -n 1)
actual_sum=$(sql n "SET enable_seqscan = off; SELECT sum(s) FROM (SELECT bucket, sum(val) AS s FROM metrics GROUP BY bucket) q" | tail -n 1)
check "healthy sibling and base remain queryable with exact parity after damaged-child vacuum" test "$actual_sum" == "$expected_sum"

sql n "REINDEX INDEX metrics_pa_b" >/dev/null || bail "reindex damaged derived child failed"
out=$(sql n "SELECT state = 'ready' AND maint_failures = 0 FROM sift.status('metrics_pa_b')")
check "damaged derived child recovers cleanly via REINDEX" test "$out" == "t"

finish
