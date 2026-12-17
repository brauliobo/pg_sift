#!/usr/bin/env bash
# tap: pooled
# Parallel derived workers launched by background maintenance and foreground
# sift.maintain() with explicit sift.maintenance_wal_rate > 0 must share and
# obey the WAL token bucket, while foreground sift.maintain() at rate 0 stays
# full-speed.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 10
node_init dpace 13 "autovacuum = off
sift.test_create_format1 = off
sift.async_maintenance = on
max_parallel_maintenance_workers = 4
sift.test_limits = 'f2_granule_rows=256'"
node_start dpace || bail "start failed"
sql dpace "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "setup failed"
sql dpace "SELECT sift._test_pacer_reset()" >/dev/null || bail "pacer reset failed"

sql dpace \
	"SET sift.async_maintenance = off" \
	"CREATE TABLE t (id int, grp text, val int)" \
	"CREATE INDEX t_col ON t USING sift_col (id, grp, val) WITH (key_order = 'id', preagg = 'off')" \
	"INSERT INTO t SELECT i, md5((i % 200)::text), i % 100 FROM generate_series(1, 8000) i" \
	"CREATE INDEX t_pa ON t USING sift_preagg (grp) INCLUDE (val) WITH (granularity = 'part', refresh = 'manual')" \
	"SELECT sift.maintain('t_pa')" \
	>/dev/null || bail "table setup failed"

# Insert 12 separate L1 parts with incompressible text group keys (25% cardinality)
# so derived refresh launches parallel workers and writes ~1 MiB of WAL.
load_batch() {
	local base=$1
	sql dpace "SET sift.async_maintenance = off" "DO \$\$ BEGIN
		FOR b IN 0 .. 11 LOOP
			INSERT INTO t
			SELECT $base + b * 10000 + i,
			       md5(($base + b * 10000 + (i % 2500))::text) || md5((($base + b * 10000 + (i % 2500)) * 7)::text),
			       i % 100
			FROM generate_series(1, 10000) i;
			COMMIT;
		END LOOP;
	END \$\$" >/dev/null || bail "load_batch $base failed"
}

run_fg_maintain() {
	local rate=$1
	local lsn0 t0 t1 lsn1 out
	lsn0=$(sql dpace "SELECT pg_current_wal_insert_lsn()") || bail "read lsn0"
	t0=$(date +%s%3N)
	out=$(sql dpace \
		"SET max_parallel_maintenance_workers = 4" \
		"SET sift.maintenance_wal_rate = $rate" \
		"SET sift.test_par_workers = 0" \
		"SELECT status, blocks_before, blocks_after FROM sift.maintain('t_pa')" \
		"SHOW sift.test_par_workers") || bail "maintain rate=$rate failed"
	t1=$(date +%s%3N)
	lsn1=$(sql dpace "SELECT pg_current_wal_insert_lsn()") || bail "read lsn1"
	FG_WAL=$(sql dpace "SELECT pg_wal_lsn_diff('$lsn1', '$lsn0')::bigint") || bail "wal diff"
	FG_MS=$(( t1 - t0 ))
	FG_PW=$(echo "$out" | tail -1)
}

# Case A: Foreground sift.maintain() at default rate 0 stays full-speed.
load_batch 100000
run_fg_maintain 0
fast_wal=$FG_WAL; fast_ms=$FG_MS; fast_pw=$FG_PW
diag "fg rate=0: wal=${fast_wal}B elapsed=${fast_ms}ms par_workers=${fast_pw}"
check "fg rate=0 launched parallel workers" test "$fast_pw" -ge 2
check "fg rate=0 generated substantial WAL" test "$fast_wal" -ge 524288

# Case B: Foreground sift.maintain() with explicit sift.maintenance_wal_rate = 1024 KiB/s
# paces both leader and parallel workers against the shared WAL bucket.
load_batch 200000
run_fg_maintain 1024
paced_wal=$FG_WAL; paced_ms=$FG_MS; paced_pw=$FG_PW
expected_ms=$(( (paced_wal / 1024) * 1000 / 1024 ))
min_ms=$(( expected_ms * 60 / 100 ))
diag "fg rate=1024: wal=${paced_wal}B elapsed=${paced_ms}ms expected>=${min_ms}ms (ideal=${expected_ms}ms) par_workers=${paced_pw}"
check "fg rate=1024 launched parallel workers" test "$paced_pw" -ge 2
check "fg rate=1024 paced WAL rate (elapsed=${paced_ms}ms >= ${min_ms}ms)" test "$paced_ms" -ge "$min_ms"
check "fg rate=0 stayed faster than rate=1024 (${fast_ms}ms < ${paced_ms}ms)" test "$fast_ms" -lt "$paced_ms"

# Case C: Background derived_refresh with parallel workers paces DURING execution
# (bounded 200 ms peak WAL delta, not an unpaced burst followed by leader sleep).
load_batch 300000
before_ok=$(sql dpace "SELECT coalesce(last_ok, 'epoch'::timestamptz) FROM sift.worker_history('t_pa')") || bail "read worker_history"
before_par_logs=$(node_log dpace | grep -c 'sift test: launched .* PG parallel helpers' || true)
sql dpace \
	"ALTER DATABASE $(node_db dpace) SET sift.maintenance_wal_rate = 1024" \
	"ALTER DATABASE $(node_db dpace) SET log_min_messages = debug1" \
	"ALTER INDEX t_pa SET (refresh = 'async', refresh_delay = 0)" \
	>/dev/null || bail "switch to async failed"

bg_wal_start=$(sql dpace "SELECT pg_current_wal_insert_lsn()") || bail "read start lsn"
bg_t0=$(date +%s%3N)
# Trigger background derived_refresh via a small commit with async enabled.
sql dpace "INSERT INTO t SELECT 399900 + i, md5((i % 50)::text), i % 100 FROM generate_series(1, 300) i" >/dev/null || bail "wake insert failed"

prev_lsn=$(sql dpace "SELECT pg_current_wal_insert_lsn()")
peak_delta=0
bg_done=0
for _ in $(seq 120); do
	sleep 0.2
	cur_lsn=$(sql dpace "SELECT pg_current_wal_insert_lsn()")
	delta=$(sql dpace "SELECT pg_wal_lsn_diff('$cur_lsn', '$prev_lsn')::bigint")
	if [[ $delta -gt $peak_delta ]]; then
		peak_delta=$delta
	fi
	prev_lsn=$cur_lsn
	done_flag=$(sql dpace "SELECT coalesce(last_ok, 'epoch'::timestamptz) > '$before_ok'::timestamptz FROM sift.worker_history('t_pa')")
	q_cnt=$(sql dpace "SELECT count(*) FROM sift_internal.maint_queue() WHERE relation = 't_pa'::regclass AND job = 'derived_refresh'")
	if [[ $done_flag == t && $q_cnt == 0 ]]; then
		bg_done=1
		break
	fi
done
bg_t1=$(date +%s%3N)
bg_ms=$(( bg_t1 - bg_t0 ))
bg_wal=$(sql dpace "SELECT pg_wal_lsn_diff(pg_current_wal_insert_lsn(), '$bg_wal_start')::bigint")
bg_expected_ms=$(( (bg_wal / 1024) * 1000 / 1024 ))
bg_min_ms=$(( bg_expected_ms * 50 / 100 ))
bg_par_logs=$(($(node_log dpace | grep -c 'sift test: launched .* PG parallel helpers' || true) - before_par_logs))
diag "bg rate=1024: done=$bg_done wal=${bg_wal}B elapsed=${bg_ms}ms expected>=${bg_min_ms}ms peak_200ms_delta=${peak_delta}B par_launches=${bg_par_logs}"
check "background derived_refresh completed cleanly" test "$bg_done" -eq 1 -a "$(sql dpace "SELECT failures_total FROM sift.worker_history('t_pa')")" == "0"
check "background derived_refresh launched parallel workers" test "$bg_par_logs" -ge 1
check "background derived_refresh paced total rate (elapsed=${bg_ms}ms >= ${bg_min_ms}ms)" test "$bg_ms" -ge "$bg_min_ms"
# At 1024 KiB/s, 200 ms budget is ~205 KiB + 1 batch credit (~128 KiB) + 4 workers in-flight (~160 KiB).
# Unpaced 4 parallel workers burst > 1.5 MiB in a single 200 ms window.
check "background parallel workers paced in-flight (peak_200ms=${peak_delta}B <= 921600B)" test "$peak_delta" -le 921600

sql dpace \
	"ALTER DATABASE $(node_db dpace) RESET sift.maintenance_wal_rate" \
	"ALTER DATABASE $(node_db dpace) RESET log_min_messages" >/dev/null || true

diff_cnt=$(sql dpace "SET sift.enable_agg = off;
	CREATE TEMP TABLE exp AS SELECT grp, sum(val) AS s, count(*) AS c FROM t GROUP BY grp;
	SET sift.enable_agg = on;
	SET sift.agg_force = on;
	SELECT count(*) FROM (
		(SELECT grp, sum(val) AS s, count(*) AS c FROM t GROUP BY grp)
		EXCEPT ALL TABLE exp
	) d" | tail -1)
check "derived preagg matches stock PostgreSQL" test "$diff_cnt" == "0"

finish
