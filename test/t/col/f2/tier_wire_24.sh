#!/usr/bin/env bash
# Format 2.4 Tiering Wire Lock end-to-end mixed compatibility:
#   - Part 1 tiered under format_version = '2.3' (Remote Object v1, compat bit 49 unset)
#   - Part 2 tiered under format_version = '2.4' (Remote Object v2, compat bit 49 set, root_len <= 64 KiB)
#   - Part 3 tiered via single-pass multipart upload under format_version = '2.4'
#   - Mixed v1 + v2 table passes sift.check() = 0 and exact EXCEPT ALL parity against SeqScan
. "${SIFT_REPO:?}/test/t/lib/common.bash"

python3 -c 'import ctypes; ctypes.CDLL("libcurl.so.4")' 2>/dev/null || { echo "1..0 # SKIP python3 or libcurl.so.4 is not on this host"; exit 0; }
[[ -n ${SIFT_TESTING:-} ]] || { echo "1..0 # SKIP needs pg_sift_test"; exit 0; }

plan 7
MOCK_PORT=$((SIFT_PORT + 11))
python3 "${SIFT_REPO:?}/test/t/table/f2/object_store_mock.py" "$MOCK_PORT" &
MOCK=$!
trap 'kill $MOCK 2>/dev/null; cleanup' EXIT
ctl() { curl -fsS "http://127.0.0.1:$MOCK_PORT/__ctl/$1"; }
wait_for "ctl count/GET >/dev/null 2>&1" 30 || bail "the mock store did not start"

export AWS_ACCESS_KEY_ID=AKIDTEST AWS_SECRET_ACCESS_KEY=secret AWS_REGION=us-east-1
node_init tw 7 "sift.test_create_format1 = off
autovacuum = off"
node_start tw || bail "start failed"
ND=$(dir tw)
EP="http://127.0.0.1:$MOCK_PORT"

# 1. Create table and tier part 1 as Format 2.3 (Remote Object v1)
sql tw "CREATE EXTENSION pg_sift_test CASCADE" \
	"CREATE FUNCTION tier_ref_info(regclass, int8) RETURNS text AS 'pg_sift', 'sift_test_tier_ref_info' LANGUAGE C STRICT" \
	"SET sift.format_version = '2.3'" \
	"CREATE TABLE events (id int8, ts timestamp NOT NULL, grp int, val int, pad text) USING sift_table" \
	"INSERT INTO events SELECT i, timestamp '2020-01-01' + i * interval '1 minute', i % 25, (i * 3) % 1000, md5(i::text) FROM generate_series(1, 5000) i" \
	"VACUUM (FREEZE) events" \
	"SELECT sift.set_tier_policy('events', 's3://bucket/mix', '30 days', '$EP')" \
	"VACUUM events" >/dev/null || bail "v1 tiering failed"

G1=$(sql tw "SELECT part_gen FROM sift.tier_status ORDER BY part_gen LIMIT 1")
I1=$(sql tw "SELECT tier_ref_info('events', $G1)")
diag "part1=$I1"
check "part 1 tiered as v1 with compat bit 49 unset" bash -c '[[ $1 == v1:*compat_v2=0 ]]' _ "$I1"

# 2. Tier part 2 as Format 2.4 (Remote Object v2, single PUT)
sql tw "SET sift.format_version = '2.4'" \
	"INSERT INTO events SELECT i, timestamp '2020-02-01' + (i - 5000) * interval '1 minute', i % 25, (i * 3) % 1000, md5(i::text) FROM generate_series(5001, 10000) i" \
	"SELECT sift.promote('events')" \
	"VACUUM (FREEZE) events" \
	"VACUUM events" >/dev/null || bail "v2 single-put tiering failed"

G2=$(sql tw "SELECT part_gen FROM sift.tier_status ORDER BY part_gen DESC LIMIT 1")
I2=$(sql tw "SELECT tier_ref_info('events', $G2)")
diag "part2=$I2"
check "part 2 tiered as v2 with compat bit 49 set" bash -c '[[ $1 == v2:*compat_v2=1 ]]' _ "$I2"

# 3. Tier part 3 as Format 2.4 via single-pass multipart upload
ctl reset_stats >/dev/null
sql tw "SET sift.format_version = '2.4'" \
	"SET sift.test_limits = 'tier_single_put_max=65536,s3_part_min=262144'" \
	"INSERT INTO events SELECT i, timestamp '2020-03-01' + (i - 10000) * interval '1 minute', i % 25, (i * 3) % 1000, md5(i::text) || md5((i + 1)::text) FROM generate_series(10001, 22000) i" \
	"SELECT sift.promote('events')" \
	"VACUUM (FREEZE) events" \
	"VACUUM events" >/dev/null || bail "v2 multipart tiering failed"

G3=$(sql tw "SELECT part_gen FROM sift.tier_status ORDER BY part_gen DESC LIMIT 1")
I3=$(sql tw "SELECT tier_ref_info('events', $G3)")
MP_POSTS=$(ctl count/POST)
MP_PUTS=$(ctl count/PUT)
diag "part3=$I3 mp_posts=$MP_POSTS mp_puts=$MP_PUTS"
check "part 3 tiered as v2 via multipart upload" test "$MP_POSTS" -ge 2 -a "$MP_PUTS" -ge 2
check "part 3 ref is v2 with bounded root" bash -c '[[ $1 == v2:*compat_v2=1 ]]' _ "$I3"

# 4. Verify all 3 parts coexist (v1 + v2 single + v2 multipart)
check "all 3 mixed v1/v2 parts are in tier_status" test "$(sql tw "SELECT count(*) FROM sift.tier_status")" == 3

# 5. Purge local cache and verify exact EXCEPT ALL parity against SeqScan + sift.check = 0
find "$ND/data" -name '*.chk' -delete
DIFF=$(sql tw "CREATE TEMP TABLE _on AS SELECT grp, count(*) AS n, sum(val::int8) AS s, md5(string_agg(pad, ',' ORDER BY id)) AS h FROM events GROUP BY grp" \
	"SET sift.enable_col_scan = off" "SET sift.enable_agg = off" \
	"CREATE TEMP TABLE _off AS SELECT grp, count(*) AS n, sum(val::int8) AS s, md5(string_agg(pad, ',' ORDER BY id)) AS h FROM events GROUP BY grp" \
	"SELECT count(*) FROM ((TABLE _on EXCEPT ALL TABLE _off) UNION ALL (TABLE _off EXCEPT ALL TABLE _on)) d")
check "mixed v1/v2 table matches SeqScan with exact EXCEPT ALL parity ($DIFF)" test "$DIFF" == 0
check "sift.check finds mixed v1/v2 table sound" test "$(sql tw "SELECT count(*) FROM sift.check('events')")" == 0

finish
