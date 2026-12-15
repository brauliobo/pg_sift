#!/usr/bin/env bash
# Range planning & overfetch ceiling gate for tiered remote prefetch:
# verifies pure range coalescing bounds (<= 64 KiB gap, <= 12.5% overfetch, <= 2 MiB merged GET)
# and end-to-end HTTP Range GET traces against object_store_mock.py with exact EXCEPT ALL parity.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

python3 -c 'import ctypes; ctypes.CDLL("libcurl.so.4")' 2>/dev/null || { echo "1..0 # SKIP python3 or libcurl.so.4 is not on this host"; exit 0; }
plan 10
MOCK_PORT=$((SIFT_PORT + 11))
python3 "${SIFT_REPO:?}/test/t/table/f2/object_store_mock.py" "$MOCK_PORT" &
MOCK=$!
trap 'kill $MOCK 2>/dev/null; cleanup' EXIT
ctl() { curl -fsS "http://127.0.0.1:$MOCK_PORT/__ctl/$1"; }
wait_for "ctl count/GET >/dev/null 2>&1" 30 || bail "the mock store did not start"

export AWS_ACCESS_KEY_ID=TESTKEY AWS_SECRET_ACCESS_KEY=TESTSECRET AWS_REGION=us-east-1
unset AWS_ACCESS_KEY_ID_FILE AWS_SECRET_ACCESS_KEY_FILE AWS_SESSION_TOKEN
node_init rp 7 "sift.test_create_format1 = off
autovacuum = off"
node_start rp || bail "start failed"
ND=$(dir rp)
URI="s3://bucket/rplan"
EP="http://127.0.0.1:$MOCK_PORT"

sql rp "CREATE EXTENSION pg_sift" \
	"CREATE FUNCTION plan_ranges(int8[], int8[]) RETURNS text AS 'pg_sift', 'sift_test_tier_plan_ranges' LANGUAGE C STRICT" \
	"CREATE TABLE ev (id int8, ts timestamp NOT NULL, grp int, pad text) USING sift_table" \
	"CREATE TABLE ev_oracle (id int8, ts timestamp NOT NULL, grp int, pad text)" \
	"INSERT INTO ev SELECT i, timestamp '2020-01-01' + i * interval '1 second', (i - 1) / 5000, md5((i * 8)::text) || md5((i * 8 + 1)::text) || md5((i * 8 + 2)::text) || md5((i * 8 + 3)::text) FROM generate_series(1, 100000) i" \
	"INSERT INTO ev_oracle SELECT * FROM ev" \
	"VACUUM (FREEZE) ev" \
	"SELECT sift.set_tier_policy('ev', '$URI', '30 days', '$EP')" \
	"VACUUM ev" >/dev/null || bail "setup failed"

check "part tiered to object store" test "$(sql rp "SELECT count(*) FROM sift.tier_status")" -ge 1

# Pure range planner boundary checks (format: off:len:useful:gap,...)
# 1) 40 KiB gap across two 300 KiB ranges: gap <= 64 KiB and 40/600 = 6.67% <= 12.5% -> 1 merged GET
out=$(sql rp "SELECT plan_ranges(ARRAY[0, 348160]::int8[], ARRAY[307200, 307200]::int8[])")
check "gap <= 64 KiB and overfetch <= 12.5% merges into one GET" test "$out" == "0:655360:614400:40960"

# 2) 65 KiB gap across two 600 KiB ranges: overfetch < 12.5% but gap > 64 KiB -> split into 2 GETs
out=$(sql rp "SELECT plan_ranges(ARRAY[0, 680960]::int8[], ARRAY[614400, 614400]::int8[])")
check "gap > 64 KiB splits into two GETs" test "$out" == "0:614400:614400:0,680960:614400:614400:0"

# 3) 40 KiB gap across two 100 KiB ranges: gap <= 64 KiB but 40/200 = 20% > 12.5% -> split into 2 GETs
out=$(sql rp "SELECT plan_ranges(ARRAY[0, 143360]::int8[], ARRAY[102400, 102400]::int8[])")
check "overfetch > 12.5% splits into two GETs" test "$out" == "0:102400:102400:0,143360:102400:102400:0"

# 4) Three contiguous 1 MiB ranges -> split into 2 MiB + 1 MiB (<= 2 MiB merged GET ceiling)
out=$(sql rp "SELECT plan_ranges(ARRAY[0, 1048576, 2097152]::int8[], ARRAY[1048576, 1048576, 1048576]::int8[])")
check "merged GET capped at 2 MiB" test "$out" == "0:2097152:2097152:0,2097152:1048576:1048576:0"

# 5) Unsorted and overlapping ranges are deduplicated and merged cleanly
out=$(sql rp "SELECT plan_ranges(ARRAY[102400, 0, 51200]::int8[], ARRAY[102400, 102400, 102400]::int8[])")
check "unsorted overlapping ranges deduplicate cleanly" test "$out" == "0:204800:204800:0"

cache_clear() { find "$ND/data" -name '*.chk' -delete; }

# End-to-end full scan trace check: every Range GET <= 2 MiB and exact EXCEPT ALL parity
cache_clear
ctl trace_reset >/dev/null
diff_full=$(sql rp "SELECT count(*) FROM ((SELECT id, grp, pad FROM ev EXCEPT ALL SELECT id, grp, pad FROM ev_oracle) UNION ALL (SELECT id, grp, pad FROM ev_oracle EXCEPT ALL SELECT id, grp, pad FROM ev)) d")
check "full scan exact EXCEPT ALL parity" test "$diff_full" == "0"

full_trace=$(ctl trace)
max_get=$(echo "$full_trace" | awk 'NF==3 { if ($3 > m) m = $3 } END { print m + 0 }')
full_bytes=$(echo "$full_trace" | awk 'NF==3 { s += $3 } END { print s + 0 }')
check "every end-to-end Range GET obeys <= 2 MiB ceiling (max=$max_get)" test "$max_get" -gt 0 -a "$max_get" -le 2097152

# Selective zone-pruned scan: survivor-driven lookahead fetches strictly fewer bytes than full scan
cache_clear
ctl trace_reset >/dev/null
diff_sel=$(sql rp "SELECT count(*) FROM ((SELECT id, grp, pad FROM ev WHERE grp = 0 EXCEPT ALL SELECT id, grp, pad FROM ev_oracle WHERE grp = 0) UNION ALL (SELECT id, grp, pad FROM ev_oracle WHERE grp = 0 EXCEPT ALL SELECT id, grp, pad FROM ev WHERE grp = 0)) d")
sel_bytes=$(ctl trace | awk 'NF==3 { s += $3 } END { print s + 0 }')
check "selective scan exact EXCEPT ALL parity" test "$diff_sel" == "0"
check "selective scan fetches strictly fewer bytes than full scan ($sel_bytes < $full_bytes)" test "$sel_bytes" -gt 0 -a "$sel_bytes" -lt "$full_bytes"

finish
