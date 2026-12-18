#!/usr/bin/env bash
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"
. "${SIFT_REPO:?}/test/t/lib/cluster_fixture.bash"

# Fast CI gate: 2D/3D 64-bit Morton clustering on multi-granule unkeyed parts and sort-key tie runs.
# Verifies <= 2/64 granules scanned on 3-axis queries, <= 6/64 on 2-axis queries, exact EXCEPT ALL parity, and sift.check = 0.
plan 16

p=clm
cluster_fixture_init "$p"
granules_scanned() { cluster_granules_scanned "$p" "$1"; }
compact_all() { cluster_compact_all "$p" "$1"; }

# 1. Unkeyed 3-axis table: 64 granules (4096 rows at f2_granule_rows=64), 2 batches -> compaction
sql "$p" 'CREATE TABLE pts3 (x int NOT NULL, y int NOT NULL, z int NOT NULL, payload int NOT NULL)' \
	"CREATE INDEX pts3_col ON pts3 USING sift_col (x, y, z, payload) WITH (preagg = 'off')" \
	'INSERT INTO pts3 SELECT abs(hashint4(i * 3 + 1)) % 10000, abs(hashint4(i * 3 + 2)) % 10000, abs(hashint4(i * 3 + 3)) % 10000, i % 97 FROM generate_series(1, 2048) i' \
	'INSERT INTO pts3 SELECT abs(hashint4(i * 3 + 1)) % 10000, abs(hashint4(i * 3 + 2)) % 10000, abs(hashint4(i * 3 + 3)) % 10000, i % 97 FROM generate_series(2049, 4096) i' \
	'ANALYZE pts3' >/dev/null || bail "pts3 load failed"
compact_all pts3_col || bail "pts3 compact failed"

g3=$(sql "$p" "SELECT sum(granules) FROM sift.parts('pts3_col')")
check "pts3: compacted into 64 granules (got $g3)" test "$g3" -eq 64

IFS='|' read -r x0 y0 z0 <<<"$(sql "$p" 'SELECT x, y, z FROM pts3 ORDER BY abs(x - 3750) + abs(y - 6250) + abs(z - 1750) LIMIT 1')"
s3_xyz=$(granules_scanned "SELECT count(*), sum(payload) FROM pts3 WHERE x = $x0 AND y = $y0 AND z = $z0")
check "pts3: 3-axis point query scans <= 2/64 granules (got $s3_xyz)" test "${s3_xyz:-999}" -le 2

s3_xy=$(granules_scanned "SELECT count(*), sum(payload) FROM pts3 WHERE x = $x0 AND y = $y0")
check "pts3: 2-axis (x,y) query scans <= 6/64 granules (got $s3_xy)" test "${s3_xy:-999}" -le 6

s3_yz=$(granules_scanned "SELECT count(*), sum(payload) FROM pts3 WHERE y = $y0 AND z = $z0")
check "pts3: 2-axis (y,z) query scans <= 6/64 granules (got $s3_yz)" test "${s3_yz:-999}" -le 6

s3_xz=$(granules_scanned "SELECT count(*), sum(payload) FROM pts3 WHERE x = $x0 AND z = $z0")
check "pts3: 2-axis (x,z) query scans <= 6/64 granules (got $s3_xz)" test "${s3_xz:-999}" -le 6

par3=$(sql "$p" "SELECT exact_parity('SELECT count(*), sum(payload) FROM pts3 WHERE x BETWEEN 2000 AND 5000 AND y BETWEEN 3000 AND 7000')")
check "pts3: exact EXCEPT ALL parity" test "$par3" = t

chk3=$(sql "$p" "SELECT count(*) FROM sift.check('pts3_col', true)")
check "pts3: sift.check = 0 (got $chk3)" test "$chk3" -eq 0

# 2. Unkeyed 2-axis table: 64 granules (4096 rows)
sql "$p" 'CREATE TABLE pts2 (x int NOT NULL, y int NOT NULL, flag int NOT NULL)' \
	"CREATE INDEX pts2_col ON pts2 USING sift_col (x, y, flag) WITH (preagg = 'off')" \
	'INSERT INTO pts2 SELECT abs(hashint4(i * 2 + 1)) % 10000, abs(hashint4(i * 2 + 2)) % 10000, i % 3 FROM generate_series(1, 2048) i' \
	'INSERT INTO pts2 SELECT abs(hashint4(i * 2 + 1)) % 10000, abs(hashint4(i * 2 + 2)) % 10000, i % 3 FROM generate_series(2049, 4096) i' \
	'ANALYZE pts2' >/dev/null || bail "pts2 load failed"
compact_all pts2_col || bail "pts2 compact failed"

g2=$(sql "$p" "SELECT sum(granules) FROM sift.parts('pts2_col')")
check "pts2: compacted into 64 granules (got $g2)" test "$g2" -eq 64

IFS='|' read -r x2 y2 <<<"$(sql "$p" 'SELECT x, y FROM pts2 ORDER BY abs(x - 4250) + abs(y - 7250) LIMIT 1')"
s2_xy=$(granules_scanned "SELECT count(*), sum(flag) FROM pts2 WHERE x = $x2 AND y = $y2")
check "pts2: 2-axis point query scans <= 2/64 granules (got $s2_xy)" test "${s2_xy:-999}" -le 2

par2=$(sql "$p" "SELECT exact_parity('SELECT count(*), sum(flag) FROM pts2 WHERE x BETWEEN 1000 AND 6000 AND y BETWEEN 2000 AND 8000')")
check "pts2: exact EXCEPT ALL parity" test "$par2" = t

chk2=$(sql "$p" "SELECT count(*) FROM sift.check('pts2_col', true)")
check "pts2: sift.check = 0 (got $chk2)" test "$chk2" -eq 0

# 3. Sort-key tie run with 3-axis Morton: 64 granules tied on k = 1, plus k = 2
sql "$p" 'CREATE TABLE tied3 (k int NOT NULL, x int NOT NULL, y int NOT NULL, z int NOT NULL, payload int NOT NULL)' \
	"CREATE INDEX tied3_col ON tied3 USING sift_col (k, x, y, z, payload) WITH (key_order = 'k', preagg = 'off')" \
	'INSERT INTO tied3 SELECT 1, abs(hashint4(i * 5 + 1)) % 10000, abs(hashint4(i * 5 + 2)) % 10000, abs(hashint4(i * 5 + 3)) % 10000, i % 73 FROM generate_series(1, 2048) i' \
	'INSERT INTO tied3 SELECT 1, abs(hashint4(i * 5 + 1)) % 10000, abs(hashint4(i * 5 + 2)) % 10000, abs(hashint4(i * 5 + 3)) % 10000, i % 73 FROM generate_series(2049, 4096) i' \
	'INSERT INTO tied3 SELECT 2, i % 100, (i * 7) % 100, (i * 13) % 100, i FROM generate_series(1, 128) i' \
	'ANALYZE tied3' >/dev/null || bail "tied3 load failed"
compact_all tied3_col || bail "tied3 compact failed"

IFS='|' read -r tx ty tz <<<"$(sql "$p" 'SELECT x, y, z FROM tied3 WHERE k = 1 ORDER BY abs(x - 3750) + abs(y - 6250) + abs(z - 1750) LIMIT 1')"
st_xyz=$(granules_scanned "SELECT count(*), sum(payload) FROM tied3 WHERE k = 1 AND x = $tx AND y = $ty AND z = $tz")
check "tied3: 3-axis point query in tie run scans <= 2 granules (got $st_xyz)" test "${st_xyz:-999}" -le 2

st_xy=$(granules_scanned "SELECT count(*), sum(payload) FROM tied3 WHERE k = 1 AND x = $tx AND y = $ty")
check "tied3: 2-axis (x,y) query in tie run scans <= 6 granules (got $st_xy)" test "${st_xy:-999}" -le 6

st_yz=$(granules_scanned "SELECT count(*), sum(payload) FROM tied3 WHERE k = 1 AND y = $ty AND z = $tz")
check "tied3: 2-axis (y,z) query in tie run scans <= 6 granules (got $st_yz)" test "${st_yz:-999}" -le 6

part=$(sql "$p" "SELECT exact_parity('SELECT k, count(*), sum(payload) FROM tied3 GROUP BY k ORDER BY k')")
check "tied3: exact EXCEPT ALL parity" test "$part" = t

chkt=$(sql "$p" "SELECT count(*) FROM sift.check('tied3_col', true)")
check "tied3: sift.check = 0 (got $chkt)" test "$chkt" -eq 0

finish
