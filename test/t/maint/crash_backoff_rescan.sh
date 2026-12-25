#!/usr/bin/env bash
# After a restart with a leftover crash marker whose backoff exceeds the defer window,
# crash_seed_slot_backoff() must enqueue the backed-off slot with its real not_before so it
# lands in delay_heap rather than ready_max; otherwise sift_maint_due_soon_idx() stays true
# for the whole backoff and starves post-crash rescan of other dirty indexes.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 3
node_init cl 7 "autovacuum = off
shared_preload_libraries = 'pg_sift'
sift.async_maintenance = off
sift.test_create_format1 = off
sift.maintenance_naptime = 2000ms
log_min_messages = warning"
node_start cl || bail "start failed"
sql cl "CREATE EXTENSION pg_sift" >/dev/null || bail "setup failed"

sql cl \
	"CREATE TABLE facts (id int PRIMARY KEY, k1 int NOT NULL, val int NOT NULL)" \
	"INSERT INTO facts SELECT g, (g % 50) + 1, g % 100 FROM generate_series(1, 5000) g" \
	"CREATE INDEX facts_col ON facts USING sift_col (id, k1, val) WITH (key_order = 'k1')" \
	"CREATE TABLE other_facts (id int PRIMARY KEY, k1 int NOT NULL, val int NOT NULL)" \
	"INSERT INTO other_facts SELECT g, (g % 50) + 1, g % 100 FROM generate_series(1, 5000) g" \
	"CREATE INDEX other_col ON other_facts USING sift_col (id, k1, val) WITH (key_order = 'k1')" \
	"CREATE INDEX other_preagg ON other_facts USING sift_preagg (k1) INCLUDE (val) WITH (base = other_col, refresh = 'async', refresh_delay = 0)" \
	"VACUUM facts, other_facts" \
	"UPDATE other_facts SET val = val + 1 WHERE id <= 50" \
	"DELETE FROM other_facts WHERE id BETWEEN 51 AND 100" \
	"INSERT INTO other_facts SELECT 5000 + g, (g % 50) + 1, 50 FROM generate_series(1, 50) g" \
	"SELECT sift.maintain('other_col')" >/dev/null || bail "fixture load failed"

read -r db_oid rel_oid <<< "$(sql cl "SELECT d.oid, c.oid FROM pg_database d, pg_class c WHERE d.datname = current_database() AND c.relname = 'facts_col'" | tr '|' ' ')"
[[ -n "$db_oid" && -n "$rel_oid" ]] || bail "could not resolve oids"

# Plant a leftover crash marker for facts_col (kind=1 = SIFT_MK_SLAB_FLUSH, cnt=1 ->
# reap sets crashes=2 -> backoff = 2000ms << 2 = 8s > 5s defer window).
node_stop cl || bail "stop failed"
sed -i '/^sift\.async_maintenance/d' "$(dir cl)/data/postgresql.conf"
echo "sift.async_maintenance = on" >> "$(dir cl)/data/postgresql.conf"
mkdir -p "$(dir cl)/data/pg_sift/maint_crash"
printf "1\n" > "$(dir cl)/data/pg_sift/maint_crash/cnt_${db_oid}_${rel_oid}_1"
printf "%s %s 1 99999\n" "$db_oid" "$rel_oid" > "$(dir cl)/data/pg_sift/maint_crash/run_0"
node_start cl || bail "restart failed"

check "post-crash rescan refreshes healthy dirty derived index despite 8s crash backoff" \
	wait_for "test \"\$(sql cl \"SELECT dirty_granules FROM sift.status('other_preagg')\")\" = 0" 3

check "healthy derived index records last_maint_at" \
	test "$(sql cl "SELECT last_maint_at IS NOT NULL FROM sift.status('other_preagg')")" = t

check "backed-off slot still waits behind its backoff window" \
	test "$(sql cl "SELECT COALESCE(extract(epoch FROM (blocked_until - now())), 0) > 1 FROM sift.activity(true) WHERE relation = 'facts_col'::regclass AND job = 'slab_flush'")" = t

finish
