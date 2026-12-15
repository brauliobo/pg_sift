#!/usr/bin/env bash
# Optional persistent local NVMe cache (sift.tier_cache_dir) outside PGDATA/backup trees:
# bounded multi-64 KiB segment files with CRC-protected segment indexes and single-owner
# incremental restart recovery yield 0 GETs on retained blocks after restart and selective
# refetch on a corrupt segment, with exact EXCEPT ALL parity against a heap reference.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

python3 -c 'import ctypes; ctypes.CDLL("libcurl.so.4")' 2>/dev/null || { echo "1..0 # SKIP python3 or libcurl.so.4 is not on this host"; exit 0; }
plan 9

MOCK_PORT=$((SIFT_PORT + 9))
D=$TAPDIR/nvme_creds
rm -rf "$D"
mkdir -p "$D"
python3 "${SIFT_REPO:?}/test/t/table/f2/object_store_mock.py" "$MOCK_PORT" &
MOCK=$!
trap 'kill $MOCK 2>/dev/null; cleanup' EXIT
ctl() { curl -fsS "http://127.0.0.1:$MOCK_PORT/__ctl/$1"; }
wait_for "ctl count/GET >/dev/null 2>&1" 30 || bail "the mock store did not start"
echo "AKIDNVME" >"$D/key_id"
echo "secret-AKIDNVME" >"$D/secret"
ctl "key/AKIDNVME" >/dev/null
export AWS_ACCESS_KEY_ID_FILE=$D/key_id AWS_SECRET_ACCESS_KEY_FILE=$D/secret AWS_REGION=us-east-1
unset AWS_ACCESS_KEY_ID AWS_SECRET_ACCESS_KEY AWS_SESSION_TOKEN

NVME_ROOT=$TAPDIR/nvme_cache
rm -rf "$NVME_ROOT"
mkdir -p "$NVME_ROOT"
node_init tn 10 "autovacuum = off
sift.tier_cache_dir = '$NVME_ROOT'"
node_start tn || bail "start failed"

URI="s3://bucket/nvme"
EP="http://127.0.0.1:$MOCK_PORT"
sql tn "CREATE EXTENSION pg_sift" \
	"CREATE TABLE ref_ev (id int8, ts timestamp NOT NULL, v int, pad text)" \
	"CREATE TABLE ev (id int8, ts timestamp NOT NULL, v int, pad text) USING sift_table" \
	"SELECT sift.set_tier_policy('ev', '$URI', '30 days', '$EP')" \
	"UPDATE sift.tier_policies SET cache_mb = 16" >/dev/null || bail "setup failed"

# Verify sift.tier_cache_dir refuses paths inside PGDATA (backup tree protection)
bad_out=$(sql tn "SELECT sift.version()" "ALTER SYSTEM SET sift.tier_cache_dir = '$(dir tn)/data/bad_cache'" 2>&1)
check "sift.tier_cache_dir rejects paths inside PGDATA" bash -c '[[ $1 == *"outside the PostgreSQL data directory"* ]]' _ "$bad_out"

# Insert 4 distinct frozen batches so 4 separate tiered parts span multiple 64 KiB-aligned NVMe segments
for b in 0 1 2 3; do
	lo=$((b * 8000 + 1))
	hi=$(((b + 1) * 8000))
	sql tn \
		"INSERT INTO ref_ev SELECT i, timestamp '2020-01-01' + i * interval '1 minute', i % 100, md5(i::text) || md5((i + 7)::text) FROM generate_series($lo, $hi) i" \
		"INSERT INTO ev SELECT i, timestamp '2020-01-01' + i * interval '1 minute', i % 100, md5(i::text) || md5((i + 7)::text) FROM generate_series($lo, $hi) i" \
		"VACUUM (FREEZE) ev" \
		"VACUUM ev" >/dev/null || bail "batch $b failed"
done

check "four parts moved to object storage" test "$(sql tn "SELECT count(*) FROM sift.tier_status")" -ge 4

parity() {
	sql tn "SELECT count(*) FROM ((SELECT id, ts, v, pad FROM ev EXCEPT ALL SELECT id, ts, v, pad FROM ref_ev) UNION ALL (SELECT id, ts, v, pad FROM ref_ev EXCEPT ALL SELECT id, ts, v, pad FROM ev)) d"
}

GETS_PRE_WARM=$(ctl count/GET)
check "cold read populates persistent NVMe cache with exact EXCEPT ALL parity" test "$(parity)" == 0
GETS_POST_WARM=$(ctl count/GET)
COLD_GETS=$((GETS_POST_WARM - GETS_PRE_WARM))
SEG_COUNT=$(find "$NVME_ROOT" -name 'seg-*.nvme' | wc -l)
check "multiple persistent NVMe segment files created" test "$SEG_COUNT" -ge 2 -a "$COLD_GETS" -ge 2

BAK=$(dir tn)/backup
pg_basebackup -D "$BAK" -h "$(dir tn)/sock" -p "$(port tn)" -U postgres -X fetch -c fast >/dev/null 2>&1
check "base backup excludes persistent NVMe cache segments" test -f "$BAK/PG_VERSION" -a "$(find "$BAK" -name 'seg-*.nvme' | wc -l)" == 0

# Restart PostgreSQL: single-owner incremental recovery indexes retained segments => 0 GETs
node_stop tn
node_start tn || bail "restart failed"
GETS_PRE_RESTART=$(ctl count/GET)
check "post-restart read achieves exact EXCEPT ALL parity" test "$(parity)" == 0
GETS_POST_RESTART=$(ctl count/GET)
check "0 GETs on retained blocks after restart" test "$GETS_POST_RESTART" -eq "$GETS_PRE_RESTART"

# Corrupt one segment file on disk while leaving the other segment(s) intact
SEG1=$(find "$NVME_ROOT" -name 'seg-*.nvme' | sort | head -1)
SEG1_SZ=$(wc -c <"$SEG1" | tr -d ' ')
FLIP_AT=$((SEG1_SZ / 2))
ORIG=$(dd if="$SEG1" bs=1 skip="$FLIP_AT" count=1 2>/dev/null | od -An -tx1 | tr -d ' \n')
FLIP=$([[ $ORIG == ff ]] && echo 00 || echo ff)
printf "\\x$FLIP" | dd of="$SEG1" bs=1 seek="$FLIP_AT" conv=notrunc 2>/dev/null

node_stop tn
node_start tn || bail "restart after corruption failed"
GETS_PRE_CORRUPT=$(ctl count/GET)
check "read after corrupting one segment preserves exact EXCEPT ALL parity" test "$(parity)" == 0
GETS_POST_CORRUPT=$(ctl count/GET)
REFETCH_GETS=$((GETS_POST_CORRUPT - GETS_PRE_CORRUPT))
check "selective refetch on corrupt segment fetches fewer GETs than cold read ($REFETCH_GETS < $COLD_GETS)" test "$REFETCH_GETS" -gt 0 -a "$REFETCH_GETS" -lt "$COLD_GETS"

rm -rf "$NVME_ROOT"
finish
