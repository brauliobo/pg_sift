#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 4
node_init vm 0 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.async_maintenance = off
work_mem = 1024
maintenance_work_mem = 1024"
node_start vm || bail "start failed"
sql vm "CREATE EXTENSION pg_sift" "CREATE EXTENSION pg_visibility" \
	"CREATE TABLE orders (id int PRIMARY KEY, counter_a int) USING sift_table" \
	"INSERT INTO orders SELECT i, i % 17 FROM generate_series(1, 20000) i" \
	"VACUUM FREEZE orders" "DELETE FROM orders WHERE id % 1000 = 0" >/dev/null || bail "setup failed"

sess_open vm writer
sess_say writer "BEGIN; LOCK orders IN ROW EXCLUSIVE MODE; UPDATE orders SET counter_a = -1 WHERE id = 1; SELECT 'held';"
wait_for "grep -qx held $(dir vm)/writer.out" 3 || bail "writer lock not held"
sql vm "SET lock_timeout = '500ms'" "SET statement_timeout = '3s'" "VACUUM (FREEZE, TRUNCATE false) orders" >/dev/null || bail "vacuum failed" # timeout-ok: the writer owns its range until VACUUM returns
sess_say writer "ROLLBACK;"
sess_close writer

check "sparse delete leaves the exact rows through the unique index" test "$(sql vm \
	"SET enable_seqscan = off" "SET enable_bitmapscan = off" \
	"SELECT count(*) || '/' || sum(id) FROM orders WHERE id > 0")" = 19980/199800000
check "vacuum validates vblocks outside the active writer's range" test "$(sql vm \
	"SELECT all_visible FROM pg_visibility_map('orders', (SELECT (ctid::text::point)[0]::bigint FROM orders WHERE id = 19999))")" = t
check "vacuum leaves the active writer's block clear" test "$(sql vm \
	"SELECT NOT all_visible FROM pg_visibility_map('orders', (SELECT (ctid::text::point)[0]::bigint FROM orders WHERE id = 1))")" = t
check "the writer rolled back its update" test "$(sql vm "SELECT counter_a FROM orders WHERE id = 1")" = 1
finish
