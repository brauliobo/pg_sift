#!/usr/bin/env bash
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

# 1. FULL mode with sift.maintenance_cost_delay = 0 honors 0 delay (no 2 ms floor / no throttle naps).
# 2. Configuring sift.maintenance_cost_delay > 0 still paces writes via unified deadlines.
# 3. Step write admission bounds oversized bursts: at most one indivisible oversized write on a fresh step,
#    and no additional writes stacked onto that same step.
plan 7
p=deadl
node_init "$p" 1 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.async_maintenance = on
sift.max_maint_workers = 1
sift.maintenance_cost_delay = 0
sift.maintenance_wal_rate = 0"
node_start "$p" || bail "start failed"

sql "$p" 'CREATE EXTENSION pg_sift_test CASCADE' \
	'SELECT sift._test_pacer_reset()' \
	"CREATE FUNCTION can_write(int, int, int, int, boolean, boolean DEFAULT false) RETURNS boolean
	 LANGUAGE C STRICT AS 'pg_sift', 'sift_test_maint_can_write'" >/dev/null || bail "setup failed"

naps() { node_log "$p" | grep -c 'sift test: throttle nap' || true; }

# Bounded burst admission: once an indivisible oversized write is admitted on a fresh step, no second write fits.
check "normal step writes honor 32 MiB and 64 MiB step caps" test "$(sql "$p" \
	"SELECT bool_and(can_write(cap, wal, writes, next, false) = allowed)
	 FROM (VALUES (32,0,0,32,true), (32,0,31,2,false), (64,0,40,24,true), (64,0,40,25,false)) v(cap,wal,writes,next,allowed)")" = t
check "indivisible oversized write admitted at most once on a fresh step" test "$(sql "$p" \
	"SELECT bool_and(can_write(cap, wal, writes, cap + 8, true, repeated) = allowed)
	 FROM (VALUES (32), (64)) caps(cap)
	 CROSS JOIN (VALUES (0,0,false,true), (0,0,true,false), (1,0,false,false), (0,1,false,false)) v(wal,writes,repeated,allowed)")" = t

# 0-delay FULL mode: background compaction on sift_col with maintenance_cost_delay = 0 takes 0 throttle naps.
sql "$p" "CREATE TABLE metrics_fast (id bigint NOT NULL, body text NOT NULL)" \
	"CREATE INDEX metrics_fast_col ON metrics_fast USING sift_col (id, body) WITH (key_order = 'id', preagg = 'off')" >/dev/null || bail "fast setup failed"
for k in 1 2 3 4 5 6; do
	sql "$p" "SET sift.async_maintenance = off" \
		"INSERT INTO metrics_fast SELECT g, repeat(md5(g::text), 4) FROM generate_series($((k * 512)), $((k * 512 + 511))) g" \
		"SELECT sift._test_f2_slab_flush('metrics_fast_col', 1, NULL)" >/dev/null || bail "fast load failed"
done

before_fast=$(naps)
sql "$p" "SELECT sift._test_f2_maint_enqueue_part('metrics_fast_col', 3, part_id, key_lo) FROM sift._test_f2_partitions('metrics_fast_col') WHERE part_id = 1" >/dev/null || bail "fast enqueue failed"
fast_done() { [[ $(sql "$p" "SELECT count(*) FROM sift.parts('metrics_fast_col') WHERE level = 0") -eq 0 ]]; }
check "0-delay FULL mode compaction drains L0" wait_for fast_done 30
fast_naps=$(($(naps) - before_fast))
check "0-delay FULL mode takes zero throttle naps (naps=$fast_naps)" test "$fast_naps" -eq 0

# Configured delay > 0 still paces writes and emits throttle naps.
sql "$p" "ALTER SYSTEM SET sift.maintenance_cost_delay = 10" "SELECT pg_reload_conf()" >/dev/null || bail "set delay failed"
sql "$p" "CREATE TABLE metrics_slow (id bigint NOT NULL, body text NOT NULL)" \
	"CREATE INDEX metrics_slow_col ON metrics_slow USING sift_col (id, body) WITH (key_order = 'id', preagg = 'off')" >/dev/null || bail "slow setup failed"
for k in 1 2 3 4 5 6; do
	sql "$p" "SET sift.async_maintenance = off" \
		"INSERT INTO metrics_slow SELECT g, repeat(md5(g::text), 4) FROM generate_series($((k * 512)), $((k * 512 + 511))) g" \
		"SELECT sift._test_f2_slab_flush('metrics_slow_col', 1, NULL)" >/dev/null || bail "slow load failed"
done

before_slow=$(naps)
sql "$p" "SELECT sift._test_f2_maint_enqueue_part('metrics_slow_col', 3, part_id, key_lo) FROM sift._test_f2_partitions('metrics_slow_col') WHERE part_id = 1" >/dev/null || bail "slow enqueue failed"
slow_done() { [[ $(sql "$p" "SELECT count(*) FROM sift.parts('metrics_slow_col') WHERE level = 0") -eq 0 ]]; }
check "configured delay compaction drains L0" wait_for slow_done 30
slow_naps=$(($(naps) - before_slow))
check "configured delay > 0 charges throttle naps (naps=$slow_naps)" test "$slow_naps" -gt 0

chk=$(sql "$p" "SELECT count(*) FROM sift.check('metrics_fast_col', true)" "SELECT count(*) FROM sift.check('metrics_slow_col', true)")
check "sift.check finds no problems" test "$chk" = $'0\n0'
finish
