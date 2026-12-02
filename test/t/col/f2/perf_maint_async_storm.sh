#!/usr/bin/env bash
# Pillar 4 TAP gate: hot-slab flush storm (compressed scale), async maintenance queue & pacer
# yielding under foreground pressure, and sift.vacuum_rewrite_limit incremental deferral.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP Format 2 only'; exit 0; fi
[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }

plan 14
node_init mas 1 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.test_create_format1 = off
sift.async_maintenance = off
sift.max_maint_workers = 2
max_worker_processes = 10
max_connections = 40"
node_start mas || bail "start failed"
D=$(dir mas)
sql mas "CREATE EXTENSION pg_sift" "CREATE EXTENSION pg_sift_test" >/dev/null || bail "extension failed"

# ---------------------------------------------------------------------------
# 4f. Hot-slab flush storm (compressed scale: 8 clients x 20 txns x 64 rows = 10,240 rows)
# ---------------------------------------------------------------------------
sql mas \
	"CREATE TABLE events_storm (id bigserial, tenant_id int NOT NULL, value_num int NOT NULL, label text NOT NULL) WITH (autovacuum_enabled = false)" \
	"CREATE INDEX events_storm_idx ON events_storm USING sift_col (id, tenant_id, value_num) WITH (key_order = 'tenant_id, id')" >/dev/null || bail "storm setup failed"

cat >"$D/storm.sql" <<'SQL'
SET sift.test_limits = 'f2_granule_rows=512,l0_slab_flush_rows=512';
INSERT INTO events_storm (tenant_id, value_num, label)
SELECT 1 + (g % 8), g * 3, 'p' FROM generate_series(1, 64) g;
SQL

wal0=$(sql mas "SELECT pg_current_wal_insert_lsn()")
pgbench -n -h "$(node_sock mas)" -p "$(port mas)" -U postgres -c 8 -j 4 -t 20 -f "$D/storm.sql" postgres >"$D/storm.log" 2>&1
pgb_rc=$?
wal1=$(sql mas "SELECT pg_current_wal_insert_lsn()")
wal_bytes=$(sql mas "SELECT pg_wal_lsn_diff('$wal1', '$wal0')::bigint")
storm_rows=$(sql mas "SELECT count(*) FROM events_storm")
storm_l0_parts=$(sql mas "SELECT count(*) FROM sift.parts('events_storm_idx') WHERE kind = 'immutable' AND level = 0")
diag "4f storm: rc=$pgb_rc rows=$storm_rows l0_parts=$storm_l0_parts wal_bytes=$wal_bytes"

check "4f: 8 concurrent writers completed without error" test "$pgb_rc" -eq 0
check "4f: all 10240 rows committed ($storm_rows)" test "$storm_rows" -eq 10240
check "4f: no cascade storm (l0_parts <= 3, got $storm_l0_parts)" test "$storm_l0_parts" -le 3
check "4f: WAL stayed bounded < 16MB ($wal_bytes bytes)" test "$wal_bytes" -lt $((16 * 1024 * 1024))
check "4f: sift.check clean after storm" test "$(sql mas "SELECT count(*) FROM sift.check('events_storm_idx', true)")" = "0"

# ---------------------------------------------------------------------------
# 4g. Async maintenance queue, pacer yielding under foreground pressure, and convergence
# ---------------------------------------------------------------------------
sql mas "ALTER SYSTEM SET sift.async_maintenance = on" >/dev/null
pg_ctl -D "$D/data" reload >/dev/null
wait_for "[[ \$(sql mas 'SHOW sift.async_maintenance') == on ]]" 10 || bail "async_maintenance reload failed"

# Verify pacer foreground & starve yield contract deterministically.
pacer_out=$(sql mas \
	"SELECT sift._test_pacer_reset()" \
	"SELECT sift._test_pacer_yield(3, 800000000000000)" \
	"SELECT sift._test_pacer_foreground(8000, 64) IS NOT NULL" \
	"SELECT sift._test_pacer_starve(1, 800000010000000)" \
	"SELECT sift._test_pacer_yield(3, 800000010500000)" \
	"SELECT sift._test_pacer_reset()" \
	"SELECT sift._test_pacer_yield(3, 800000020000000)" | tr '\n' '|')
diag "4g pacer: $pacer_out"
check "4g: pacer yields under foreground/starve pressure and clears after reset" test "$pacer_out" = "|f|t||t||f|"

# Build multi-partition dirty table and trigger async maintenance convergence via wait_stable.
sql mas \
	"SET sift.test_limits = 'f2_granule_rows=512'" \
	"SET maintenance_work_mem = '512kB'" \
	"CREATE TABLE orders_async (id int PRIMARY KEY, tenant_id int NOT NULL, value_num float8 NOT NULL, label text NOT NULL) WITH (autovacuum_enabled = false)" \
	"INSERT INTO orders_async SELECT g, 1 + (g * 773) % 200, (g % 500) / 10.0, md5(g::text) || md5((g * 7)::text) FROM generate_series(1, 20000) g" \
	"CREATE INDEX orders_async_idx ON orders_async USING sift_col (id, tenant_id, value_num, label) WITH (key_order = 'tenant_id, id')" \
	"VACUUM (FREEZE) orders_async" >/dev/null || bail "4g setup failed"

read -r enq0 comp0 < <(sql mas "SELECT enqueued || ' ' || completed FROM sift._test_maint_stats()")
sql mas "DELETE FROM orders_async WHERE id % 4 = 0" "VACUUM orders_async" >/dev/null || bail "4g delete/vacuum failed"
# Enqueue explicit maintenance via async queue and wait_stable until pending=0 and dead_rows=0.
sql mas "SELECT sift._test_maint_enqueue('orders_async_idx'::regclass::oid, 1)" >/dev/null
wait_stable mas "SELECT pending + (SELECT dead_rows FROM sift.status('orders_async_idx')) FROM sift._test_maint_stats()" 60 || bail "4g async maint did not converge"

read -r enq1 coal1 comp1 pend1 < <(sql mas "SELECT enqueued || ' ' || coalesced || ' ' || completed || ' ' || pending FROM sift._test_maint_stats()")
async_fails=$(sql mas "SELECT maint_failures FROM sift.status('orders_async_idx')")
async_dead=$(sql mas "SELECT dead_rows FROM sift.status('orders_async_idx')")
diag "4g maint_stats: enq=$((enq1 - enq0)) coal=$coal1 comp=$((comp1 - comp0)) pend=$pend1 fails=$async_fails dead=$async_dead"

check "4g: async queue enqueued and completed jobs (enq=$((enq1 - enq0)), comp=$((comp1 - comp0)))" \
	test $((enq1 - enq0)) -gt 0 -a $((comp1 - comp0)) -gt 0
check "4g: async queue drained (pending == 0, got $pend1)" test "$pend1" -eq 0
check "4g: zero maintenance failures and dead_rows == 0 (fails=$async_fails dead=$async_dead)" \
	test "$async_fails" -eq 0 -a "$async_dead" -eq 0
check "4g: sift.check clean after async maintenance" \
	test "$(sql mas "SELECT count(*) FROM sift.check('orders_async_idx', true)")" = "0"

# ---------------------------------------------------------------------------
# 4h. sift.vacuum_rewrite_limit incremental deferral + sift.maintain() completion
# ---------------------------------------------------------------------------
sql mas "ALTER SYSTEM SET sift.async_maintenance = off" >/dev/null
pg_ctl -D "$D/data" reload >/dev/null
wait_for "[[ \$(sql mas 'SHOW sift.async_maintenance') == off ]]" 10 || bail "async_maintenance disable failed"

sql mas \
	"SET sift.test_limits = 'f2_granule_rows=512'" \
	"SET maintenance_work_mem = '512kB'" \
	"CREATE TABLE orders_cap (id int PRIMARY KEY, tenant_id int NOT NULL, label text NOT NULL) WITH (autovacuum_enabled = false, parallel_workers = 2)" \
	"INSERT INTO orders_cap SELECT g, 1 + (5 - (g - 1) / 8000) * 50 + ((g * 773) % 50), md5(g::text) || md5((g * 3)::text) || md5((g * 7)::text) || md5((g * 11)::text) FROM generate_series(1, 48000) g" \
	"VACUUM (FREEZE) orders_cap" \
	"SET max_parallel_maintenance_workers = 2; SET min_parallel_table_scan_size = 0;" \
	"CREATE INDEX orders_cap_idx ON orders_cap USING sift_col (id, tenant_id, label) WITH (key_order = 'tenant_id, id')" >/dev/null || bail "4h setup failed"

sql mas "DELETE FROM orders_cap WHERE id % 4 = 0" >/dev/null
# Run autovacuum with a 1MB rewrite limit: defers excess parts while leaving index clean.
sql mas "ALTER SYSTEM SET autovacuum = on" "ALTER SYSTEM SET autovacuum_naptime = '1s'" "ALTER SYSTEM SET sift.vacuum_rewrite_limit = 1" >/dev/null
pg_ctl -D "$D/data" reload >/dev/null
wait_for "[[ \$(sql mas 'SHOW sift.vacuum_rewrite_limit') == 1MB ]]" 10 || bail "vacuum_rewrite_limit reload failed"
sql mas "ALTER TABLE orders_cap SET (autovacuum_enabled = true, autovacuum_vacuum_threshold = 1, autovacuum_vacuum_scale_factor = 0)" >/dev/null
wait_for "[[ \$(sql mas \"SELECT last_autovacuum IS NOT NULL FROM pg_stat_user_tables WHERE relname = 'orders_cap'\") == t ]]" 30 || bail "4h autovacuum did not finish"
sql mas "ALTER TABLE orders_cap SET (autovacuum_enabled = false)" "ALTER SYSTEM SET autovacuum = off" "ALTER SYSTEM SET sift.vacuum_rewrite_limit = 0" >/dev/null
pg_ctl -D "$D/data" reload >/dev/null
dead_after_cap=$(sql mas "SELECT dead_rows FROM sift.status('orders_cap_idx')")
check_after_cap=$(sql mas "SELECT count(*) FROM sift.check('orders_cap_idx', true)")
diag "4h after 1MB capped autovacuum: dead_rows=$dead_after_cap check_problems=$check_after_cap"

# Uncapped maintain finishes remaining rewrites and drops dead_rows to 0 with 0 orphans.
sql mas "SET sift.vacuum_rewrite_limit = 0" "SELECT sift.maintain('orders_cap_idx')" "SELECT sift.maintain('orders_cap_idx')" >/dev/null || bail "4h maintain failed"
dead_after_maint=$(sql mas "SELECT dead_rows FROM sift.status('orders_cap_idx')")
sweep_after_maint=$(sql mas "SELECT sift._test_f2_sweep('orders_cap_idx')")
diag "4h after maintain: dead_rows=$dead_after_maint sweep=$sweep_after_maint"

check "4h: capped autovacuum left index sound (problems=$check_after_cap)" test "$check_after_cap" -eq 0
check "4h: capped autovacuum deferred work and uncapped maintain cleared all dead rows (before=$dead_after_cap, after=$dead_after_maint)" \
	test "$dead_after_cap" -gt 0 -a "$dead_after_maint" -eq 0
check "4h: sweep reports 0 orphans after deferred rewrites" test "$sweep_after_maint" -eq 0
check "4h: sift.check clean after maintain" \
	test "$(sql mas "SELECT count(*) FROM sift.check('orders_cap_idx', true)")" = "0"

finish
