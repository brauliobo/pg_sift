#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"

[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }
[[ ${SIFT_FORMAT:-2} != 1 ]] || { echo '1..0 # SKIP needs Format 2'; exit 0; }
done_testing
node_init cic 0 "autovacuum = off
sift.async_maintenance = off
max_parallel_maintenance_workers = 2
min_parallel_table_scan_size = 0
log_line_prefix = '%a '
max_wal_size = '256MB'"
node_start cic || bail "start failed"
D=$(dir cic)
rows=90000
sql cic "CREATE EXTENSION pg_sift_test CASCADE" \
	"CREATE TABLE orders (id int NOT NULL, code int NOT NULL, kind int NOT NULL) USING sift_table WITH (parallel_workers = 2)" \
	"INSERT INTO orders SELECT g, $rows + 1 - g, (g * 17) % 5000 FROM generate_series(1, $rows) g" "ANALYZE orders" \
	"CREATE TABLE events (id int NOT NULL, payload text) WITH (parallel_workers = 2)" \
	"INSERT INTO events SELECT (g * 7919) % $rows + 1, md5(g::text) || md5((g * 13)::text) FROM generate_series(1, $rows) g" \
	"VACUUM (FREEZE, ANALYZE) events" >/dev/null || bail "setup failed"

sql cic "CREATE FUNCTION build_gate(n int) RETURNS bool LANGUAGE plpgsql IMMUTABLE PARALLEL SAFE AS \$\$
BEGIN
	IF n = $rows THEN
		PERFORM pg_advisory_lock(90, 1);
		PERFORM pg_advisory_unlock(90, 1);
	END IF;
	RETURN true;
END \$\$" >/dev/null || bail "gate setup failed"

wal_start() { sql cic "SELECT pg_current_wal_insert_lsn()"; }

btree_workers() {
	node_log cic | awk -v app="$1" '$1 == app && /worker -1/ && match($0, /[0-9]+-way final merge/) {
		runs = substr($0, RSTART, RLENGTH) + 0
		if (runs > max) max = runs
	} END { print (max > 0 ? max - 1 : 0) }'
}

measure() {
	local app=$1 idx=$2 wal0=$3 limit=$4 workers=$5 temp_per_row=$6 size wal temp
	read -r size wal < <(sql cic "SELECT pg_relation_size('$idx'), pg_wal_lsn_diff(pg_current_wal_insert_lsn(), '$wal0')" | tr '|' ' ')
	temp=$(node_log cic | awk -v app="$app" '$1 == app && /temporary file:/ { sum += $NF } END { print sum + 0 }')
	diag "$app size=$size wal=$wal temp=$temp workers=$workers"
	check "$app WAL is at most $limit% of index size" test "$((100 * wal))" -le "$((limit * size))"
	check "$app build and validation temp bytes are bounded" test "$temp" -le "$((temp_per_row * rows + 128 * 1024))"
	check "$app uses parallel workers" test "$workers" -ge 1
	check "$app index is valid and ready" test "$(sql cic "SELECT indisvalid AND indisready FROM pg_index WHERE indexrelid = '$idx'::regclass")" = t
}

wal0=$(wal_start)
sql cic "SET application_name = 'build_pk'; SET maintenance_work_mem = '2MB'; SET trace_sort = on; SET log_temp_files = 0" \
	"ALTER TABLE orders ADD CONSTRAINT orders_pk PRIMARY KEY (id)" >/dev/null || bail "ADD PRIMARY KEY failed"
measure build_pk orders_pk "$wal0" 140 "$(btree_workers build_pk)" 40

table_cic() {
	local app=$1 idx=$2 stmt=$3 wal0 pid progress
	sess_open cic gate
	sess_say gate "SELECT pg_advisory_lock(90, 1); SELECT 'held';"
	wait_for "grep -qx held '$D/gate.out'" 20 || bail "$app gate not held"
	wal0=$(wal_start)
	sess_open cic build
	sess_say build '\set ON_ERROR_STOP on'
	sess_say build "SET application_name = '$app'; SET maintenance_work_mem = '2MB'; SET log_temp_files = 0; SET trace_sort = on;"
	sess_say build "$stmt; SELECT 'done';"
	wait_for '[[ $(sql cic "SELECT count(*) FROM pg_locks WHERE locktype = '\''advisory'\'' AND classid = 90 AND objid = 1 AND NOT granted") == 1 ]]' 20 ||
		bail "$app did not reach the end of the scan: $(tail -12 "$D/build.out")"
	pid=$(sql cic "SELECT pid FROM pg_stat_progress_create_index WHERE relid = 'orders'::regclass")
	wait_for '[[ $(sql cic "SELECT tuples_done FROM pg_stat_progress_create_index WHERE pid = $pid") -ge $((9 * rows / 10)) ]]' 20
	progress=$(sql cic "SELECT tuples_done FROM pg_stat_progress_create_index WHERE pid = $pid")
	diag "$app tuples_done=$progress rows=$rows"
	out="tuples_done=$progress, expected $((9 * rows / 10)) to $((11 * rows / 10))" check "$app scan progress is within 10% of the row count" test "$progress" -ge "$((9 * rows / 10))" -a "$progress" -lt "$((11 * rows / 10))"
	check "$app writer clears the scanning build" sql cic "SET lock_timeout = '2s'" "UPDATE orders SET kind = kind + 1 WHERE id = 1" # timeout-ok: a concurrent B-tree scan holds a writer-compatible relation lock
	sess_say gate "SELECT pg_advisory_unlock_all();"
	sess_close gate
	wait_for "grep -qx done '$D/build.out'" 20 || bail "$app failed: $(tail -12 "$D/build.out")"
	sess_close build
	rm "$D/gate.out" "$D/build.out"
	if [[ $app == build_search ]]; then
		check "$app verifies every visible document" sql cic "SELECT sift.verify('$idx', true)"
	else
		measure "$app" "$idx" "$wal0" 140 "$(btree_workers "$app")" 40
	fi
}

table_cic build_unique orders_code "CREATE UNIQUE INDEX CONCURRENTLY orders_code ON orders (code) WHERE build_gate(id)"
table_cic build_secondary orders_kind "CREATE INDEX CONCURRENTLY orders_kind ON orders (kind) WHERE build_gate(id)"

table_cic build_search orders_search "CREATE INDEX CONCURRENTLY orders_search ON orders USING sift ((id::text || ' product')) WHERE build_gate(id)"

sess_open cic gate
sess_say gate "SELECT pg_advisory_lock(x'51F7'::int, 20); SELECT 'held';"
wait_for "grep -qx held '$D/gate.out'" 20 || bail "sift_col gate not held"
wal0=$(wal_start)
sess_open cic build
sess_say build '\set ON_ERROR_STOP on'
# a small table that still splits into several key ranges in a parallel build
sess_say build "SET application_name = 'build_col'; SET maintenance_work_mem = '4MB'; SET log_temp_files = 0; SET sift.test_build_gate = on; SET sift.test_limits = 'par_range_granules=1';"
sess_say build "CREATE UNIQUE INDEX CONCURRENTLY events_idx ON events USING sift_col (id) INCLUDE (payload) WITH (key_order = 'id');"
sess_say build "SELECT 'build|' || workers_launched || '|' || partitions FROM sift._test_build_stats(); SELECT 'done';"
wait_for '[[ $(sql cic "SELECT count(*) FROM pg_locks WHERE locktype = '\''advisory'\'' AND classid = x'\''51F7'\''::int AND objid = 20 AND NOT granted") == 1 ]]' 20 ||
	bail "sift_col did not reach validation: $(tail -12 "$D/build.out")"
check "sift_col UNIQUE writer clears validation" sql cic "SET lock_timeout = '2s'" "UPDATE events SET payload = 'changed' WHERE id = 2" # timeout-ok: concurrent validation permits writes on the heap
sess_say gate "SELECT pg_advisory_unlock_all();"
sess_close gate
wait_for "grep -qx done '$D/build.out'" 20 || bail "sift_col build failed: $(tail -12 "$D/build.out")"
sess_close build
IFS='|' read -r _ workers partitions < <(grep '^build|' "$D/build.out")
check "sift_col UNIQUE CIC uses staged partitions" test "$partitions" -gt 1
measure build_col events_idx "$wal0" 150 "$workers" 64

sql cic "DROP INDEX events_idx" "UPDATE events SET id = 1 WHERE id = $rows" "ANALYZE events" >/dev/null || bail "duplicate setup failed"
wal0=$(wal_start)
out=$(sql cic '\set VERBOSITY verbose' "SET maintenance_work_mem = '4MB'" \
	"CREATE UNIQUE INDEX CONCURRENTLY events_bad ON events USING sift_col (id) INCLUDE (payload) WITH (key_order = 'id')" 2>&1)
check "sift_col UNIQUE CIC rejects a duplicate key" grep -q '23505' <<<"$out"
read -r size wal < <(sql cic "SELECT pg_relation_size('events_bad'), pg_wal_lsn_diff(pg_current_wal_insert_lsn(), '$wal0')" | tr '|' ' ')
diag "duplicate size=$size wal=$wal"
check "duplicate aborts before allocating or WAL-logging the compressed parts" test "$size" -le 131072 -a "$wal" -le 131072
check "sift_table passes the deep index check" test "$(sql cic "SELECT count(*) FROM sift.check('orders', true)")" = 0

sql cic "CREATE TABLE windows (id int NOT NULL, payload text NOT NULL) USING sift_table" >/dev/null || bail "multi-part table setup failed"
loads=("CREATE FUNCTION pg_temp.set_next_vblock(regclass, bigint) RETURNS void AS 'pg_sift', 'sift_test_tbl_set_next_vblock' LANGUAGE C STRICT"
	"SET sift.test_limits = 'f2_granule_rows=256'" "SET maintenance_work_mem = '4MB'")
for ((part=0; part<16; part++)); do
	loads+=("SELECT pg_temp.set_next_vblock('windows', $((part * 8192)))")
	loads+=("INSERT INTO windows SELECT g, md5(g::text) FROM generate_series($((part * 4096 + 1)), $(((part + 1) * 4096))) g")
done
sql cic "${loads[@]}" >/dev/null || bail "multi-part load failed"
check "validation spans multiple multi-granule parts" test "$(sql cic "SELECT count(*) >= 16 AND count(*) FILTER (WHERE granules > 1) >= 16 FROM sift.parts('windows') WHERE kind = 'immutable'")" = t

table_io() { sql cic "SELECT coalesce(heap_blks_hit + heap_blks_read, 0) FROM pg_statio_user_tables WHERE relname = 'windows'"; }
io0=$(table_io)
query="SELECT count(*), sum(id), sum(length(payload)) FROM windows WHERE id > 0"
scan_opts=("SET max_parallel_workers_per_gather = 0; SET sift.backend_cache_kb = 0; SET sift.enable_agg = off; SET sift.enable_scan = off")
answer=$(sql cic "${scan_opts[@]}" "$query" "SELECT pg_stat_force_next_flush()" | head -n 1)
io1=$(table_io)
sql cic "${scan_opts[@]}" "SET maintenance_work_mem = '64kB'; SET max_parallel_maintenance_workers = 0" \
	"CREATE INDEX CONCURRENTLY windows_idx ON windows (id) INCLUDE (payload)" "SELECT pg_stat_force_next_flush()" >/dev/null || bail "multi-part build failed"
io2=$(table_io)
diag "multi-part table I/O: build and validation $((io2 - io1)), one pass $((io1 - io0))"
check "multi-part build and validation read at most three passes of table buffers" test "$((io2 - io1))" -le "$((3 * (io1 - io0)))"
check "multi-part index matches the full scan" test "$(sql cic "${scan_opts[@]}" "SET enable_seqscan = off" "$query")" = "$answer"
finish
