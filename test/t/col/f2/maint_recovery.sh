#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 54
node_init retry 1 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.test_create_format1 = off
sift.async_maintenance = off
sift.max_maint_workers = 2
sift.maintenance_naptime = 200
sift.test_phase_gate = 8100"
node_start retry || bail "start maintenance launcher"
sql retry <<'SQL' >/dev/null || bail "prepare two quiet indexes"
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_test;
SET sift.async_maintenance = off;
CREATE TABLE quiet_rows (id int PRIMARY KEY);
INSERT INTO quiet_rows SELECT g FROM generate_series(1, 4096) g;
CREATE INDEX quiet_idx ON quiet_rows USING sift_col (id) WITH (track_changes = 'id');
CREATE TABLE slab_rows (id int PRIMARY KEY, quantity int);
INSERT INTO slab_rows SELECT -g, g FROM generate_series(1, 9000) g;
CREATE INDEX slab_idx ON slab_rows USING sift_col (id, quantity) WITH (track_changes = 'id');
SELECT sift._test_f2_l0_hot_promote('slab_idx', true);
INSERT INTO slab_rows SELECT g, g FROM generate_series(1, 150) g;
DELETE FROM slab_rows WHERE id BETWEEN 1 AND 64;
SQL

D=$(dir retry)
sess_open retry legacy
sess_say legacy 'SELECT sift._test_worker_slots(2); \echo legacy-held'
wait_for "grep -qx legacy-held '$D/legacy.out'" 10 || bail "hold legacy worker slots"
grep -qx 2 "$D/legacy.out" || bail "two legacy slots were not reserved"

workers() { sql "$1" "SELECT workers_max FROM sift.activity() WHERE kind = 'summary'"; }
pg_slots_exhausted() {
	[[ $(sql "$1" "SELECT workers_active = 0 AND workers_max = 0 FROM sift.activity() WHERE kind = 'summary'") == t ]]
}
queued() { sql "$1" "SELECT count(*) FROM sift.activity() WHERE kind = 'queued' AND relation = '$2'::regclass AND job = 'pend_del' AND priority >= 10000"; }
pending() { sql retry "SELECT sift._test_f2_pending('$1', 1, NULL)"; }
check "two legacy workers consume both slots reported by activity" test "$(workers retry)" = 0
out=$(sql retry "SET sift.async_maintenance = on; SET client_min_messages = notice; CREATE INDEX quiet_notice_idx ON quiet_rows USING sift_col (id)" 2>&1) || bail "build notice fixture"
check "CREATE INDEX names the same exhausted Sift worker cap" grep -Fq 'sift.max_maint_workers = 2 leaves 0 maintenance worker slots (2 legacy workers)' <<<"$out"
check "maintenance status names the same legacy workers" grep -Fq '2 legacy workers' <<<"$(sql retry "SET sift.async_maintenance = on; SELECT blocked_by FROM sift.col_maintenance_status('quiet_idx')")"

sql retry "SET sift.async_maintenance = on" "DELETE FROM quiet_rows WHERE id = 1" || bail "commit one quiet delete with no slots"
check "a committed quiet delete keeps a queued P0 request" test "$(queued retry quiet_idx)" = 1

check "a short pending chain starts behind the slab" test "$(pending slab_idx)" = 'recs=64 pages=1'
tap_tx_hold retry hot_flush_gate "SELECT pg_advisory_lock($((8100 + $(phase SIFT_F2_GATE_HOT_FLUSH_PREPARE))))"
sql retry "SET sift.async_maintenance = on" "SELECT sift._test_f2_maint_enqueue_part('slab_idx', 1, part_id, key_lo) FROM sift._test_f2_partitions('slab_idx') WHERE part_id = 1" >/dev/null || bail "queue the slab flush"
sess_say legacy 'SELECT sift._test_worker_slots(0); \echo legacy-released'
wait_for "grep -qx legacy-released '$D/legacy.out'" 10 || bail "release Sift worker slots"
wait_for "tap_tx_blocked retry" 30 || bail "maintenance worker did not take the slab flush lock"
sql retry "SET sift.async_maintenance = on" "DELETE FROM slab_rows WHERE id = 65" || bail "delete behind the hot flush"
check "flush lock suppresses the short chain's P0 request" test "$(queued retry slab_idx)" = 0
check "the blocked chain is still shorter than four pages" grep -Eq '^recs=65 pages=[123]$' <<<"$(pending slab_idx)"
tap_tx_release hot_flush_gate
sess_close legacy
drained() { [[ $(queued "$1" "$2") == 0 && $(sql "$1" "SELECT dirty_rows FROM sift.status('$2')") == 0 ]]; }
check "the launcher drains a quiet relation after the transient shortage ends" wait_for 'drained retry quiet_idx' 30
check "the slab's short chain drains without further writes" wait_for '[[ $(pending slab_idx) == "recs=0 pages=0" ]]' 30
check "the drained index verifies" test "$(sql retry "SELECT count(*) FROM sift.check('slab_idx', true)")" = 0

for preload in pg_sift ''; do
	node=pgslots
	[[ -n $preload ]] || node=dynamic
	node_init "$node" 2 "shared_preload_libraries = '$preload'
autovacuum = off
sift.test_create_format1 = off
sift.async_maintenance = on
sift.max_maint_workers = 2
sift.maintenance_naptime = 200
max_worker_processes = 2
max_prepared_transactions = 2
max_logical_replication_workers = 0
sift.test_phase_gate = 8300
log_lock_waits = on"
	node_start "$node" || bail "start node with two PostgreSQL worker slots"
	sql "$node" <<'SQL' >/dev/null || bail "prepare quiet index for PostgreSQL slot shortage"
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_test;
SET sift.async_maintenance = off;
CREATE TABLE quiet_rows (id int PRIMARY KEY);
INSERT INTO quiet_rows SELECT g FROM generate_series(1, 4096) g;
CREATE INDEX quiet_idx ON quiet_rows USING sift_col (id) WITH (track_changes = 'id');
CREATE TABLE prepared_rows AS TABLE quiet_rows;
CREATE INDEX prepared_idx ON prepared_rows USING sift_col (id) WITH (track_changes = 'id');
CREATE TABLE late_rows AS TABLE quiet_rows;
CREATE INDEX late_idx ON late_rows USING sift_col (id) WITH (track_changes = 'id');
SQL
	D=$(dir "$node")
	sess_open "$node" deleting
	sess_say deleting '\set ON_ERROR_STOP on'
	sess_say deleting 'SET sift.async_maintenance = on; BEGIN; DELETE FROM quiet_rows WHERE id = 1; \echo delete-staged'
	wait_for "grep -qx delete-staged '$D/deleting.out'" 10 || bail "stage a delete while a slot is available"
	holder=$(sql "$node" 'SELECT sift._test_maint_pg_worker()') || bail "fill a PostgreSQL background worker slot"
	holders=("$holder")
	if [[ -z $preload ]]; then
		second=$(sql "$node" 'SELECT sift._test_maint_pg_worker()') || bail "fill the remaining PostgreSQL background worker slot"
		holders+=("$second")
	fi
	check "$node exhausts PostgreSQL capacity with zero Sift workers" \
		wait_for 'pg_slots_exhausted "$node"' 10
	sess_say deleting 'COMMIT; \echo delete-committed'
	check "$node returns COMMIT while PostgreSQL slots are full" wait_for "grep -qx delete-committed '$D/deleting.out'" 10
	check "$node retains P0 through the PostgreSQL worker shortage" test "$(queued "$node" quiet_idx)" = 1
	check "$node releases the deleting transaction's locks during the shortage" \
		sql "$node" 'BEGIN; LOCK TABLE quiet_rows IN SHARE ROW EXCLUSIVE MODE NOWAIT; ROLLBACK'

	sess_say deleting 'BEGIN; DELETE FROM prepared_rows WHERE id = 2; PREPARE TRANSACTION '\''slot_shortage'\''; \echo delete-prepared'
	check "$node returns PREPARE while PostgreSQL slots are full" wait_for "grep -qx delete-prepared '$D/deleting.out'" 10
	sess_open "$node" finishing
	sess_say finishing '\set ON_ERROR_STOP on'
	sess_say finishing "LOAD 'pg_sift'; COMMIT PREPARED 'slot_shortage'; \\echo prepared-committed"
	check "$node returns COMMIT PREPARED from another session while PostgreSQL slots are full" \
		wait_for "grep -qx prepared-committed '$D/finishing.out'" 10
	check "$node retains the committed prepared work during the shortage" test "$(queued "$node" prepared_idx)" = 1
	check "$node releases the prepared transaction's locks during the shortage" \
		sql "$node" 'BEGIN; LOCK TABLE prepared_rows IN SHARE ROW EXCLUSIVE MODE NOWAIT; ROLLBACK'
	sess_say deleting 'BEGIN; DELETE FROM late_rows WHERE id = 3; PREPARE TRANSACTION '\''across_shortage'\''; \echo late-prepared'
	wait_for "grep -qx late-prepared '$D/deleting.out'" 10 || bail "prepare a delete across the shortage"

	if [[ -n $preload ]]; then
		tap_tx_hold "$node" manifest_gate "SELECT pg_advisory_lock($((8300 + $(phase SIFT_F2_GATE_MANIFEST))))"
	fi
	for holder in "${holders[@]}"; do
		[[ $(sql "$node" "SELECT pg_terminate_backend($holder, 5000)") == t ]] || bail "release the PostgreSQL worker slot"
done
	if [[ -n $preload ]]; then
		check "the preloaded launcher dispatches retained work with no SQL wake" \
			wait_for "grep -q 'still waiting for .* on advisory lock .*$((8300 + $(phase SIFT_F2_GATE_MANIFEST))),1]' '$D/postgres.log'" 30
		tap_tx_release manifest_gate

		late_waiting() {
			[[ $(sql "$1" "SELECT count(*) FROM sift_internal.maint_queue() WHERE relation = 'late_idx'::regclass AND last_skip = 'prepared_xact'") == 1 ]]
		}
		check "the launcher retains the still-prepared request after workers can claim it" wait_for 'late_waiting "$node"' 10
	else
		check "dynamic retains work until a Sift wake" test "$(queued "$node" quiet_idx)" = 1
		check "the dynamic queue awaits COMMIT PREPARED with no Sift worker" \
			test "$(sql "$node" "SELECT workers_active FROM sift.activity() WHERE kind = 'summary'")" = 0
	fi
	sess_say finishing "COMMIT PREPARED 'across_shortage'; \\echo late-committed"
	check "$node commits the still-prepared delete from another session after slots recover" wait_for "grep -qx late-committed '$D/finishing.out'" 10
	check "$node drains the request prepared across slot recovery" wait_for 'drained "$node" late_idx' 30
	check "$node drains the independently retained ordinary and prepared commits" \
		wait_for 'drained "$node" quiet_idx && drained "$node" prepared_idx' 30
	sess_close finishing
	sess_close deleting
done
next_sql() { sql "$handoff" '\connect successor' "$@"; }
next_queued() {
	next_sql "SELECT count(*) FROM sift.activity() WHERE kind = 'queued' AND relation = 'next_idx'::regclass AND job = 'pend_del'"
}
next_drained() { [[ $(next_sql "SELECT dirty_rows FROM sift.status('next_idx')") == 0 ]]; }
local_prepared() {
	[[ $(sql "$handoff" "SELECT count(*) FROM sift_internal.maint_queue() WHERE relation = 'local_idx'::regclass AND last_skip = 'prepared_xact'") == 1 ]]
}

for handoff in spare last preloaded; do
	preload=''
	log_level=info
	[[ $handoff != preloaded ]] || preload=pg_sift
	[[ $handoff != last ]] || log_level=debug1
	node_init "$handoff" 3 "shared_preload_libraries = '$preload'
autovacuum = off
sift.test_create_format1 = off
sift.async_maintenance = on
sift.max_maint_workers = 1
sift.maintenance_naptime = 200
sift.test_phase_gate = 8400
max_worker_processes = 2
max_logical_replication_workers = 0
max_prepared_transactions = 2
log_min_messages = $log_level
log_lock_waits = on"
	node_start "$handoff" || bail "start scheduler with one Sift slot"
	sql "$handoff" <<'SQL' >/dev/null || bail "build handoff fixtures"
CREATE DATABASE successor;
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_test;
SET sift.async_maintenance = off;
CREATE TABLE first_rows (id int PRIMARY KEY);
INSERT INTO first_rows SELECT g FROM generate_series(1, 4096) g;
CREATE INDEX first_idx ON first_rows USING sift_col (id) WITH (track_changes = 'id');
CREATE TABLE local_rows AS TABLE first_rows;
CREATE INDEX local_idx ON local_rows USING sift_col (id) WITH (track_changes = 'id');
\connect successor
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_test;
SET sift.async_maintenance = off;
CREATE TABLE next_rows (id int PRIMARY KEY);
INSERT INTO next_rows SELECT g FROM generate_series(1, 4096) g;
CREATE INDEX next_idx ON next_rows USING sift_col (id) WITH (track_changes = 'id');
SQL
	D=$(dir "$handoff")
	tap_tx_hold "$handoff" first_gate "SELECT pg_advisory_lock($((8400 + $(phase SIFT_F2_GATE_MANIFEST))))"
	sess_open "$handoff" successor_gate
	sess_say successor_gate '\connect successor'
	sess_say successor_gate "SELECT pg_advisory_lock($((8400 + $(phase SIFT_F2_GATE_MANIFEST)))); \\echo successor-held"
	wait_for "grep -qx successor-held '$D/successor_gate.out'" 10 || bail "hold successor manifest gate"
	sql "$handoff" "SET sift.test_phase_gate = 0" "DELETE FROM first_rows WHERE id = 1" || bail "start the only maintenance worker"
	lock_wait="still waiting for .* on advisory lock .*$((8400 + $(phase SIFT_F2_GATE_MANIFEST))),1]"
	check "$handoff: the first database occupies the only Sift slot" wait_for "grep -q '$lock_wait' '$D/postgres.log'" 30
	if [[ $handoff == last ]]; then
		sql "$handoff" 'SELECT sift._test_maint_pg_worker(false)' >/dev/null || bail "fill the last PostgreSQL slot"
		sql "$handoff" "SET sift.test_phase_gate = 0" \
			"BEGIN; DELETE FROM local_rows WHERE id = 1; PREPARE TRANSACTION 'local_delete'" || bail "stage local work"
	fi
	sql "$handoff" '\connect successor' 'SET sift.test_phase_gate = 0' 'DELETE FROM next_rows WHERE id = 1' || bail "commit in the database with no worker"
	check "$handoff: the second database retains work while the Sift slot is occupied" test "$(next_queued)" = 1
	tap_tx_release first_gate
	if [[ $handoff == last ]]; then
		check "last: the first worker sees the still-prepared local delete" wait_for local_prepared 30
		sql "$handoff" 'SET sift.async_maintenance = off' "COMMIT PREPARED 'local_delete'" || bail "commit local work without a Sift wake"
		check "last: the first worker drains its own retained request without a wake" wait_for 'drained "$handoff" local_idx' 30
		check "last: PostgreSQL reaps the worker after the local queue drains" \
			wait_for "grep -q 'unregistering background worker .sift maintenance of database' '$D/postgres.log'" 30
		check "last: cross-database work stays queued after the worker exits" test "$(next_queued)" = 1
		sess_close successor_gate
		next_sql 'SET sift.test_phase_gate = 0' 'DELETE FROM next_rows WHERE id = 2' || bail "wake retained cross-database work"
	else
		check "$handoff: the second database starts without a SQL wake" \
			wait_for "[[ \$(grep -c '$lock_wait' '$D/postgres.log') -eq 2 ]]" 30
		sess_close successor_gate
	fi
	check "$handoff: the first database drains its request" wait_for 'drained "$handoff" first_idx' 30
	check "$handoff: the successor drains its request" wait_for next_drained 30
done
finish
