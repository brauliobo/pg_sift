. "${SIFT_REPO:?}/test/t/lib/common.bash"

[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }
done_testing
G=8400
sequence=0

lifecycle_start() {
	node_init life 1 "autovacuum = off
shared_preload_libraries = 'pg_sift'
sift.test_create_format1 = off
sift.async_maintenance = off
sift.maintenance_naptime = 200
sift.max_maint_workers = 1
max_parallel_workers = 4
min_parallel_table_scan_size = 0
log_min_messages = debug1
${1:-}"
	node_start life || bail "start"
	sql life "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "extension"
}

fixture() {
	sql life < <(cat "$SIFT_REPO"/test/common/sql/col/f2/{derived,work_bounds,lifecycle}.sql) >/dev/null || bail "fixture"
}

gate_hold() {
	((sequence += 1))
	gate_key=$((G + $(phase "$1")))
	tap_tx_hold life "gate$sequence" "SELECT pg_advisory_lock($gate_key)"
}

gate_wait() {
	wait_for "locate_waiting life $gate_key" 15 || bail "gate $sequence not reached"
	worker=$(sql life "SELECT pid FROM pg_locks WHERE locktype='advisory' AND objid=$gate_key AND NOT granted")
	diag "gate $sequence reached by $worker"
}

gate_release() {
	tap_tx_release "gate${1:-$sequence}"
}

gate_advance() {
	local previous=$sequence pid=$worker
	gate_hold "$1"
	gate_release "$previous"
	gate_wait
	check "the same worker advanced to gate $sequence" test "$worker" = "$pid"
}

refresh_start() {
	lifecycle_start "sift.async_maintenance = on
sift.test_phase_gate = $G"
	fixture
	sql life "SET sift.async_maintenance = off" "CREATE INDEX spare ON facts(v)" \
		"CREATE INDEX totals ON facts USING sift_preagg (entity_id) INCLUDE (v)
		 WITH (base='facts_col', granularity='part', refresh='async', refresh_delay=0)" >/dev/null || bail "derived"
	gate_hold SIFT_TEST_PHASE_DERIVED_WORKER
	sql life "INSERT INTO facts (id,entity_id,v,tag) SELECT i, i % 128, i, 0 FROM generate_series(2048,4095) i" >/dev/null || bail "insert"
	gate_wait
}

caught_up() {
	[[ $(sql life "SELECT maint_failures=0
		AND NOT EXISTS (SELECT FROM sift_internal.maint_queue() WHERE relation='totals'::regclass)
		AND (SELECT last_ok IS NOT NULL FROM sift.worker_history('totals'))
		FROM sift.status('totals')") == t ]]
}

refresh_check() {
	check "work drains without failures" wait_for caught_up 20
	check "all facts contribute once" test "$(sql life "SET sift.agg_force=on" "SELECT sum(v) FROM facts")" = 14674944
	check "clean summary" test "$(sql life "SELECT count(*) FROM sift.check('totals')")" = 0
}

check_yield() {
	local oid events
	oid=$(sql life "SELECT 'totals'::regclass::oid")
	events=$(node_log life | grep -F "sift derived claim=$oid ")
	check "one claim yields before writing WAL" test "$(grep -c 'wal=0 yielded=1' <<<"$events")" = 1
}
