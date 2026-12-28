#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP Format 2 only'; exit 0; fi

plan 12
node_init cl 0 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.async_maintenance = on
sift.maintenance_naptime = 200
sift.max_maint_workers = 2"
node_start cl || bail "start failed"

sql cl "CREATE EXTENSION pg_sift" 	"CREATE TABLE orders (id int, score int, active bool)" 	"INSERT INTO orders SELECT g, g, g % 2 = 0 FROM generate_series(1, 40000) g" 	"CREATE INDEX orders_base ON orders USING sift_col (id, score, active) WITH (key_order = 'id')" 	"VACUUM (FREEZE, ANALYZE) orders" >/dev/null || bail "setup failed"

initial=$(sql cl "BEGIN" 	"CREATE INDEX orders_proj ON orders USING sift_proj (score DESC NULLS LAST) INCLUDE (id) WITH (populate = 'async') WHERE active" 	"SELECT state || ':' || live_rows FROM sift.status('orders_proj')" 	"COMMIT")
check "async creation publishes an empty building ledger" test "$initial" = "building:0"

populated() {
	[[ $(sql cl "SELECT state || ':' || live_rows FROM sift.status('orders_proj')") == "ready:20000" ]]
}
wait_for populated 30 || bail "derived refresh did not populate"
check "background refresh links the compressed base rows" populated

query="SELECT id, score FROM orders WHERE active ORDER BY score DESC NULLS LAST LIMIT 12"
sql cl "INSERT INTO orders VALUES (50000, 50000, true)" "DELETE FROM orders WHERE id = 100" >/dev/null || bail "write failed"
projected=$(sql cl "SET sift.enable_agg = on" "$query")
native=$(sql cl "SET sift.enable_agg = off" "$query")
check "mixed projection and base rows match SQL" test -n "$native" -a "$projected" = "$native"
mixed=$(sql cl "EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF) $query")
check "the plan reads both the projection and uncovered base rows" bash -c \
	'[[ "$1" == *"Projection: orders_proj"* && "$1" =~ Base[[:space:]]Rows[[:space:]]Read:[[:space:]][1-9] ]]' _ "$mixed"
json_plan=$(sql cl "EXPLAIN (FORMAT JSON) $query")
check "JSON EXPLAIN names the derived index and its projection parts" bash -c \
	'grep -qF "$2" <<< "$1" && grep -qF "$3" <<< "$1"' _ "$json_plan" '"Derived Index": "orders_proj"' '"Projection Parts Used":'
no_agg=$(sql cl "SET sift.enable_agg = off" "EXPLAIN (COSTS OFF) $query")
no_scan=$(sql cl "SET sift.enable_scan = off" "EXPLAIN (COSTS OFF) $query")
check "either planner setting can disable the projection scan" bash -c \
	'[[ -n "$1" && -n "$2" && "$1$2" != *"Sift Projection Scan"* ]]' _ "$no_agg" "$no_scan"

check "ledger and projection parts pass sift.check" \
	test "$(sql cl "SELECT count(*) FROM sift.check('orders_proj')")" = 0

sql cl "CREATE INDEX CONCURRENTLY orders_next ON orders USING sift_col (id, score, active)" >/dev/null || bail "replacement build failed"
sql cl "DROP INDEX orders_base" >/dev/null || bail "blue-green drop failed"
check "the dependency points to the replacement base" \
	test "$(sql cl "SELECT refobjid::regclass FROM pg_depend WHERE objid = 'orders_proj'::regclass AND refobjid = 'orders_next'::regclass AND deptype = 'n'")" = orders_next
rebound() {
	[[ $(sql cl "SELECT state || ':' || live_rows FROM sift.status('orders_proj')") == "ready:20000" ]]
}
wait_for rebound 30 || bail "derived refresh did not follow the replacement"
check "async refresh follows the replacement base" rebound
check "restrict protects the last covering base" test "$(sql cl "SELECT to_regclass('orders_next')")" = orders_next
if sql cl "DROP INDEX orders_next" >/dev/null 2>&1; then bail "last covering base was dropped"; fi

sql cl "ALTER SYSTEM SET sift.async_maintenance = off" "SELECT pg_reload_conf()" \
	"CREATE UNLOGGED TABLE restart_orders (id int)" \
	"CREATE INDEX restart_base ON restart_orders USING sift_col (id)" \
	"CREATE INDEX restart_proj ON restart_orders USING sift_proj (id) WITH (populate = 'async', refresh = 'manual')" >/dev/null || bail "unlogged setup failed"
pg_ctl -D "$(dir cl)/data" -m immediate -w stop >/dev/null || bail "crash failed"
node_start cl || bail "restart failed"
check "the reset init fork reports an unpopulated build" \
	test "$(sql cl "SELECT state || ':' || live_rows FROM sift.status('restart_proj')")" = building:0
sql cl "ALTER SYSTEM RESET sift.async_maintenance" "SELECT pg_reload_conf()" \
	"SET sift.async_maintenance = on" "INSERT INTO restart_orders VALUES (1)" >/dev/null || bail "write after restart failed"
restart_ready() {
	local st
	st=$(sql cl "SELECT state || ':' || live_rows FROM sift.status('restart_proj')")
	[[ $st == ready:0 || $st == ready:1 ]]
}
wait_for restart_ready 30 || bail "unlogged projection stayed empty after restart"
check "async population restarts from an empty init fork" restart_ready
