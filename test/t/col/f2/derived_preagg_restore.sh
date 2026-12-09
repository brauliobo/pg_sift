#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP Format 2 only'; exit 0; fi

plan 6
node_init pa 0 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.async_maintenance = on
sift.maintenance_naptime = 200
sift.max_maint_workers = 2"
node_start pa || bail "start failed"

sql pa "CREATE EXTENSION pg_sift" \
	"CREATE TABLE orders (id int, vendor int, amount int)" \
	"INSERT INTO orders SELECT g, g % 8, g % 137 FROM generate_series(1, 48000) g" \
	"CREATE INDEX orders_base ON orders USING sift_col (id, vendor, amount) WITH (preagg = 'off')" \
	"VACUUM (FREEZE, ANALYZE) orders" >/dev/null || bail "setup failed"

initial=$(sql pa "BEGIN" \
	"CREATE INDEX orders_summary ON orders USING sift_preagg (vendor) INCLUDE (amount) WITH (populate = 'async', granularity = 'global')" \
	"SELECT state || ':' || live_rows FROM sift.status('orders_summary')" \
	"SELECT seq_scan || ':' || seq_tup_read FROM pg_stat_xact_user_tables WHERE relid = 'orders'::regclass" \
	"COMMIT")
check "asynchronous creation publishes an empty ledger" test "$(head -n 1 <<<"$initial")" = building:0
check "asynchronous creation reads no heap tuples" test "$(tail -n 1 <<<"$initial")" = 0:0

populated() { [[ $(sql pa "SELECT state || ':' || live_rows FROM sift.status('orders_summary')") == ready:48000 ]]; }
wait_for populated 30 || bail "derived refresh did not populate"
check "maintenance fills the preaggregate ledger" populated

query="SELECT vendor, count(*), sum(amount) FROM orders GROUP BY vendor ORDER BY vendor"
native=$(sql pa "SET sift.enable_agg = off" "$query")
summary=$(sql pa "SET sift.agg_force = on" "$query")
check "summary and native aggregation agree" test "$summary" = "$native"

d=$(dir pa)
port=$(port pa)
pg_dump -h "$d/sock" -p "$port" -U postgres -Fc -f "$d/orders.dump" postgres || bail "dump failed"
node_init restored 1 "sift.async_maintenance = off"
node_start restored || bail "restore server start failed"
restored_sock=$(node_sock restored)
restored_port=$(port restored)
pg_restore -h "$restored_sock" -p "$restored_port" -U postgres --exit-on-error -j 2 -d postgres "$d/orders.dump" || bail "restore failed"
restored=$(sql restored "$query")
check "parallel restore recreates a usable preaggregate" test "$restored" = "$native"
check "restored index passes sift.check" test "$(sql restored "SELECT count(*) FROM sift.check('orders_summary')")" = 0
worker_idle() { [[ $(sql pa "SELECT count(*) FROM pg_stat_activity WHERE backend_type = 'sift maintenance'") == 0 ]]; }
wait_for worker_idle 30 || bail "maintenance worker did not drain its queue"
finish
