#!/usr/bin/env bash
# O(log N) tier-directory point lookup:
#   A table with > 84 tiered parts (> 1 leaf page in the CoW tier B+tree) resolves a single part
#   by descending O(log N) tree pages (<= 2 pages for a 2-level tree) rather than scanning/copying
#   the entire directory on tier_dir_gen changes.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

[[ -n ${SIFT_TESTING:-} ]] || { echo "1..0 # SKIP needs pg_sift_test"; exit 0; }

plan 5
node_init td 7 "sift.test_create_format1 = off
sift.format_version = '2.4'
autovacuum = off"
node_start td || bail "start failed"
STORE=$(dir td)/store
mkdir -p "$STORE"

sql td "CREATE EXTENSION pg_sift_test CASCADE" \
	"CREATE FUNCTION tier_point_pages(regclass, int8) RETURNS int4 AS 'pg_sift', 'sift_test_tier_point_pages' LANGUAGE C STRICT" \
	"CREATE TABLE records (id int8, ts timestamp NOT NULL, v int, pad text) USING sift_table" \
	"SELECT sift.set_tier_policy('records', 'file://$STORE', '30 days')" >/dev/null || bail "init failed"

# Create 86 distinct tiered L2 parts (> SIFT_TIERDIR_CAP = 84) so the tier B+tree has height >= 2.
# Each batch has 2500 rows (~160 KiB) so it forms a standalone L2 part that tiers cleanly.
{
	for b in $(seq 1 86); do
		echo "INSERT INTO records SELECT ($b - 1) * 2500 + i, timestamp '2020-01-01' + (($b - 1) * 2500 + i) * interval '1 minute', i, md5((($b - 1) * 2500 + i)::text) || md5((($b - 1) * 2500 + i + 1000000)::text) FROM generate_series(1, 2500) i;"
		echo "VACUUM (FREEZE) records;"
		echo "VACUUM records;"
	done
} | psql -X -v ON_ERROR_STOP=1 -h "$(dir td)/sock" -p "$(port td)" -U postgres -d postgres -q >/dev/null || bail "bulk tiering failed"

NTIER=$(sql td "SELECT count(*) FROM sift.tier_status WHERE relation = 'records'::regclass")
diag "tiered parts=$NTIER"
check "at least 85 parts tiered across multiple tierdir leaves ($NTIER)" test "$NTIER" -ge 85

# Pick the first, middle, and last part_gen and verify O(log N) page reads (2 pages: root + leaf)
GENS=$(sql td "SELECT part_gen FROM sift.tier_status WHERE relation = 'records'::regclass ORDER BY part_gen")
FIRST_GEN=$(head -1 <<<"$GENS")
MID_GEN=$(awk 'NR == int((n+1)/2)' n="$NTIER" <<<"$GENS")
LAST_GEN=$(tail -1 <<<"$GENS")

P_FIRST=$(sql td "SELECT tier_point_pages('records', $FIRST_GEN)")
P_MID=$(sql td "SELECT tier_point_pages('records', $MID_GEN)")
P_LAST=$(sql td "SELECT tier_point_pages('records', $LAST_GEN)")
diag "point lookup pages: first=$P_FIRST mid=$P_MID last=$P_LAST"
check "point lookups traverse O(log N) tree path (<= 2 pages each)" test "$P_FIRST" -ge 1 -a "$P_FIRST" -le 2 -a "$P_MID" -ge 1 -a "$P_MID" -le 2 -a "$P_LAST" -ge 1 -a "$P_LAST" -le 2

# Add one more tiered part to bump tier_dir_gen, then verify point lookup still uses <= 2 pages
sql td "INSERT INTO records SELECT 99000 + i, timestamp '2020-01-01' + i * interval '1 minute', i, md5((99000 + i)::text) || md5((199000 + i)::text) FROM generate_series(1, 600) i" \
	"SELECT sift.promote('records')" "VACUUM (FREEZE) records" "VACUUM records" >/dev/null || bail "bump gen failed"
P_AFTER=$(sql td "SELECT tier_point_pages('records', $MID_GEN)")
check "point lookup after tier_dir_gen bump still reads <= 2 pages ($P_AFTER)" test "$P_AFTER" -ge 1 -a "$P_AFTER" -le 2

# Verify selective query on tiered table matches SeqScan exactly
DIFF=$(sql td "CREATE TEMP TABLE _on AS SELECT count(*) AS n, sum(v) AS s FROM records WHERE id BETWEEN 18000 AND 18500" \
	"SET sift.enable_col_scan = off" "SET sift.enable_agg = off" \
	"CREATE TEMP TABLE _off AS SELECT count(*) AS n, sum(v) AS s FROM records WHERE id BETWEEN 18000 AND 18500" \
	"SELECT count(*) FROM ((TABLE _on EXCEPT ALL TABLE _off) UNION ALL (TABLE _off EXCEPT ALL TABLE _on)) d")
check "selective query over multi-leaf tiered directory matches SeqScan" test "$DIFF" == 0
check "sift.check finds the table sound" test "$(sql td "SELECT count(*) FROM sift.check('records')")" == 0

finish
