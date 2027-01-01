#!/usr/bin/env bash
# Format 2.4 Remote Object v2 (SIFT_F24_REMOTE_OBJECT_V2):
#   - A pruned cold query answers from the local part time bounds and performs 0 GETs and 0 HEADs
#   - Cold open of a query that reads the part performs 1 metadata GET and 0 HEADs (bounded <= 64 KiB metadata root via SiftTierRefV2)
#   - Warm reopen performs 0 GETs and 0 HEADs
#   - Selective column read fetches 64 KiB cache chunks (not the whole object)
#   - Bad Content-Range header is rejected as data_corrupted (XX001)
#   - Mock server releases its global lock during blocking transfers (concurrent GET barrier passes)
. "${SIFT_REPO:?}/test/t/lib/common.bash"

python3 -c 'import ctypes; ctypes.CDLL("libcurl.so.4")' 2>/dev/null || { echo "1..0 # SKIP python3 or libcurl.so.4 is not on this host"; exit 0; }
[[ -n ${SIFT_TESTING:-} ]] || { echo "1..0 # SKIP needs pg_sift_test"; exit 0; }

plan 10
MOCK_PORT=$((SIFT_PORT + 9))
python3 "${SIFT_REPO:?}/test/t/table/f2/object_store_mock.py" "$MOCK_PORT" &
MOCK=$!
trap 'kill $MOCK 2>/dev/null; cleanup' EXIT
ctl() { curl -fsS "http://127.0.0.1:$MOCK_PORT/__ctl/$1"; }
wait_for "ctl count/GET >/dev/null 2>&1" 30 || bail "the mock store did not start"

export AWS_ACCESS_KEY_ID=AKIDTEST AWS_SECRET_ACCESS_KEY=secret AWS_REGION=us-east-1
node_init fo 7 "sift.test_create_format1 = off
sift.format_version = '2.4'
autovacuum = off"
node_start fo || bail "start failed"
ND=$(dir fo)
EP="http://127.0.0.1:$MOCK_PORT"

sql fo "CREATE EXTENSION pg_sift_test CASCADE" \
	"CREATE FUNCTION tier_ref_info(regclass, int8) RETURNS text AS 'pg_sift', 'sift_test_tier_ref_info' LANGUAGE C STRICT" \
	"CREATE TABLE metrics (id int8, ts timestamp NOT NULL, a int, b int, pad text) USING sift_table" \
	"INSERT INTO metrics SELECT i, timestamp '2020-01-01' + i * interval '1 minute', i % 100, (i * 7) % 1000, md5(i::text) || md5((i + 1)::text) || md5((i + 2)::text) FROM generate_series(1, 25000) i" \
	"VACUUM (FREEZE) metrics" \
	"SELECT sift.set_tier_policy('metrics', 's3://bucket/pre', '30 days', '$EP')" \
	"VACUUM metrics" >/dev/null || bail "setup failed"

GEN=$(sql fo "SELECT part_gen FROM sift.tier_status LIMIT 1")
INFO=$(sql fo "SELECT tier_ref_info('metrics', $GEN)")
diag "ref_info=$INFO"
check "tiered part uses Format 2.4 Remote Object v2 with compat bit 49" bash -c '[[ $1 == v2:*compat_v2=1 ]]' _ "$INFO"

# The part time bounds live in the local descriptor: a pruned query answers 0 without opening the remote object
find "$ND/data" -name '*.chk' -delete
ctl reset_stats >/dev/null
pruned_sql="SELECT count(*) FROM metrics WHERE ts < timestamp '2019-01-01'"
sql fo "EXPLAIN (COSTS OFF) $pruned_sql" >/dev/null || bail "count plan failed"
check "planning a filtered count samples no remote parts" test "$(ctl count/GET)|$(ctl count/HEAD)" = "0|0"
PRUNED=$(sql fo "$pruned_sql") || bail "pruned cold query failed"
PRUNED_GETS=$(ctl count/GET)
PRUNED_HEADS=$(ctl count/HEAD)
diag "pruned_cold: count=$PRUNED GET=$PRUNED_GETS HEAD=$PRUNED_HEADS trace=$(ctl trace | tr '\n' ';')"
check "pruned cold query returns 0 from local part bounds and performs 0 GETs and 0 HEADs" test "$PRUNED" -eq 0 -a "$PRUNED_GETS" -eq 0 -a "$PRUNED_HEADS" -eq 0

# Cold open: a query that reads the part fetches the metadata root once
find "$ND/data" -name '*.chk' -delete
ctl reset_stats >/dev/null
sql fo "SELECT count(*) FROM metrics" >/dev/null || bail "cold open query failed"
COLD_GETS=$(ctl count/GET)
COLD_HEADS=$(ctl count/HEAD)
diag "cold_open: GET=$COLD_GETS HEAD=$COLD_HEADS trace=$(ctl trace | tr '\n' ';')"
check "cold open performs 1 metadata GET and 0 HEADs" test "$COLD_GETS" -eq 1 -a "$COLD_HEADS" -eq 0

# Warm reopen: new backend session opens the same part with 0 GETs and 0 HEADs
ctl reset_stats >/dev/null
sql fo "SELECT count(*) FROM metrics" >/dev/null || bail "warm reopen query failed"
WARM_GETS=$(ctl count/GET)
WARM_HEADS=$(ctl count/HEAD)
check "warm reopen performs 0 GETs and 0 HEADs" test "$WARM_GETS" -eq 0 -a "$WARM_HEADS" -eq 0

# Selective 64 KiB read: reading only id + a (not pad) fetches far less than the whole object
OBJ_BYTES=$(sql fo "SELECT bytes FROM sift.tier_status LIMIT 1" 2>/dev/null || sql fo "SELECT byte_len FROM sift.tier_status LIMIT 1")
ctl reset_stats >/dev/null
SUM_A=$(sql fo "SELECT sum(a) FROM metrics WHERE id % 2 = 0")
TRACE=$(ctl trace)
FETCHED=$(awk '{s += $3} END {print s + 0}' <<<"$TRACE")
diag "selective read: sum_a=$SUM_A obj_bytes=$OBJ_BYTES fetched=$FETCHED"
check "selective column read fetches less than whole object ($FETCHED < $OBJ_BYTES)" test "$FETCHED" -gt 0 -a "$FETCHED" -lt "$OBJ_BYTES"

# Bad Content-Range header injection is rejected as data_corrupted (XX001)
find "$ND/data" -name '*.chk' -delete
ctl bad_range/1 >/dev/null
out=$(sql fo "\\set VERBOSITY sqlstate" "SELECT sum(a) FROM metrics WHERE id % 2 = 0" 2>&1)
ctl bad_range/0 >/dev/null
check "mismatched Content-Range is rejected as XX001" test "${out##*ERROR:  }" == XX001

# Uncorrupted read still succeeds after turning bad_range off
check "read succeeds cleanly after bad_range cleared" test "$(sql fo "SELECT sum(a) FROM metrics WHERE id % 2 = 0")" == "$SUM_A"

# Mock server concurrency: two parallel GETs meet at barrier(2) without deadlocking on a global lock
KEY=$(ctl keys | head -1)
ctl reset_stats >/dev/null
ctl barrier/2 >/dev/null
curl -fsS -H "Range: bytes=0-63" "http://127.0.0.1:$MOCK_PORT$KEY" >/dev/null &
P1=$!
curl -fsS -H "Range: bytes=0-63" "http://127.0.0.1:$MOCK_PORT$KEY" >/dev/null &
P2=$!
wait $P1 $P2
CONC=$(ctl concurrency)
ctl barrier/0 >/dev/null
MAX_INFLIGHT=${CONC#* }
check "mock server executes concurrent GETs without global reply lock ($CONC)" test "$MAX_INFLIGHT" -ge 2

check "sift.check finds the table sound" test "$(sql fo "SELECT count(*) FROM sift.check('metrics')")" == 0
finish
