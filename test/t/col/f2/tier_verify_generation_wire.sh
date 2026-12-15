#!/usr/bin/env bash
# Cache verification binding to exact resident bytes + slot generation:
#   1. A session reads a tiered part (verifying its ranges and populating the local cache).
#   2. Cache is evicted/reopened and a byte of the remote stream is corrupted in the store.
#   3. Re-reading in the SAME session refills from the store -> MUST detect corruption (XX001)
#      — never bypassed by stale verification bits — and MUST NOT publish the corrupted chunk to cache.
#   4. Restoring the byte makes the read succeed cleanly.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

python3 -c 'import ctypes; ctypes.CDLL("libcurl.so.4")' 2>/dev/null || { echo "1..0 # SKIP python3 or libcurl.so.4 is not on this host"; exit 0; }
plan 6
MOCK_PORT=$((SIFT_PORT + 10))
python3 "${SIFT_REPO:?}/test/t/table/f2/object_store_mock.py" "$MOCK_PORT" &
MOCK=$!
trap 'kill $MOCK 2>/dev/null; cleanup' EXIT
ctl() { curl -fsS "http://127.0.0.1:$MOCK_PORT/__ctl/$1"; }
wait_for "ctl count/GET >/dev/null 2>&1" 30 || bail "the mock store did not start"

export AWS_ACCESS_KEY_ID=AKIDTEST AWS_SECRET_ACCESS_KEY=secret AWS_REGION=us-east-1
node_init vg 7 "sift.test_create_format1 = off
sift.format_version = '2.4'
autovacuum = off"
node_start vg || bail "start failed"
ND=$(dir vg)
EP="http://127.0.0.1:$MOCK_PORT"

sql vg "CREATE EXTENSION pg_sift" \
	"CREATE TABLE ev (id int8, ts timestamp NOT NULL, v int, pad text) USING sift_table" \
	"INSERT INTO ev SELECT i, timestamp '2020-01-01' + i * interval '1 hour', i % 100, md5(i::text) || md5((i + 1)::text) FROM generate_series(1, 8000) i" \
	"VACUUM (FREEZE) ev" \
	"SELECT sift.set_tier_policy('ev', 's3://bucket/pre', '30 days', '$EP')" \
	"VACUUM ev" >/dev/null || bail "setup failed"

KEY1=$(sql vg "SELECT substr(location, length('s3://') + 1) FROM sift.tier_status LIMIT 1")
check "remote v2 part uploaded" test -n "$KEY1"
WANT1=$(sql vg "SELECT md5(string_agg(id || ':' || v || ':' || pad, ',' ORDER BY id)) FROM ev")

# Single persistent session: warm read -> retire/evict cache + flip byte in stream (offset 1024)
# -> re-read in same session refills from store -> must fail XX001
OUT=$(sql vg "\\set VERBOSITY sqlstate" \
	"SELECT md5(string_agg(id || ':' || v || ':' || pad, ',' ORDER BY id)) FROM ev" \
	"UPDATE sift.tier_policies SET cache_mb = 32" \
	"ALTER TABLE sift.tier_policies SET (fillfactor = 100)" \
	"\\! find '$ND/data' -name '*.chk' -delete && curl -fsS http://127.0.0.1:$MOCK_PORT/__ctl/flip/1024/$KEY1 >/dev/null" \
	"SELECT md5(string_agg(id || ':' || v || ':' || pad, ',' ORDER BY id)) FROM ev" 2>&1)
FIRST_LINE=$(head -1 <<<"$OUT")
check "initial warm read in session matches baseline" test "$FIRST_LINE" == "$WANT1"
check "post-eviction refill detects corrupted stream byte as XX001" test "${OUT##*ERROR:  }" == XX001

# Verify corrupted chunk was NOT published: no chunk 0 file exists and a fresh read still fails XX001
CHUNK0=$(find "$ND/data" -name '*-00000000.chk' | wc -l)
OUT2=$(sql vg "\\set VERBOSITY sqlstate" "SELECT md5(string_agg(id || ':' || v || ':' || pad, ',' ORDER BY id)) FROM ev" 2>&1)
check "corrupted chunk was never published to local cache ($CHUNK0)" test "$CHUNK0" -eq 0 -a "${OUT2##*ERROR:  }" == XX001

# Restore byte -> read succeeds cleanly
ctl "flip/1024/$KEY1" >/dev/null
check "restored object reads identically" test "$(sql vg "SELECT md5(string_agg(id || ':' || v || ':' || pad, ',' ORDER BY id)) FROM ev")" == "$WANT1"
check "sift.check finds the table sound" test "$(sql vg "SELECT count(*) FROM sift.check('ev')")" == 0

finish
