#!/usr/bin/env bash
# A slab whose flush waits on a reader's horizon stays scheduled: it drains once the reader leaves, with no new writer, for one partition and for many.
. "${SIFT_REPO:?}/test/t/lib/common.bash"
if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then echo '1..0 # SKIP Format 2 testing'; exit 0; fi

plan 12
node_init grace 4 "autovacuum = off
shared_preload_libraries = 'pg_sift'
sift.async_maintenance = on
sift.max_maint_workers = 2
sift.max_derived_workers = 1
sift.maintenance_naptime = 200
sift.test_limits = 'l0_slab_flush_rows=512'"
node_start grace || bail "start"
sql grace <<'SQL' >/dev/null || bail "fixture"
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.async_maintenance = off;
CREATE TABLE samples(id int PRIMARY KEY, grp int, val int);
CREATE INDEX source_idx ON samples USING sift_col(id,grp,val)
 WITH(key_order='id',preagg='off',track_changes='ctid');
CREATE TABLE events(id bigint PRIMARY KEY, grp int, val int);
CREATE INDEX events_idx ON events USING sift_col(id,grp,val)
 WITH(key_order='id',preagg='off',track_changes='ctid');
SELECT sift._test_f2_split_many('events_idx',1,NULL,7,100);
SQL
nparts=$(sql grace "SELECT partitions FROM sift.status('events_idx')")
diag "events_idx partitions=$nparts"
check "the multi-partition fixture has several partitions" test "$nparts" -eq 8

stats() { sql grace "SELECT concat_ws('|',attempts,l0_slabs) FROM sift._test_maint_rel_stats('$1',false,'slab_flush'),sift.status('$1')"; }
idle() { [[ $(sql grace "SELECT attempts>0 AND NOT EXISTS(SELECT FROM sift_internal.maint_queue() WHERE NOT queued)
 FROM sift._test_maint_rel_stats('$1',false,'slab_flush')") == t ]]; }
slabs() { sql grace "SELECT l0_slabs FROM sift.status('$1')"; }
drained() { [[ $(sql grace "SELECT pending=0 FROM sift._test_maint_stats()") == t && $(slabs "$1") == 0 ]]; }
wal() { sql grace "SELECT pg_current_wal_insert_lsn()"; }
wal_since() { sql grace "SELECT pg_wal_lsn_diff(pg_current_wal_insert_lsn(),'$1')"; }

# One partition: the reader's xid precedes the inserter's, so the slab waits on it
sql grace "SELECT * FROM sift._test_maint_rel_stats('source_idx',true,'slab_flush')" >/dev/null
tap_tx_hold grace reader "BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT pg_current_xact_id(),count(*) FROM samples"
sql grace "INSERT INTO samples SELECT i,i%8,i%17 FROM generate_series(1,128) i" >/dev/null || bail "insert"
wait_for "idle source_idx" 15 || bail "no dispatch"
held=$(stats source_idx)
diag "one partition held attempts|slabs=$held"
check "one slab waits on the reader" test "${held##*|}" = 1
lsn=$(wal)
tap_tx_release reader
wait_for "drained source_idx" 15
read -r attempts left <<<"$(stats source_idx | tr '|' ' ')"
diag "one partition released attempts=$attempts slabs=$left wal=$(wal_since "$lsn")"
check "the waiting slab drains with no new writer" test "$left" -eq 0
check "at most two attempts for the waiting slab" test "$attempts" -le 2

# Many partitions: one row lands in each, under one reader
sql grace "SELECT * FROM sift._test_maint_rel_stats('events_idx',true,'slab_flush')" >/dev/null
tap_tx_hold grace reader "BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT pg_current_xact_id(),count(*) FROM events"
sql grace "INSERT INTO events SELECT i*100+1,i,i FROM generate_series(0,7) i" >/dev/null || bail "insert many"
wait_for "idle events_idx" 15 || bail "no dispatch for many"
held=$(stats events_idx)
held_q=$(sql grace "SELECT coalesce(string_agg(part_id||':'||last_outcome||':'||last_skip,',' ORDER BY part_id),'')
 FROM sift_internal.maint_queue() WHERE relation='events_idx'::regclass AND job='slab_flush'")
diag "many partitions held attempts|slabs=$held q=$held_q"
check "a slab waits in every partition" test "${held##*|}" -ge "$nparts"
lsn=$(wal)
tap_tx_release reader
wait_for "drained events_idx" 15
read -r attempts left <<<"$(stats events_idx | tr '|' ' ')"
part_attempts=$(sql grace "SELECT sift._test_maint_part_attempts('events_idx','slab_flush')")
diag "many partitions released attempts=$attempts slabs=$left wal=$(wal_since "$lsn") parts=$part_attempts"
check "every waiting slab drains with no new writer" test "$left" -eq 0
check "at most two attempts per waiting partition" test "$attempts" -le $((2 * nparts))

# Growth past the threshold makes the slab due while the reader still holds the horizon
sql grace "SELECT * FROM sift._test_maint_rel_stats('source_idx',true,'slab_flush')" >/dev/null
tap_tx_hold grace reader "BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT pg_current_xact_id(),count(*) FROM samples"
sql grace "INSERT INTO samples SELECT i,i%8,i%17 FROM generate_series(1001,1064) i" >/dev/null || bail "small insert"
wait_for "idle source_idx" 15 || bail "no dispatch for growth"
check "a small slab waits on the reader" test "$(slabs source_idx)" = 1
sql grace "INSERT INTO samples SELECT i,i%8,i%17 FROM generate_series(1065,1400) i" >/dev/null || bail "growth insert"
wait_for "drained source_idx" 15
check "a slab past the threshold drains under the reader" test "$(slabs source_idx)" = 0
tap_tx_release reader

sql grace "SELECT sift._test_maint_enqueue('source_idx',1)" >/dev/null || bail "control wake"
wait_for "drained source_idx" 15 || bail "control did not settle"
check "the queue stays empty after a fresh wake" test "$(sql grace "SELECT pending FROM sift._test_maint_stats()")" = 0
check "all rows remain readable" test "$(sql grace "SELECT count(*) FROM samples")" = 528
check "every event row remains readable" test "$(sql grace "SELECT count(*),sum(val) FROM events WHERE id>0")" = "8|28"
finish
