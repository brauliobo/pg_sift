#!/usr/bin/env bash
# Post-checkpoint FPI deduplication via XLogRegisterBufData across L0_APPEND, PD_APPEND, PART_TAIL_SET, and VM_SET,
# followed by non-FPI updates and crash recovery parity (EXCEPT ALL + sift.check()).
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 11
p=wfpi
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

CREATE TABLE t (id int, v int, payload text);
INSERT INTO t SELECT g, g * 2, repeat('a', 24) || g FROM generate_series(1, 2000) g;
CREATE INDEX t_idx ON t USING sift_col (id, v, payload) WITH (key_order = 'id', track_changes = 'ctid');
-- Seed active pend_del and PartTail pages on t_idx.
INSERT INTO t VALUES (2001, 4002, repeat('s', 24) || '2001');
DELETE FROM t WHERE id = 1;

CREATE TABLE st (id int, v int, payload text) USING sift_table;
INSERT INTO st SELECT g, g, repeat('m', 24) || g FROM generate_series(1, 4000) g;
SQL
sql "$p" "VACUUM st" >/dev/null || bail "seed vacuum st"
# Seed an active L0 slab page and PartTail page on st, plus un-vacuumed rows for post-checkpoint VM_SET.
sql "$p" "INSERT INTO st SELECT g, g, repeat('s', 24) || g FROM generate_series(4001, 4005) g" >/dev/null || bail "seed st l0"
sql "$p" "INSERT INTO st SELECT g, g, repeat('m', 24) || g FROM generate_series(4006, 6000) g" >/dev/null || bail "seed st vm"

# Seed one more small L0 batch on st so an active unsealed L0 page exists after VACUUM or before checkpoint.
sql "$p" "VACUUM st" >/dev/null || bail "vacuum st 2"
sql "$p" "INSERT INTO st SELECT g, g, repeat('s', 24) || g FROM generate_series(6001, 6005) g" >/dev/null || bail "seed st l0 active"
# Also seed a second table st_vm whose VM page is already initialized and has new rows ready for VM_SET FPI.
sql "$p" "CREATE TABLE st_vm (id int, v int) USING sift_table" \
	"INSERT INTO st_vm SELECT g, g FROM generate_series(1, 4000) g" >/dev/null || bail "seed st_vm"
sql "$p" "VACUUM st_vm" >/dev/null || bail "vacuum st_vm"
sql "$p" "INSERT INTO st_vm SELECT g, g FROM generate_series(4001, 8000) g" >/dev/null || bail "seed st_vm 2"

sql "$p" "CHECKPOINT" >/dev/null || bail "checkpoint"
lsn0=$(sql "$p" "SELECT pg_current_wal_lsn()")

# 1. L0_APPEND (existing L0 slab page on st -> FPI) + PART_TAIL_SET (existing PartTail page on st -> FPI on L0 page rollover)
sql "$p" "INSERT INTO st SELECT g, g, repeat('b', 32) || g FROM generate_series(6006, 6060) g" >/dev/null || bail "post-ckpt st l0 append"
sql "$p" "INSERT INTO st SELECT g, g, md5(g::text) || md5((g * 7)::text) || md5((g * 13)::text) FROM generate_series(6061, 6135) g" >/dev/null || bail "post-ckpt st part_tail"
# 2. PD_APPEND (existing pend_del page on t_idx -> FPI)
sql "$p" "DELETE FROM t WHERE id BETWEEN 10 AND 60" >/dev/null || bail "post-ckpt pd append"
# 3. VM_SET (existing VM page on st_vm -> FPI)
sql "$p" "VACUUM st_vm" >/dev/null || bail "post-ckpt vm set"

lsn1=$(sql "$p" "SELECT pg_current_wal_lsn()")
fpi_wal=$(sql "$p" "SELECT pg_wal_lsn_diff('$lsn1'::pg_lsn, '$lsn0'::pg_lsn)::bigint")

check_fpi_rec() {
	local rtype=$1 max_main=$2 max_non_fpi=$3
	local row cnt max_m max_nf
	row=$(sql "$p" "
		SELECT count(*), coalesce(max(main_data_length), -1), coalesce(max(record_length - fpi_length), -1)
		FROM pg_get_wal_records_info('$lsn0', '$lsn1')
		WHERE resource_manager = 'pg_sift_table_vm' AND record_type = '$rtype' AND fpi_length > 0")
	IFS='|' read -r cnt max_m max_nf <<<"$row"
	diag "fpi $rtype: count=$cnt max_main_data=$max_m max_non_fpi_bytes=$max_nf"
	check "$rtype FPI omits block payload (cnt=$cnt main=$max_m non_fpi=$max_nf)" \
		test "$cnt" -gt 0 -a "$max_m" -le "$max_main" -a "$max_nf" -le "$max_non_fpi"
}

diag "wal_checkpoint_fpi: post_checkpoint_wal_bytes=$fpi_wal"
check_fpi_rec "L0_APPEND" 40 128
check_fpi_rec "PD_APPEND" 48 128
check_fpi_rec "PART_TAIL_SET" 0 96
check_fpi_rec "VM_SET" 24 96

# Follow with non-FPI modifications (same pages, no checkpoint) so crash recovery exercises BOTH
# BLK_RESTORED (FPI) and BLK_NEEDS_REDO (XLogRecGetBlockData) paths.
lsn2=$(sql "$p" "SELECT pg_current_wal_lsn()")
sql "$p" "INSERT INTO st SELECT g, g, repeat('c', 32) || g FROM generate_series(6281, 6320) g" >/dev/null || bail "non-fpi st l0"
sql "$p" "DELETE FROM t WHERE id BETWEEN 121 AND 150" >/dev/null || bail "non-fpi pd"
sql "$p" "INSERT INTO st_vm SELECT g, g FROM generate_series(8001, 9000) g" >/dev/null || bail "non-fpi st_vm insert"
sql "$p" "VACUUM st_vm" >/dev/null || bail "non-fpi vm set"
lsn3=$(sql "$p" "SELECT pg_current_wal_lsn()")

non_fpi_cnt=$(sql "$p" "SELECT count(*) FROM pg_get_wal_records_info('$lsn2', '$lsn3')
	WHERE resource_manager = 'pg_sift_table_vm' AND fpi_length = 0
	  AND record_type IN ('L0_APPEND', 'PD_APPEND', 'PART_TAIL_SET', 'VM_SET')")
check "follow-up non-FPI custom WAL records emitted ($non_fpi_cnt)" test "$non_fpi_cnt" -ge 3

st_want=$(sql "$p" "SELECT count(*), sum(v) FROM st")
st_vm_want=$(sql "$p" "SELECT count(*), sum(v) FROM st_vm")
crash "$p"
node_start "$p" || bail "restart after crash"

diff_rows=$(sql "$p" "
SET enable_seqscan = off;
CREATE TEMP TABLE idx_rows AS SELECT id, v, payload FROM t WHERE id >= 0;
SET enable_seqscan = on;
SET enable_indexscan = off;
SET enable_bitmapscan = off;
SET sift.enable_agg = off;
CREATE TEMP TABLE heap_rows AS SELECT id, v, payload FROM t WHERE id >= 0;
SELECT count(*) FROM (
	(SELECT * FROM idx_rows EXCEPT ALL SELECT * FROM heap_rows)
	UNION ALL
	(SELECT * FROM heap_rows EXCEPT ALL SELECT * FROM idx_rows)
) d;")
check "post-crash sift_col EXCEPT ALL is empty ($diff_rows)" test "$diff_rows" = 0

out=$(sql "$p" "SELECT problem FROM sift.check('t_idx', true)" 2>&1)
check "post-crash sift.check(t_idx) clean" test -z "$out"

st_got=$(sql "$p" "SELECT count(*), sum(v) FROM st")
check "post-crash sift_table rows match ($st_got)" test "$st_got" = "$st_want"

out=$(sql "$p" "SELECT problem FROM sift.check('st', true)" 2>&1)
check "post-crash sift.check(st) clean" test -z "$out"

st_vm_got=$(sql "$p" "SELECT count(*), sum(v) FROM st_vm")
check "post-crash st_vm rows match ($st_vm_got)" test "$st_vm_got" = "$st_vm_want"

sql "$p" "VACUUM st_vm" >/dev/null || bail "post-crash vacuum st_vm"
out=$(sql "$p" "SELECT problem FROM sift.check('st_vm', true)" 2>&1)
check "post-crash VACUUM + sift.check(st_vm) clean" test -z "$out"

finish
