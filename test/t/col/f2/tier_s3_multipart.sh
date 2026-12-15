#!/usr/bin/env bash
# Multipart S3 upload (parts larger than tier_single_put_max) computes range and table CRCs before uploading, so reading the part back after purging the local .chk cache matches the baseline and passes sift.check().
. "${SIFT_REPO:?}/test/t/lib/common.bash"

python3 -c 'import ctypes; ctypes.CDLL("libcurl.so.4")' 2>/dev/null || { echo "1..0 # SKIP python3 or libcurl.so.4 is not on this host"; exit 0; }
plan 4
mkdir -p "$TAPDIR"
MOCK_PORT_FILE="$TAPDIR/mock.$$.port"
rm -f "$MOCK_PORT_FILE"
python3 "${SIFT_REPO:?}/test/t/table/f2/object_store_mock.py" 0 "$MOCK_PORT_FILE" &
MOCK=$!
trap 'kill $MOCK 2>/dev/null; rm -f "$MOCK_PORT_FILE" "$MOCK_PORT_FILE.tmp"; cleanup' EXIT
wait_for "test -s '$MOCK_PORT_FILE'" 30 || bail "the mock store did not start"
MOCK_PORT=$(<"$MOCK_PORT_FILE")
ctl() { curl -fsS "http://127.0.0.1:$MOCK_PORT/__ctl/$1"; }
wait_for "ctl count/GET >/dev/null 2>&1" 30 || bail "the mock store did not start"
export AWS_ACCESS_KEY_ID=AKIDTEST AWS_SECRET_ACCESS_KEY=secret AWS_REGION=us-east-1
node_init mp 7 "sift.test_create_format1 = off
autovacuum = off"
node_start mp || bail "start failed"
ND=$(dir mp)
EP="http://127.0.0.1:$MOCK_PORT"
sql mp "CREATE EXTENSION pg_sift" "CREATE TABLE items (id int8, ts timestamp NOT NULL, v int, payload text) USING sift_table" \
	"INSERT INTO items SELECT i, timestamp '2020-01-01' + i * interval '1 minute', i % 100, md5(i::text) || md5((i + 1)::text) FROM generate_series(1, 20000) i" \
	"VACUUM (FREEZE) items" \
	"SELECT sift.set_tier_policy('items', 's3://bucket/pre', '30 days', '$EP')" >/dev/null || bail "setup failed"

truth() { sql mp "SELECT md5(string_agg(id || ':' || v || ':' || payload, ',' ORDER BY id)) FROM items"; }
WANT=$(truth)

sql mp "SET sift.test_limits = 'tier_single_put_max=65536,s3_part_min=262144'" "VACUUM items" >/dev/null || bail "tier upload failed"
check "part tiered via multipart upload" test "$(sql mp "SELECT count(*) FROM sift.tier_status")" == 1
check "multipart endpoints used" test "$(ctl count/POST)" -ge 2 -a "$(ctl count/PUT)" -ge 2

find "$ND/data" -name '*.chk' -delete
check "full-table checksum matches after cache purge" test "$(truth)" == "$WANT"
check "sift.check finds the table sound" test "$(sql mp "SELECT count(*) FROM sift.check('items')")" == 0

finish
