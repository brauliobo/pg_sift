#!/usr/bin/env bash
# WAL volume on L0 promotion (append + flush to columnar parts) and crash recovery parity.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 7
p=wpromo
node_init "$p" 1 "wal_level = replica
full_page_writes = on
wal_compression = off
autovacuum = off
shared_preload_libraries = 'pg_sift'
sift.async_maintenance = off
sift.backend_cache_kb = 0
sift.format_version = '2.1'"
node_start "$p" || bail "start primary"

sql "$p" <<'SQL' >/dev/null || bail "setup"
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_test;
CREATE EXTENSION pg_walinspect;
CREATE TABLE st (id int, k int, v int, payload text) USING sift_table;
INSERT INTO st SELECT g, g % 17, g * 3, repeat('x', 32) || g FROM generate_series(1, 5000) g;
SQL
sql "$p" "VACUUM st" >/dev/null || bail "initial vacuum"

sql "$p" "CHECKPOINT" >/dev/null || bail "checkpoint"
lsn0=$(sql "$p" "SELECT pg_current_wal_lsn()")

sql "$p" <<'SQL' >/dev/null || bail "l0 workload"
DO $$
BEGIN
	FOR i IN 1..20 LOOP
		INSERT INTO st
		SELECT 5000 + (i - 1) * 80 + g, g % 17, (i * 80 + g) * 3, repeat('p', 32) || (i * 80 + g)
		FROM generate_series(1, 80) g;
		COMMIT;
	END LOOP;
END $$;
DELETE FROM st WHERE id % 50 = 0;
SQL
sql "$p" "VACUUM st" >/dev/null || bail "promotion vacuum"

lsn1=$(sql "$p" "SELECT pg_current_wal_lsn()")
wal_bytes=$(sql "$p" "SELECT pg_wal_lsn_diff('$lsn1'::pg_lsn, '$lsn0'::pg_lsn)::bigint")
l0_recs=$(sql "$p" "SELECT count(*) FROM pg_get_wal_records_info('$lsn0', '$lsn1') WHERE resource_manager = 'pg_sift_table_vm' AND record_type = 'L0_APPEND'")
pt_recs=$(sql "$p" "SELECT count(*) FROM pg_get_wal_records_info('$lsn0', '$lsn1') WHERE resource_manager = 'pg_sift_table_vm' AND record_type = 'PART_TAIL_SET'")
diag "wal_promotion: total_wal_bytes=$wal_bytes l0_append_recs=$l0_recs part_tail_recs=$pt_recs"

check "L0_APPEND custom WAL records emitted ($l0_recs)" test "$l0_recs" -gt 0
check "PART_TAIL_SET custom WAL records emitted ($pt_recs)" test "$pt_recs" -gt 0
check "promotion WAL volume is bounded ($wal_bytes bytes)" test "$wal_bytes" -gt 0 -a "$wal_bytes" -lt 4194304

expected=$(sql "$p" "SELECT count(*), sum(v), sum(length(payload)) FROM st")
out=$(sql "$p" "SELECT problem FROM sift.check('st', true)" 2>&1)
check "sift.check clean before crash" test -z "$out"

# Save a heap copy of expected rows before crash for EXCEPT ALL verification after recovery.
sql "$p" "CREATE TABLE st_ref AS SELECT id, k, v, payload FROM st" >/dev/null || bail "save ref"

crash "$p"
node_start "$p" || bail "restart after crash"

got=$(sql "$p" "SELECT count(*), sum(v), sum(length(payload)) FROM st")
check "crash recovery preserves exact aggregates ($got)" test "$got" = "$expected"

diff_rows=$(sql "$p" "
SELECT count(*) FROM (
	(SELECT id, k, v, payload FROM st EXCEPT ALL SELECT id, k, v, payload FROM st_ref)
	UNION ALL
	(SELECT id, k, v, payload FROM st_ref EXCEPT ALL SELECT id, k, v, payload FROM st)
) d;")
check "crash recovery sift_table vs ref EXCEPT ALL is empty ($diff_rows)" test "$diff_rows" = 0

out=$(sql "$p" "SELECT problem FROM sift.check('st', true)" 2>&1)
check "sift.check clean after crash" test -z "$out"

finish
