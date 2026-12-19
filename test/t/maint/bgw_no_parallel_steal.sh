#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 18
node_init cpu 1 "autovacuum = off
autovacuum_naptime = '1s'
log_autovacuum_min_duration = 0
log_min_messages = debug1
log_line_prefix = '%b %a [%p] '
max_worker_processes = 12
max_parallel_workers = 8
max_parallel_maintenance_workers = 4
min_parallel_index_scan_size = 0
sift.max_maint_workers = 3
sift.async_maintenance = off
sift.test_create_format1 = off
sift.maintenance_wal_rate = 1024
sift.test_phase_gate = 42000"
node_start cpu || bail "start failed"
sql cpu "CREATE EXTENSION pg_sift" "CREATE EXTENSION pg_sift_test" \
	"CREATE TABLE t (id int, v text)" "CREATE TABLE u (LIKE t)" "CREATE TABLE control (LIKE t)" \
	"INSERT INTO control SELECT g, md5(g::text) FROM generate_series(1, 50000) g" \
	"INSERT INTO u SELECT * FROM control" \
	"CREATE INDEX t_col ON t USING sift_col (id, v) WITH (key_order = 'id')" \
	"SELECT sift._test_f2_split_many('t_col', 1, NULL, 1, 10000)" \
	"CREATE INDEX control_col ON control USING sift_col (id, v)" \
	"CREATE INDEX u_col ON u USING sift_col (id, v)" \
	"DELETE FROM control WHERE id % 5 = 0" \
	"DELETE FROM u WHERE id % 5 = 0" >/dev/null || bail "setup failed"
for i in 1 2; do
	sql cpu "INSERT INTO t SELECT g + 10000 * p + 300 * $i, md5(g::text || p::text)
		FROM generate_series(1, 250) g, generate_series(0, 1) p" \
		"SELECT sift._test_f2_slab_flush('t_col', part_id, key_lo) FROM sift._test_f2_partitions('t_col')" \
		"INSERT INTO u SELECT 50000 + 2500 * ($i - 1) + g, md5(g::text || $i::text) FROM generate_series(1, 2500) g" \
		"SELECT sift._test_f2_slab_flush('u_col', part_id, key_lo) FROM sift._test_f2_partitions('u_col')" >/dev/null || bail "L0 setup failed"
done
check "the fixture has two distinct compactable partitions" test "$(sql cpu \
	"SELECT count(*) FROM sift._test_f2_partitions('t_col') WHERE l0_parts >= 2")" = 2

tap_tx_hold cpu shares "SELECT pg_advisory_lock($((42000 + $(phase SIFT_F2_GATE_COMPACT_PAR_SHARE))))"
sql cpu "LOAD 'pg_sift'" "VACUUM (PARALLEL 2) control" >"$(dir cpu)/control.out" 2>&1 &
control=$!
parallel_share() { [[ $(sql cpu "SELECT count(*) FROM pg_stat_activity
	WHERE leader_pid IS NOT NULL AND query = 'VACUUM (PARALLEL 2) control' AND wait_event = 'advisory'") == 1 ]]; }
check "the matching foreground workload starts a parallel compaction worker" wait_for parallel_share 20
tap_tx_release shares
wait "$control" || bail "foreground compaction failed"

read -r first second < <(sql cpu "SELECT string_agg(part_id::text, ' ' ORDER BY part_id)
	FROM sift._test_f2_partitions('t_col')")
sql cpu "ALTER DATABASE $(node_db cpu) SET sift.test_limits = 'compact_l0_fanout=2,compact_l0_max=2'" \
	"ALTER DATABASE $(node_db cpu) SET sift.test_compact_parallel_workers = 2" \
	"ALTER SYSTEM SET sift.async_maintenance = on" "SELECT pg_reload_conf()" >/dev/null || bail "worker setup failed"
enabled() { [[ $(sql cpu "SHOW sift.async_maintenance") == on ]]; }
wait_for enabled 10 || bail "maintenance was not enabled"
tap_tx_hold cpu gate "SELECT pg_advisory_lock($((42000 + $(phase SIFT_F2_GATE_COMPACT)))), pg_advisory_lock($((42000 + $(phase SIFT_F2_GATE_COMPACT_PAR_SHARE))))"

sql cpu "SELECT sift._test_f2_maint_enqueue_part('t_col', 3, part_id, key_lo, 1) FROM sift._test_f2_partitions('t_col') WHERE part_id = $first" >/dev/null || bail "first compact enqueue failed"
held() { [[ $(sql cpu "SELECT count(*) FROM sift.activity(true)
	WHERE kind = 'worker' AND pool = 'heavy' AND relation = 't_col'::regclass
	  AND part_id = $first AND wait_event = 'advisory'") == 1 ]]; }
wait_for held 20 || bail "first HEAVY claim did not reach the compaction gate"
check "P0 upgrades the request for the running HEAVY partition" test "$(sql cpu \
	"SELECT sift._test_f2_maint_enqueue_part('t_col', 3, part_id, key_lo, 0) FROM sift._test_f2_partitions('t_col') WHERE part_id = $first")" = upgraded
sql cpu "SELECT sift._test_f2_maint_enqueue_part('t_col', 3, part_id, key_lo, 1) FROM sift._test_f2_partitions('t_col') WHERE part_id = $second" \
	"SELECT sift._test_f2_maint_enqueue_part('u_col', 3, part_id, key_lo, 1) FROM sift._test_f2_partitions('u_col') WHERE part_id = 1" >/dev/null || bail "concurrent compact enqueue failed"
other_running() { [[ $(sql cpu "SELECT count(*) FROM sift.activity(true)
	WHERE kind = 'worker' AND pool = 'heavy' AND relation = 'u_col'::regclass AND wait_event = 'advisory'") == 1 ]]; }
check "a second HEAVY worker runs on the other relation" wait_for other_running 20
check "the second partition of the first relation remains queued after promotion" test "$(sql cpu \
	"SELECT count(*) FROM sift.activity(true) WHERE kind = 'queued' AND relation = 't_col'::regclass AND part_id = $second")" = 1
check "the large compaction reports output bytes before publishing its manifest" test "$(sql cpu \
	"SELECT object_bytes > 0 AND bytes_written > 0 FROM sift.activity(true)
	 WHERE kind = 'worker' AND relation = 'u_col'::regclass AND wait_event = 'advisory'")" = t
check "the two running claims have distinct PIDs and zero auxiliary workers" test "$(sql cpu \
	"WITH jobs AS (SELECT pid, aux_workers FROM sift.activity(true) WHERE kind = 'worker' AND pool = 'heavy')
	SELECT count(DISTINCT pid) = 2 AND max(aux_workers) = 0
		AND NOT EXISTS (SELECT FROM pg_stat_activity WHERE leader_pid IN (SELECT pid FROM jobs)) FROM jobs")" = t
tap_tx_release gate
idle() { [[ $(sql cpu "SELECT pending FROM sift._test_maint_stats()") == 0 ]]; }
check "the promoted work and both partitions drain" wait_for idle 20
check "the queued compactions of both partitions leave no level-0 parts" test "$(sql cpu \
	"SELECT bool_and(l0_parts = 0) FROM sift._test_f2_partitions('t_col')")" = t
log=$(dir cpu)/postgres.log
check "the maintenance compactions launched no PG helpers" test "$(grep -cE '^sift maintenance .*sift test: launched .* PG parallel helpers' "$log")" = 0

sql cpu "ALTER SYSTEM SET sift.async_maintenance = off" "SELECT pg_reload_conf()" >/dev/null || bail "disable maintenance failed"
disabled() { [[ $(sql cpu "SHOW sift.async_maintenance") == off ]]; }
wait_for disabled 10 || bail "maintenance was not disabled"
sql cpu "CREATE TABLE links (member int, grp int, PRIMARY KEY (member, grp))" \
	"INSERT INTO links SELECT g, (g - 1) / 4 FROM generate_series(1, 512) g" \
	"CREATE TABLE scoped (id int, member int, ts timestamptz, v float8) WITH (vacuum_index_cleanup = on,
	 autovacuum_vacuum_threshold = 0, autovacuum_vacuum_scale_factor = 0, autovacuum_vacuum_insert_threshold = -1)" \
	"INSERT INTO scoped SELECT g, 1 + (g * 131) % 512, timestamptz '2023-01-01 00:00:00+00' +
		(g % 1080) * interval '1 day' + g * interval '1 second', g % 32 FROM generate_series(1, 24000) g" \
	"SET sift.test_limits = 'f2_granule_rows=512'" "SET max_parallel_maintenance_workers = 0" \
	"CREATE INDEX scoped_col ON scoped USING sift_col (id, member, ts, v)
	 WITH (key_order = 'member, ts', scope = 'grp: member -> links(member, grp)')" >/dev/null || bail "scope setup failed"

for base in 24000 28000 32000; do
	sql cpu "INSERT INTO scoped SELECT g, 1 + (g * 131) % 512, timestamptz '2023-01-01 00:00:00+00' +
		(g % 1080) * interval '1 day' + g * interval '1 second', g % 32 FROM generate_series($base + 1, $base + 4000) g" \
		"SELECT sift.promote('scoped_col')" >/dev/null || bail "scope part setup failed"
done
stale_gen=0
stale_scope() {
	stale_gen=$((stale_gen + 1))
	sql cpu "TRUNCATE links" "INSERT INTO links SELECT g, ((g - 1) / 4 + $stale_gen) % 128 FROM generate_series(1, 512) g" >/dev/null
	[[ $(sql cpu "SELECT sift._test_f2_scope_current('scoped_col', 0)") == f ]]
}
scope_current() { [[ $(sql cpu "SELECT sift._test_f2_scope_current('scoped_col', 0)") == t ]]; }
stale_scope || bail "scope refresh fixture did not become stale"
PGAPPNAME=scope_control sql cpu "LOAD 'pg_sift'" "SET sift.test_limits = 'scope_refresh_members=1'" "VACUUM (PARALLEL 2) scoped" >/dev/null || bail "foreground scope refresh failed"
check "the foreground full scope rebuild uses PG parallel workers" grep -Eq 'client backend scope_control .*building sift_col scope index "scoped_col" with [1-9][0-9]* parallel workers' "$log"
check "the foreground scope rebuild spawns compute pthreads" grep -Eq 'client backend scope_control .*sift test: spawned [1-9][0-9]* pthread helpers' "$log"

# A background scope refresh can queue a paced tail shrink that holds the heap lock autovacuum needs.
stale_scope || bail "scope did not become stale for autovacuum"
sql cpu "DELETE FROM scoped WHERE id % 5 = 0" \
	"ALTER SYSTEM SET autovacuum = on" "SELECT pg_reload_conf()" >/dev/null || bail "autovacuum setup failed"
autovacuumed() { [[ $(sql cpu "SELECT last_autovacuum IS NOT NULL FROM pg_stat_user_tables WHERE relname = 'scoped'") == t ]]; }
autovacuum_pid() {
	sed -nE 's/^autovacuum worker .*\[([0-9]+)\] .*automatic vacuum of table "[^"]+\.public\.scoped":.*/\1/p' "$log" | head -n 1
}
autovacuum_logged() { [[ -n $(autovacuum_pid) ]]; }
wait_for autovacuumed 20 && wait_for autovacuum_logged 20 || bail "autovacuum did not clean the scoped table"
check "autovacuum publishes the rebuilt scope" scope_current
pid=$(autovacuum_pid)
out=$(sed -nE "s/^autovacuum worker .*\\[$pid\\] .*sift test: autovacuum step peak aux_workers=([0-9]+).*/\\1/p" "$log")
zero_aux_workers() { grep -qx 0 <<<"$out" && ! grep -qvx 0 <<<"$out"; }
check "the scoped autovacuum steps have zero peak auxiliary workers" zero_aux_workers
check "autovacuum spawned zero pthreads and zero PG helpers" test 	"$(grep -cE "^autovacuum worker .*\\[$pid\\].*sift test: (spawned .* pthread helpers|launched .* PG parallel helpers)" "$log")" = 0

stale_scope || bail "scope did not become stale for the background refresh"
tap_tx_hold cpu scope_gate "SELECT pg_advisory_lock($((42000 + $(phase SIFT_F2_GATE_SCOPE))))"
sql cpu "ALTER SYSTEM SET autovacuum = off" \
	"ALTER SYSTEM SET sift.async_maintenance = on" "SELECT pg_reload_conf()" >/dev/null || bail "enable maintenance failed"
wait_for enabled 10 || bail "maintenance was not enabled"
sql cpu "SELECT sift._test_maint_enqueue('scoped_col'::regclass::oid, 4)" >/dev/null || bail "scope enqueue failed"
scope_held() { [[ $(sql cpu "SELECT count(*) FROM sift.activity(true) WHERE kind = 'worker'
	AND job = 'scope_refresh' AND relation = 'scoped_col'::regclass AND wait_event = 'advisory'") == 1 ]]; }
wait_for scope_held 20 || bail "background scope refresh did not write a summary"
check "the background scope refresh has zero auxiliary workers" test "$(sql cpu 	"SELECT aux_workers FROM sift.activity(true) WHERE kind = 'worker' AND relation = 'scoped_col'::regclass")" = 0
tap_tx_release scope_gate
check "the background worker publishes the rebuilt scope" wait_for scope_current 20
check "the background scope refresh spawned zero pthreads and zero PG helpers" test 	"$(grep -cE '^sift maintenance .*sift test: (spawned .* pthread helpers|launched .* PG parallel helpers)' "$log")" = 0
finish
