#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 10
node_init orders 1 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.test_create_format1 = off
sift.async_maintenance = on
sift.maintenance_naptime = 200
sift.max_maint_workers = 1
maintenance_work_mem = '8MB'
shared_buffers = 128MB
max_wal_size = 512MB"
node_start orders || bail "start failed"
sql orders "CREATE EXTENSION pg_sift" "CREATE EXTENSION pg_sift_test" \
	"CREATE TABLE orders (id int PRIMARY KEY, bucket int, amount bigint, total bigint, label text) USING sift_table" \
	"INSERT INTO orders SELECT id, id % 64, id, id * 3, md5(id::text) || md5((id * 3)::text) || md5((id * 7)::text)
	 FROM generate_series(1, 80000) id" \
	"VACUUM (FREEZE) orders" >/dev/null || bail "setup failed"
pending() { sql orders "SELECT pending FROM sift._test_maint_stats()"; }
wait_stable orders "SELECT pending FROM sift._test_maint_stats()" 30 || bail "setup did not settle"

lsn=$(sql orders "SELECT pg_current_wal_insert_lsn()")
for ((i = 1; i <= 1000; i++)); do
	echo "UPDATE orders SET amount = amount + 1 WHERE id = $((1 + i * 97 % 80000));"
done | sql orders >/dev/null || bail "updates failed"
check "maintenance becomes idle after the update burst" wait_stable orders "SELECT pending FROM sift._test_maint_stats()" 30
check "the queue drains" test "$(pending)" -eq 0
check "1000 updates and their maintenance write at most 2 MiB of WAL" test "$(sql orders "SELECT pg_wal_lsn_diff(pg_current_wal_insert_lsn(), '$lsn')")" -le 2097152
check "the table verifies" test "$(sql orders "SELECT count(*) FROM sift.check('orders', true)")" -eq 0

sql orders "CREATE TABLE work (id int)" "CREATE INDEX work_col ON work USING sift_col (id)" \
	"CREATE INDEX pinned_col ON work USING sift_col (id)" >/dev/null || bail "index setup failed"
merge_index=work_col
merge_job() { echo "FROM sift_internal.maint_queue() WHERE relation = '$merge_index'::regclass AND job = 'merge'"; }
queued_skip() { sql orders "SELECT last_skip $(merge_job) AND queued"; }
queue_merge() { [[ $(sql orders "SELECT sift._test_maint_enqueue('$merge_index'::regclass, 7)") == queued ]]; }
merge_drained() { [[ $(sql orders "SELECT NOT EXISTS (SELECT 1 $(merge_job))") == t ]]; }

tap_tx_hold orders heap_lock "BEGIN; LOCK TABLE work IN SHARE MODE"
queue_merge || bail "enqueue under lock failed"
wait_for '[[ $(queued_skip) == lock_busy ]]' 30 || bail "worker did not yield the relation lock"
tap_tx_hold orders advisory_lock "BEGIN; SELECT pg_advisory_xact_lock(42)"
sess_open orders foreground
sess_say foreground "SET application_name = 'foreground'; SELECT pg_advisory_lock(42);"
foreground_running() { [[ $(sess_count orders foreground "state = 'active' AND wait_event = 'advisory'") == 1 ]]; }
wait_for foreground_running 30 || bail "foreground query did not start"
tap_tx_release heap_lock
wait_for '[[ $(queued_skip) == pacer_oltp ]] || merge_drained' 30 || bail "worker did not retry"
merge_deferred() { [[ $(queued_skip) == pacer_oltp ]] && foreground_running; }
check "relation lock yield defers the merge while the foreground query is active" merge_deferred
idle_at=$(sql orders "SELECT clock_timestamp()")
tap_tx_release advisory_lock
sess_close foreground
wait_for merge_drained 30 || bail "merge did not drain"
idle_ms=$(sql orders "SELECT (extract(epoch FROM clock_timestamp() - '$idle_at'::timestamptz) * 1000)::int")
check "merge drains within 1500 ms of foreground completion (${idle_ms} ms)" test "$idle_ms" -le 1500

merge_index=pinned_col
tap_tx_hold orders snapshot "BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT pg_current_snapshot()"
extent=$(sql orders "SELECT start FROM sift._test_f2_alloc('$merge_index', 256)") || bail "allocation failed"
sql orders "SELECT sift._test_f2_release('$merge_index', $extent, 256, 'now')" >/dev/null || bail "release failed"
check "the repeatable read snapshot pins the released blocks" \
	test "$(sql orders "SELECT pending_blocks FROM sift.space('$merge_index')")" -ge 256
queued_at=$(sql orders "SELECT clock_timestamp()")
queue_merge || bail "enqueue under backpressure failed"
retry_scheduled() {
	retry=$(sql orders "SELECT last_skip, next_retry BETWEEN '$queued_at'::timestamptz + interval '5 seconds'
		AND clock_timestamp() + interval '5 seconds'
		FROM sift_internal.maint_queue() q CROSS JOIN LATERAL sift.worker_state(q.relation) w
		WHERE q.relation = '$merge_index'::regclass AND q.job = 'merge' AND q.queued AND w.next_retry > clock_timestamp()")
	[[ -n $retry ]]
}
wait_for retry_scheduled 30 || bail "worker did not schedule the storage retry"
check "pinned storage is reported as storage backpressure" test "${retry%|*}" = storage_backpressure
check "pinned storage schedules the 5-second retry" test "${retry##*|}" = t
tap_tx_release snapshot
check "the merge drains after the storage backoff" wait_for merge_drained 30
finish
