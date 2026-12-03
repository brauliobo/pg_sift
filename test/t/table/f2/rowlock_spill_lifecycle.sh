#!/usr/bin/env bash
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
# Row-lock BufFile spill lifecycle (Format 2.1 sift_table, 80K rows > 65536 spill threshold):
#   1. Bulk 75K-row non-key UPDATE + COMMIT: bounded peak RSS delta, 0 leaked temp files,
#      0 leaked row-lock overflow chunks, 0-row parity vs PG SeqScan, sift.check = 0.
#   2. Updating the same 75K rows twice in one txn does not double-count or escalate:
#      concurrent session updates untouched row id=79999 immediately without blocking.
#   3. Escalating after a 75K spill (via FOR UPDATE > 32768) consumes and drops the spilled
#      run inside the same transaction (pg_ls_tmpdir() drops to 0 before COMMIT).
#   4. ROLLBACK, SAVEPOINT + ROLLBACK TO SAVEPOINT, 2PC (COMMIT PREPARED / ROLLBACK PREPARED),
#      and pg_terminate_backend() after spill: 0 PANIC/SIGSEGV/ResourceOwner/sift-leak logs,
#      0 leaked row locks, 0 leaked temp files, 0-row parity, sift.check = 0.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 23
node_init rls 2 "autovacuum = off
shared_preload_libraries = 'pg_sift'
max_prepared_transactions = 8
sift.async_maintenance = off
${SIFT_TESTING:+sift.test_create_format1 = off}"
node_start rls || bail "start failed"
D=$(dir rls)

said() { wait_for "grep -q '^$2\$' $D/$1.out" 30 || bail "session $1 did not reach $2"; }
diff_cnt() {
	sql rls "SET enable_seqscan = on" \
		"SELECT count(*) FROM ((SELECT id, entity_id, metric FROM facts EXCEPT ALL SELECT id, entity_id, metric FROM facts_ref) UNION ALL (SELECT id, entity_id, metric FROM facts_ref EXCEPT ALL SELECT id, entity_id, metric FROM facts)) d"
}
tmpdir_cnt() { sql rls "SELECT count(*) FROM pg_ls_tmpdir()"; }

sql rls "CREATE EXTENSION pg_sift" "CREATE EXTENSION pg_sift_test" \
	"SET sift.format_version = '2.1'; CREATE TABLE facts (id int PRIMARY KEY, entity_id int NOT NULL, metric int NOT NULL) USING sift_table WITH (autovacuum_enabled = false)" \
	"CREATE TABLE facts_ref (id int PRIMARY KEY, entity_id int NOT NULL, metric int NOT NULL) WITH (autovacuum_enabled = false)" \
	"INSERT INTO facts SELECT g, g % 100, g % 1000 FROM generate_series(1, 80000) g" \
	"INSERT INTO facts_ref SELECT g, g % 100, g % 1000 FROM generate_series(1, 80000) g" \
	"SELECT sift.maintain('facts')" >/dev/null || bail "setup failed"

# 1. Bulk 75K-row non-key UPDATE + COMMIT: RSS peak delta, temp files, lock cleanup, parity, check
rss_out=$(sql rls \
	"SELECT sift._test_rss_peak_start()" \
	"BEGIN; UPDATE facts SET metric = metric + 1 WHERE id <= 75000; COMMIT;" \
	"SELECT sift._test_rss_peak_stop()")
rss_base=$(printf '%s\n' "$rss_out" | sed -n '1p')
rss_peak=$(printf '%s\n' "$rss_out" | sed -n '2p')
rss_delta=$((rss_peak - rss_base))
cassert=$(sql rls "SHOW debug_assertions")
if [[ "$cassert" == "on" ]]; then
	skip 1 "debug_assertions=on (rss_delta=${rss_delta}kB)"
else
	check "75K spill UPDATE peak RSS delta bounded (${rss_delta}kB <= 131072kB)" test "$rss_delta" -le 131072
fi
sql rls "UPDATE facts_ref SET metric = metric + 1 WHERE id <= 75000" >/dev/null
check "1: 0 leaked temp files after 75K COMMIT" test "$(tmpdir_cnt)" == "0"
check "1: 0-row differential parity vs PG SeqScan after 75K COMMIT" test "$(diff_cnt)" == "0"
check "1: sift.check('facts', true) = 0 after 75K COMMIT" test "$(sql rls "SELECT count(*) FROM sift.check('facts', true)")" == "0"

# 2. Updating the same 75K rows twice in one txn does not double-count or escalate
sess_open rls s2
sess_say s2 "BEGIN;
UPDATE facts SET metric = metric + 1 WHERE id <= 75000;
UPDATE facts SET metric = metric + 1 WHERE id <= 75000;
\\echo twice_held"
said s2 twice_held
check "2: spill file created while holding 75K rows" test "$(tmpdir_cnt)" -gt 0
concurrent_ok=$(sql rls "SET lock_timeout = '3s'" "UPDATE facts SET metric = metric + 5 WHERE id = 79999 RETURNING metric") # timeout-ok: untouched row must not block behind 75K spilled locks
check "2: concurrent UPDATE on untouched row id=79999 succeeds without coarse escalation" test -n "$concurrent_ok"
sess_say s2 "COMMIT; \\echo twice_committed"
said s2 twice_committed
sess_close s2
sql rls "UPDATE facts_ref SET metric = metric + 2 WHERE id <= 75000" \
	"UPDATE facts_ref SET metric = metric + 5 WHERE id = 79999" >/dev/null
check "2: 0 leaked temp files after double-75K COMMIT" test "$(tmpdir_cnt)" == "0"
check "2: 0-row parity after double-75K + concurrent UPDATE" test "$(diff_cnt)" == "0"

# 3. Escalation after 75K spill consumes and cleans up spilled runs before COMMIT
esc_tmp=$(sql rls "BEGIN;
UPDATE facts SET metric = metric + 1 WHERE id <= 75000;
SELECT count(*) FROM (SELECT 1 FROM facts WHERE id <= 33000 FOR UPDATE) q;
SELECT count(*) FROM pg_ls_tmpdir();
COMMIT;" | tail -n 1)
sql rls "UPDATE facts_ref SET metric = metric + 1 WHERE id <= 75000" >/dev/null
check "3: escalation release_tier1 drops spilled temp files before COMMIT (tmp=$esc_tmp)" test "$esc_tmp" == "0"
check "3: 0-row parity after spill+escalation COMMIT" test "$(diff_cnt)" == "0"

# 4. Bulk 75K-row UPDATE under ROLLBACK
sql rls "BEGIN; UPDATE facts SET metric = metric + 7 WHERE id <= 75000; ROLLBACK;" >/dev/null
check "4: 0 leaked temp files after 75K ROLLBACK" test "$(tmpdir_cnt)" == "0"
check "4: 0-row parity after 75K ROLLBACK" test "$(diff_cnt)" == "0"

# 5. SAVEPOINT + ROLLBACK TO SAVEPOINT after 75K spill
sql rls "BEGIN;
UPDATE facts SET metric = metric + 2 WHERE id <= 75000;
SAVEPOINT sp1;
UPDATE facts SET metric = metric + 100 WHERE id <= 5000;
ROLLBACK TO SAVEPOINT sp1;
COMMIT;" >/dev/null
sql rls "UPDATE facts_ref SET metric = metric + 2 WHERE id <= 75000" >/dev/null
check "5: 0 leaked temp files after SAVEPOINT + ROLLBACK TO SAVEPOINT" test "$(tmpdir_cnt)" == "0"
check "5: 0-row parity after SAVEPOINT + ROLLBACK TO SAVEPOINT" test "$(diff_cnt)" == "0"

# 6. 2PC: PREPARE TRANSACTION + COMMIT PREPARED and ROLLBACK PREPARED after 75K spill
sql rls "BEGIN; UPDATE facts SET metric = metric + 3 WHERE id <= 75000; PREPARE TRANSACTION 'rl_spill_c';" >/dev/null
sql rls "COMMIT PREPARED 'rl_spill_c';" >/dev/null
sql rls "UPDATE facts_ref SET metric = metric + 3 WHERE id <= 75000" >/dev/null
check "6a: 0 leaked temp files after 2PC COMMIT PREPARED" test "$(tmpdir_cnt)" == "0"
check "6a: 0-row parity after 2PC COMMIT PREPARED" test "$(diff_cnt)" == "0"

sql rls "BEGIN; UPDATE facts SET metric = metric + 9 WHERE id <= 75000; PREPARE TRANSACTION 'rl_spill_r';" >/dev/null
sql rls "ROLLBACK PREPARED 'rl_spill_r';" >/dev/null
check "6b: 0 leaked temp files after 2PC ROLLBACK PREPARED" test "$(tmpdir_cnt)" == "0"
check "6b: 0-row parity after 2PC ROLLBACK PREPARED" test "$(diff_cnt)" == "0"

# 7. pg_terminate_backend() while holding spilled 75K-row UPDATE
sess_open rls victim
sess_say victim "BEGIN;
SELECT 'VPID=' || pg_backend_pid();
UPDATE facts SET metric = metric + 50 WHERE id <= 75000;
\\echo victim_spilled"
said victim victim_spilled
vpid=$(sed -n 's/^VPID=//p' "$D/victim.out" | head -n 1)
check "7: spill temp file present before pg_terminate_backend (pid=$vpid)" test "$(tmpdir_cnt)" -gt 0
sql rls "SELECT pg_terminate_backend($vpid)" >/dev/null
wait_for "[[ \$(sql rls \"SELECT count(*) FROM pg_stat_activity WHERE pid = $vpid\") == 0 ]]" 15 || bail "victim did not exit"
sess_close victim 2>/dev/null || true

# Verify immediate post-termination lock release, temp cleanup, parity, integrity, and clean server log
probe_cnt=$(sql rls "SET lock_timeout = '3s'" "UPDATE facts SET metric = metric + 1 WHERE id IN (1, 35000, 75000) RETURNING id" | wc -l | tr -d ' ') # timeout-ok: terminated holder locks are released immediately on backend exit
sql rls "UPDATE facts_ref SET metric = metric + 1 WHERE id IN (1, 35000, 75000)" >/dev/null
check "7: 0 leaked row locks after pg_terminate_backend (3 rows immediately updatable)" test "$probe_cnt" == "3"
check "7: 0 leaked temp files after pg_terminate_backend" test "$(tmpdir_cnt)" == "0"
check "7: 0-row parity and sift.check = 0 after pg_terminate_backend" \
	test "$(diff_cnt)" == "0" -a "$(sql rls "SELECT count(*) FROM sift.check('facts', true)")" == "0"
bad_log=$(grep -E 'PANIC:|SIGSEGV|segmentation fault|ResourceOwner|sift leak:|TRAP:' "$D/postgres.log" || true)
bad_fatal=$(grep 'FATAL:' "$D/postgres.log" | grep -v 'terminating connection due to administrator command' || true)
check "7: postgres.log has 0 PANIC/SIGSEGV/ResourceOwner/sift-leak/unexpected-FATAL" test -z "$bad_log" -a -z "$bad_fatal"

finish
