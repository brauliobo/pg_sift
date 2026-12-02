#!/usr/bin/env bash
# T3-2: pending deletes at extreme vblocks (first and last) do not poison middle pages
# during VM VACUUM; middle pages become all-visible instead of a giant [min,max] unfit span.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 3
node_init vmnp 0 "shared_preload_libraries = 'pg_sift'
max_prepared_transactions = 4
autovacuum = off
sift.async_maintenance = off
${SIFT_TESTING:+sift.test_create_format1 = off}"
node_start vmnp || bail "start failed"

sql vmnp "CREATE EXTENSION pg_sift" "CREATE EXTENSION pg_visibility" \
	"CREATE TABLE t (id int PRIMARY KEY, k int, v int) USING sift_table" \
	"INSERT INTO t SELECT g, g, 0 FROM generate_series(1, 10000) g" \
	"INSERT INTO t SELECT g, g, 0 FROM generate_series(10001, 20000) g" \
	"INSERT INTO t SELECT g, g, 0 FROM generate_series(20001, 30000) g" \
	"CREATE INDEX t_k ON t (k)" >/dev/null || bail "setup failed"

# Prepared transaction holds pending deletes at vblock 0 (id=1, part 1) and last vblock (id=30000, part 3);
# part 2 (middle vblocks, id=10001..20000) is clean and must become all-visible instead of being poisoned.
sql vmnp "BEGIN" "DELETE FROM t WHERE id IN (1, 30000)" "PREPARE TRANSACTION 'vm_extremes'" >/dev/null || bail "prepare failed"
sql vmnp "VACUUM t" >/dev/null || bail "vacuum failed"

mid_vis=$(sql vmnp "SELECT count(*) FROM pg_visibility_map('t') WHERE all_visible")
check "middle vblocks become all-visible despite extreme pending deletes ($mid_vis)" test "$mid_vis" -ge 20
mid_page=$(sql vmnp "SELECT all_visible FROM pg_visibility_map('t', (SELECT (ctid::text::point)[0]::bigint FROM t WHERE id = 15000))")
check "middle row vblock (id=15000) is all-visible" test "$mid_page" = t

sql vmnp "ROLLBACK PREPARED 'vm_extremes'" >/dev/null || bail "rollback prepared failed"
cnt=$(sql vmnp "SELECT count(*) FROM t")
check "all 30000 rows intact after rollback prepared" test "$cnt" = 30000
finish
