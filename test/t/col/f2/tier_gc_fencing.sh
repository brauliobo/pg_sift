#!/usr/bin/env bash
# Safe GC fencing for tiered objects:
#   1. Unrecognized/foreign object keys under the scope prefix are NEVER deleted by sweep.
#   2. Pinned reader (active REPEATABLE READ snapshot) fences physical deletion of retired objects.
#   3. Physical replication slot lag fences physical deletion of retired objects.
#   4. Cloned database (CREATE DATABASE ... TEMPLATE) reads source objects but never puts, marks, or deletes them.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 7
node_init gc 7 "sift.test_create_format1 = off
sift.format_version = '2.4'
autovacuum = off
wal_level = replica
max_replication_slots = 4
max_wal_senders = 4"
node_start gc || bail "start failed"
STORE=$(dir gc)/store
mkdir -p "$STORE"

sql gc "CREATE EXTENSION pg_sift" \
	"CREATE TABLE ev (id int8, ts timestamp NOT NULL, v int, pad text) USING sift_table" \
	"INSERT INTO ev SELECT i, timestamp '2020-01-01' + i * interval '1 hour', i % 100, md5(i::text) FROM generate_series(1, 4000) i" \
	"VACUUM (FREEZE) ev" \
	"SELECT sift.set_tier_policy('ev', 'file://$STORE', '30 days')" \
	"VACUUM ev" >/dev/null || bail "setup failed"

OBJ=$(sql gc "SELECT substr(location, 8) FROM sift.tier_status LIMIT 1")
SCOPE=$(dirname "$OBJ")
check "tiered v2 object exists" test -f "$OBJ"

# 1. Unrecognized/future-version key must NEVER be deleted by sweep
FOREIGN="$SCOPE/future-v3-keep.dat"
echo "keep-me" >"$FOREIGN"
sql gc "VACUUM ev" >/dev/null || bail "vacuum failed"
check "unrecognized object key is never deleted by sweep" test -f "$FOREIGN"

# 2. Clone database via CREATE DATABASE ... TEMPLATE: clone reads objects, never deletes/marks them
sql gc "CREATE DATABASE gc_clone TEMPLATE postgres" >/dev/null || bail "clone failed"
CLONE_CNT=$(psql -X -h "$(dir gc)/sock" -p "$(port gc)" -U postgres -d gc_clone -Atq -c "SELECT count(*) FROM ev")
check "cloned database reads tiered objects ($CLONE_CNT)" test "$CLONE_CNT" == 4000
psql -X -h "$(dir gc)/sock" -p "$(port gc)" -U postgres -d gc_clone -Atq -c "TRUNCATE ev; VACUUM ev;" >/dev/null 2>&1 || true
check "clone TRUNCATE + VACUUM does not delete or mark source objects" test -f "$OBJ" -a "$(find "$SCOPE" -name '*.orphan-*' | wc -l)" == 0
sql gc "DROP DATABASE gc_clone" >/dev/null || bail "drop clone failed"

# 3. Pinned reader + replication slot fencing on retired object
sql gc "SELECT pg_create_physical_replication_slot('gc_lag_slot', true)" >/dev/null || bail "slot failed"
# Place an aged orphan marker with a future LSN above the slot's restart_lsn
ORPHAN="$SCOPE/n999-p0-g999-v2.siftpart"
echo "retired-payload" >"$ORPHAN"
touch "$ORPHAN.orphan-1-ffffffffffffffff"

# Hold a REPEATABLE READ reader on ev while running VACUUM
sess_open gc reader
sess_say reader "BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT count(*) FROM ev; SELECT 'pinned';"
wait_for "grep -q pinned $(dir gc)/reader.out" 30 || bail "reader did not pin"
sql gc "VACUUM ev" >/dev/null || bail "vacuum under reader failed"
check "pinned reader + lagging slot fence physical deletion of retired object" test -f "$ORPHAN"
sess_say reader "COMMIT;"
sess_close reader

# Even after reader commits, lagging replication slot still fences deletion (lsn = ffffffffffffffff > slot_lsn)
sql gc "VACUUM ev" >/dev/null || bail "vacuum under slot failed"
check "lagging replication slot continues to fence physical deletion" test -f "$ORPHAN"

# Drop slot and replace marker with lsn=0 -> now deletion proceeds safely
sql gc "SELECT pg_drop_replication_slot('gc_lag_slot')" >/dev/null || bail "drop slot failed"
rm -f "$ORPHAN.orphan-1-ffffffffffffffff"
touch "$ORPHAN.orphan-1-0"
sql gc "VACUUM ev" >/dev/null || bail "final sweep failed"
check "retired object is deleted once reader and slot fences clear" test ! -e "$ORPHAN"

finish
