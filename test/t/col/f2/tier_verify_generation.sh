#!/usr/bin/env bash
# Resident-byte verification fix:
# 1. Stale r->verified bits are never retained across cache eviction/refill within a live session.
# 2. Corrupt bytes fetched during a refill fail verification BEFORE publishing to the local/shared cache.
# 3. Restoring the object yields exact EXCEPT ALL parity in the same session.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 6
node_init tv 6 "autovacuum = off"
node_start tv || bail "start failed"
STORE=$(dir tv)/store
sql tv "CREATE EXTENSION pg_sift" \
	"CREATE FUNCTION evict_tier_cache(regclass) RETURNS bigint AS 'pg_sift', 'sift_test_tier_evict_cache' LANGUAGE C STRICT" \
	"CREATE TABLE ref_ev (id int8, ts timestamp NOT NULL, v int, pad text)" \
	"CREATE TABLE ev (id int8, ts timestamp NOT NULL, v int, pad text) USING sift_table" \
	"INSERT INTO ref_ev SELECT i, timestamp '2020-01-01' + i * interval '1 hour', i % 100, md5(i::text) FROM generate_series(1, 5000) i" \
	"INSERT INTO ev SELECT id, ts, v, pad FROM ref_ev" \
	"VACUUM (FREEZE) ev" \
	"SELECT sift.set_tier_policy('ev', 'file://$STORE', '30 days')" \
	"VACUUM ev" >/dev/null || bail "setup failed"

OBJ=$(sql tv "SELECT substr(location, 8) FROM sift.tier_status")
check "the part is in the store" test -f "$OBJ"

# Keep one backend session open so SiftTierRemote and its verified bitmap remain cached across queries
sess_open tv reader
sess_say reader "\\set VERBOSITY sqlstate"
sess_say reader "SELECT 'parity1=' || count(*) FROM ((SELECT id, ts, v, pad FROM ev EXCEPT ALL SELECT id, ts, v, pad FROM ref_ev) UNION ALL (SELECT id, ts, v, pad FROM ref_ev EXCEPT ALL SELECT id, ts, v, pad FROM ev)) d;"
wait_for "grep -q 'parity1=' $(dir tv)/reader.out" 30 || bail "initial read failed"
check "initial read in persistent session achieves exact EXCEPT ALL parity" grep -q '^parity1=0$' "$(dir tv)/reader.out"

# Evict the cached chunk(s) inside the same session while reader keeps SiftTierRemote open, then flip a byte in the object stream
sess_say reader "SELECT 'evicted=' || evict_tier_cache('ev');"
wait_for "grep -q 'evicted=' $(dir tv)/reader.out" 30 || bail "evict failed"
SIZE=$(wc -c <"$OBJ" | tr -d ' ')
AT=$((SIZE / 2))
ORIG=$(dd if="$OBJ" bs=1 skip="$AT" count=1 2>/dev/null | od -An -tx1 | tr -d ' \n')
FLIP=$([[ $ORIG == ff ]] && echo 00 || echo ff)
printf "\\x$FLIP" | dd of="$OBJ" bs=1 seek="$AT" conv=notrunc 2>/dev/null

# Same session reads again: must detect eviction/refill, re-verify, raise XX001, and NOT publish corrupt bytes
sess_say reader "SELECT sum(length(pad)) FROM ev; SELECT 'after_corrupt_done';"
wait_for "grep -q 'after_corrupt_done' $(dir tv)/reader.out" 30 || bail "corrupt read did not complete"
check "same open session catches corruption after eviction (XX001)" grep -q 'ERROR:  XX001' "$(dir tv)/reader.out"
check "corrupt refill publishes 0 unverified chunks to the cache" test "$(find "$(dir tv)/data" -name '*-00000000.chk' | wc -l)" == 0

# Restore the byte in the store; same session reads again and gets exact EXCEPT ALL parity
printf "\\x$ORIG" | dd of="$OBJ" bs=1 seek="$AT" conv=notrunc 2>/dev/null
sess_say reader "SELECT 'parity2=' || count(*) FROM ((SELECT id, ts, v, pad FROM ev EXCEPT ALL SELECT id, ts, v, pad FROM ref_ev) UNION ALL (SELECT id, ts, v, pad FROM ref_ev EXCEPT ALL SELECT id, ts, v, pad FROM ev)) d;"
wait_for "grep -q 'parity2=' $(dir tv)/reader.out" 30 || bail "restored read failed"
check "restored object reads with exact EXCEPT ALL parity in same session" grep -q '^parity2=0$' "$(dir tv)/reader.out"
sess_close reader

check "sift.check finds the table sound" test "$(sql tv "SELECT count(*) FROM sift.check('ev')")" == 0

finish
