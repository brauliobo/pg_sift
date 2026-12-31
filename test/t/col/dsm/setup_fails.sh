#!/usr/bin/env bash
# The setup of shared memory that fails in one session leaves nothing that another session could take for a table: the directory of the shared tables gets its magic last, so the next session
# sets it up again, and a table enters the directory, and its segment is pinned, only after its setup. The first session of the server fails the setup of the directory, then that of the row locks.
# Only tables of Format 2 lock rows in shared memory.
. "${SIFT_REPO:?}/test/t/lib/common.bash"
plan 7

node_init sf 91 "autovacuum = off
dynamic_shared_memory_type = mmap
sift.async_maintenance = off
sift.test_create_format1 = off
sift.test_callback_fault = sift_rs_dsm_dir_init"
node_start sf || bail "start failed"
D=$(dir sf)
segments() { find "$D/data/pg_dynshmem" -type f | wc -l; }
locks() { sql sf "SELECT count(*) FROM sift._test_dsm_entries() WHERE name LIKE 'sift_rowlock%'"; }
sql sf "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null 2>&1

out=$(sql sf "SELECT sift._test_dsm_join('probe', 4096)" 2>&1)
check "a session that cannot set up the directory of the shared tables says so" grep -q 'injected fault in sift_rs_dsm_dir_init' <<<"$out"
out=$(sql sf "SET sift.test_callback_fault = ''" "SELECT sift._test_dsm_join('probe', 4096)" "SELECT count(*) FROM sift._test_dsm_entries() WHERE name = 'probe'" 2>&1 | tail -1)
check "the next session sets it up and gets its table" test "$out" == 1

sql sf "ALTER SYSTEM RESET sift.test_callback_fault" >/dev/null
sed -i '/sift.test_callback_fault/d' "$D/data/postgresql.conf"
sql sf "SELECT pg_reload_conf()" "CREATE EXTENSION IF NOT EXISTS pg_sift_test CASCADE" "CREATE TABLE t (id int PRIMARY KEY, v int) USING sift_table" >/dev/null || bail "setup failed"
take() { sql sf "SET sift.test_callback_fault = '$1'" "INSERT INTO t SELECT i, i FROM generate_series(1, 5) i" "SELECT count(*) FROM (SELECT 1 FROM t WHERE id <= 5 FOR UPDATE) x" 2>&1; }
[[ $(locks) == 0 ]] || bail "the table of the row locks exists before the case asks for it"
out=$(take esc_shm_init_cb)
check "a session that cannot set up the row locks says so" grep -q 'injected fault in esc_shm_init_cb' <<<"$out"
check "no session finds the table" test "$(locks)" == 0
before=$(segments)
take esc_shm_init_cb >/dev/null
take esc_shm_init_cb >/dev/null
check "a failed setup keeps no segment, however often it is tried" test "$(segments)" == "$before"
out=$(take '' | tail -1)
check "the next session sets the table up and locks its rows" test "$out" == 5
check "and the table is there for all" test "$(locks)" == 1
finish
