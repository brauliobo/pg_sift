#!/usr/bin/env bash
# Concurrent lease-slot eviction (slot_take -> retire_pool) must serialize with
# sift_lease_page_drain() so sift_fsm_sweep_orphans() cannot see in-flight leased
# metadata pages as orphans, quarantine them, and later double-free them in flip()
# after retire_pool() publishes the same pages into t->retired.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 5

node_init primary 2 "wal_level = replica
max_wal_senders = 4
max_replication_slots = 4
wal_keep_size = 256MB
hot_standby = on
autovacuum = off
shared_preload_libraries = 'pg_sift'
sift.async_maintenance = off
sift.test_create_format1 = off
sift.standby_conflicts = on"
node_start primary || bail "primary start failed"

sql primary "CREATE EXTENSION pg_sift" "CREATE EXTENSION pg_sift_test" \
	"CREATE TABLE h (id int NOT NULL, v int NOT NULL) WITH (autovacuum_enabled = off)" \
	"INSERT INTO h SELECT g, g % 100 FROM generate_series(1, 20000) g" \
	"CREATE INDEX h_col ON h USING sift_col (id, v)" \
	>/dev/null || bail "setup failed"

# Grow metadata slabs with real L0 parts so meta_free >> reserve + 1 and
# meta_pool_refill() populates h_col's metadata lease pool.
for cyc in $(seq 1 12); do
	base=$((cyc * 10000))
	sql primary \
		"INSERT INTO h SELECT $base + g, g % 100 FROM generate_series(1, 50) g" \
		"SELECT * FROM sift.promote('h_col')" \
		>/dev/null || bail "warmup cycle $cyc failed"
done

node_clone primary standby 3 "shared_preload_libraries = 'pg_sift'
hot_standby = on
hot_standby_feedback = off
max_standby_streaming_delay = '2s'
wal_receiver_status_interval = '1s'"
node_start standby || bail "standby start failed"
catchup primary standby || bail "initial catchup failed"

# Refill the metadata lease pool with a real INSERT (leaves unused leased pages
# in s->pool, just like normal OLTP writes in production), then arm an orphan sweep.
sql primary \
	"INSERT INTO h SELECT 900000 + g, g % 100 FROM generate_series(1, 50) g" \
	"SELECT sift._test_f2_note_orphans('h_col')" \
	>/dev/null || bail "pool refill failed"

# Evict h_col's lease slot while pausing inside retire_pool() between clearing
# s->pool.word and inserting the drained pages into t->retired.
evict_out="$(node_sock primary)/evict.out"
(
	sql primary \
		"SET sift.test_dsm_fail = 'lease_retire_pause'" \
		"SELECT sift._test_f2_lease_evict('h_col')" >"$evict_out"
) &
evict_pid=$!

sleep 0.1
swept=$(sql primary "SELECT sift._test_f2_sweep('h_col')")
wait "$evict_pid" || bail "evict worker failed"
evicted=$(cat "$evict_out")

check "eviction actually retired leased metadata pages (evicted=$evicted)" test -n "$evicted" -a "$evicted" -gt 0
check "orphan sweep sees 0 orphans during concurrent lease eviction (swept=$swept)" test "$swept" = "0"

# Stop standby and advance XID so quarantine matures immediately, then drain
# retired lease pool (via sweep) and reclaim quarantine. Without claim_lock
# serialization, this hits XX002: "Metadata block ... is freed twice." in flip().
node_stop standby || bail "standby stop failed"
sql primary "SELECT txid_current()" >/dev/null

out=$(sql primary "SELECT sift._test_f2_sweep('h_col')" "SELECT sift._test_f2_reclaim('h_col')" 2>&1)
rc=$?
check "post-eviction sweep and reclaim succeed without metadata double-free ($out)" test "$rc" -eq 0

problems=$(sql primary "SELECT problem FROM sift.check('h_col', true)" 2>&1)
check "sift.check is clean after sweep and tail_shrink ($problems)" test -z "$problems"

cnt=$(sql primary "SELECT count(*) FROM h")
check "table row count intact ($cnt)" test "$cnt" = "20650"
