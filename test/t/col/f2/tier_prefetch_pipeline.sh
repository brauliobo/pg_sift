#!/usr/bin/env bash
# Async remote prefetch pipeline gate:
# - Concurrent GET progress through a concurrency barrier (persistent CURLM)
# - Individual completion publication past a held barrier + LIMIT cancellation
# - Strict 206 / Content-Range validation (missing, malformed, wrong start/end)
# - Rescan safety and exact EXCEPT ALL parity against a heap oracle.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

python3 -c 'import ctypes; ctypes.CDLL("libcurl.so.4")' 2>/dev/null || { echo "1..0 # SKIP python3 or libcurl.so.4 is not on this host"; exit 0; }
plan 13
MOCK_PORT=$((SIFT_PORT + 12))
python3 "${SIFT_REPO:?}/test/t/table/f2/object_store_mock.py" "$MOCK_PORT" &
MOCK=$!
trap 'kill $MOCK 2>/dev/null; cleanup' EXIT
ctl() { curl -fsS "http://127.0.0.1:$MOCK_PORT/__ctl/$1"; }
wait_for "ctl count/GET >/dev/null 2>&1" 30 || bail "the mock store did not start"

export AWS_ACCESS_KEY_ID=TESTKEY AWS_SECRET_ACCESS_KEY=TESTSECRET AWS_REGION=us-east-1
unset AWS_ACCESS_KEY_ID_FILE AWS_SECRET_ACCESS_KEY_FILE AWS_SESSION_TOKEN
node_init pp 7 "sift.test_create_format1 = off
autovacuum = off"
node_start pp || bail "start failed"
ND=$(dir pp)
URI="s3://bucket/pipe"
EP="http://127.0.0.1:$MOCK_PORT"

sql pp "CREATE EXTENSION pg_sift" \
	"CREATE TABLE ev (id int8, ts timestamp NOT NULL, v int, pad text) USING sift_table" \
	"CREATE TABLE ev_oracle (id int8, ts timestamp NOT NULL, v int, pad text)" \
	"INSERT INTO ev SELECT i, timestamp '2020-01-01' + i * interval '1 second', i % 1000, md5((i * 8)::text) || md5((i * 8 + 1)::text) || md5((i * 8 + 2)::text) || md5((i * 8 + 3)::text) FROM generate_series(1, 160000) i" \
	"INSERT INTO ev_oracle SELECT * FROM ev" \
	"VACUUM (FREEZE) ev" \
	"SELECT sift.set_tier_policy('ev', '$URI', '30 days', '$EP')" \
	"VACUUM ev" >/dev/null || bail "setup failed"

check "part tiered to object store" test "$(sql pp "SELECT count(*) FROM sift.tier_status")" -ge 1

cache_clear() { find "$ND/data" -name '*.chk' -delete; }

# 1) Concurrency barrier: mock holds prefetch GETs (lo >= 1, len >= 1 MiB) until >= 2 GETs are concurrently in flight
cache_clear
ctl trace_reset >/dev/null
ctl barrier/2/4000/0/1048576 >/dev/null
t0=$(python3 -c 'import time; print(int(time.monotonic()*1000))')
diff_par=$(sql pp "SELECT count(*) FROM ((SELECT id, v, pad FROM ev EXCEPT ALL SELECT id, v, pad FROM ev_oracle) UNION ALL (SELECT id, v, pad FROM ev_oracle EXCEPT ALL SELECT id, v, pad FROM ev)) d")
t1=$(python3 -c 'import time; print(int(time.monotonic()*1000))')
elapsed=$((t1 - t0))
max_inf=$(ctl max_inflight)
check "concurrent prefetch trips 2-way barrier with max_inflight >= 2 (got $max_inf)" test "$max_inf" -ge 2
check "full scan through concurrency barrier finishes quickly (${elapsed}ms < 3500ms)" test "$elapsed" -lt 3500
check "full scan through concurrency barrier has exact EXCEPT ALL parity" test "$diff_par" == "0"

# 2) Progress past a held barrier + LIMIT cancellation:
# Hold any GET at offset >= 2000000 for 5000ms. LIMIT 10 only needs the first GET;
# it must publish the first GET individually without waiting for the held speculative GETs,
# and cancel the held GETs when LIMIT closes the scan.
cache_clear
ctl trace_reset >/dev/null
ctl barrier/2/4000/0/1048576 >/dev/null
ctl hold_range/2000000/5000/1048576 >/dev/null
t0=$(python3 -c 'import time; print(int(time.monotonic()*1000))')
got_lim=$(sql pp "SELECT count(*) FROM (SELECT id, v, pad FROM ev LIMIT 10) q")
t1=$(python3 -c 'import time; print(int(time.monotonic()*1000))')
lim_ms=$((t1 - t0))
wait_for "test \$(ctl cancelled) -ge 1" 5 || true
lim_max_inf=$(ctl max_inflight)
lim_cancelled=$(ctl cancelled)
ctl release >/dev/null
check "LIMIT 10 returns 10 rows past a held speculative barrier" test "$got_lim" == "10"
check "LIMIT 10 completes without waiting for held barrier (${lim_ms}ms < 3000ms)" test "$lim_ms" -lt 3000
check "LIMIT 10 dispatched concurrent speculative GETs and cancelled them (max_inflight=$lim_max_inf cancelled=$lim_cancelled)" test "$lim_max_inf" -ge 2 -a "$lim_cancelled" -ge 1

# 3) Strict Content-Range validation: missing, malformed, wrong_start, wrong_end are all rejected
for mode in missing malformed wrong_start wrong_end; do
	cache_clear
	ctl trace_reset >/dev/null
	ctl "bad_cr/$mode" >/dev/null
	out=$(sql pp "SELECT sum(v) FROM ev" 2>&1)
	ctl bad_cr/off >/dev/null
	check "bad Content-Range ($mode) is rejected" bash -c '[[ $1 == *"Content-Range"* ]]' _ "$out"
done

# 4) Rescan safety + recovery after fault injection + sift.check
cache_clear
ctl trace_reset >/dev/null
rescan_n=$(sql pp "SELECT count(*) FROM (VALUES (1), (2), (3)) t(x), LATERAL (SELECT id FROM ev LIMIT 5) q")
check "lateral rescan with LIMIT completes cleanly" test "$rescan_n" == "15"
check "sift.check reports table sound" test "$(sql pp "SELECT count(*) FROM sift.check('ev')")" == "0"

finish
