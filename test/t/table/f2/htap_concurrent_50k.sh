#!/usr/bin/env bash
# Concurrent 50K-row disjoint UPDATEs on an unpartitioned sift_table without relation lock escalation,
# plus Format 2.1 log-manifest + custom-RMGR L0/pend_del WAL crash recovery check.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

node_init htap50k 92 "autovacuum = off
shared_preload_libraries = 'pg_sift'
sift.async_maintenance = off"
node_start htap50k || bail "start failed"

sql htap50k "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "extension failed"
sql htap50k "
CREATE TABLE facts (id int, entity_id int, metric bigint) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO facts SELECT g, g % 100, g FROM generate_series(1, 100000) g;
" >/dev/null || bail "fixture setup failed"

flag_dir="$(dir htap50k)/sync"
mkdir -p "$flag_dir"

# Session A updates 50,000 rows (id <= 50000) and holds its transaction open until Session B finishes.
psql -X -qAt -U postgres -h "$(dir htap50k)/sock" -p "$(port htap50k)" -d postgres >"$flag_dir/a.out" 2>"$flag_dir/a.err" <<SQL &
BEGIN;
UPDATE facts SET metric = metric + 10 WHERE id <= 50000;
SELECT count(*) FROM pg_locks
 WHERE relation = 'facts'::regclass
   AND mode IN ('ExclusiveLock', 'AccessExclusiveLock', 'ShareRowExclusiveLock');
\! touch "$flag_dir/a_ready"
\! bash -c 'until [[ -f "$flag_dir/b_done" ]]; do sleep 0.02; done'
COMMIT;
SQL
pid_a=$!

wait_for "test -f '$flag_dir/a_ready'" 30 || bail "session A did not finish 50K update"

# Session B concurrently updates the disjoint 50,000 rows (id > 50000) while Session A holds its row locks.
b_esc=$(sql htap50k "
BEGIN;
UPDATE facts SET metric = metric + 20 WHERE id > 50000;
SELECT count(*) FROM pg_locks
 WHERE relation = 'facts'::regclass
   AND mode IN ('ExclusiveLock', 'AccessExclusiveLock', 'ShareRowExclusiveLock');
COMMIT;
" | tail -n 1)
touch "$flag_dir/b_done"
wait "$pid_a" || bail "session A failed: $(cat "$flag_dir/a.err")"
a_esc=$(head -n 1 "$flag_dir/a.out")

# Immediate crash + WAL recovery after concurrent 50K updates + L0/pend_del + log manifest commits.
pg_ctl -D "$(dir htap50k)/data" -m immediate stop >/dev/null 2>&1 || bail "immediate stop failed"
node_start htap50k || bail "recovery start failed"

# Exercise BufFile sorted-TID spill path (>65,536 rows in one txn) with zero relation lock escalation
spill_esc=$(sql htap50k "
BEGIN;
UPDATE facts SET metric = metric + 1 WHERE id <= 70000;
SELECT count(*) FROM pg_locks
 WHERE relation = 'facts'::regclass
   AND mode IN ('ExclusiveLock', 'AccessExclusiveLock', 'ShareRowExclusiveLock');
COMMIT;
" | tail -n 1)

# Exercise spilled 70K-row ROLLBACK cleanup (XACT_EVENT_ABORT): zero coarse locks, concurrent disjoint
# UPDATE succeeds without waiting, immediate post-rollback UPDATE on id <= 70000 does not block,
# zero leaked temp files in base/pgsql_tmp, exact parity, and bounded during-execution peak RSS (< 64 MB).
pre_rb_sum=$(sql htap50k "SELECT sum(metric) FROM facts")
psql -X -qAt -U postgres -h "$(dir htap50k)/sock" -p "$(port htap50k)" -d postgres >"$flag_dir/rb.out" 2>"$flag_dir/rb.err" <<SQL &
SELECT sift._test_rss_peak_start();
BEGIN;
UPDATE facts SET metric = metric + 7 WHERE id <= 70000;
SELECT count(*) FROM pg_locks
 WHERE relation = 'facts'::regclass
   AND mode IN ('ExclusiveLock', 'AccessExclusiveLock', 'ShareRowExclusiveLock');
\! touch "$flag_dir/rb_ready"
\! bash -c 'until [[ -f "$flag_dir/rb_b_done" ]]; do sleep 0.02; done'
ROLLBACK;
SELECT sift._test_rss_peak_stop();
SQL
pid_rb=$!

wait_for "test -f '$flag_dir/rb_ready'" 30 || bail "rollback session did not finish 70K update"

rb_disjoint_ok=0
if sql htap50k "SET lock_timeout = '15s'; BEGIN; UPDATE facts SET metric = metric + 3 WHERE id > 70000; COMMIT;" >/dev/null 2>"$flag_dir/rb_b.err"; then
	rb_disjoint_ok=1
fi
touch "$flag_dir/rb_b_done"
wait "$pid_rb" || bail "rollback session failed: $(cat "$flag_dir/rb.err")"

rb_rss_base=$(sed -n '1p' "$flag_dir/rb.out")
rb_esc=$(sed -n '2p' "$flag_dir/rb.out")
rb_rss_peak=$(sed -n '3p' "$flag_dir/rb.out")
rb_rss_base="${rb_rss_base:-0}"
rb_esc="${rb_esc:-99}"
rb_rss_peak="${rb_rss_peak:-0}"
rb_rss_delta=$((rb_rss_peak - rb_rss_base))

# Immediate post-rollback UPDATE on id <= 70000 must succeed without blocking on phantom row locks
rb_reacquire_ok=0
if sql htap50k "SET lock_timeout = '15s'; UPDATE facts SET metric = metric + 1 WHERE id <= 70000;" >/dev/null 2>"$flag_dir/rb_re.err"; then
	rb_reacquire_ok=1
fi

tmp_leaks=0
if [[ -d "$(dir htap50k)/data/base/pgsql_tmp" ]]; then
	tmp_leaks=$(find "$(dir htap50k)/data/base/pgsql_tmp" -mindepth 1 | wc -l)
fi
want_post_rb_sum=$((pre_rb_sum + 30000 * 3 + 70000 * 1))
got_post_rb_sum=$(sql htap50k "SELECT sum(metric) FROM facts")
got_post_rb_cnt=$(sql htap50k "SELECT count(*) FROM facts")
dbg_assert=$(sql htap50k "SHOW debug_assertions")
diag "spill_rollback: esc=${rb_esc} rss_base=${rb_rss_base}kB rss_peak=${rb_rss_peak}kB rss_delta=${rb_rss_delta}kB tmp_leaks=${tmp_leaks}"

# Concurrent DELETE + VACUUM vs INSERT vblock recycling stress (zero VM wipe, zero duplicate TIDs)
sql htap50k "
CREATE TABLE dims (id int, grp int, val text) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO dims SELECT g, g % 20, 'v' || g FROM generate_series(1, 10000) g;
DELETE FROM dims WHERE id <= 8000;
" "VACUUM dims" >/dev/null || bail "recycle setup failed"

(
	sql htap50k "DO \$\$
	DECLARE i int;
	BEGIN
		FOR i IN 1..15 LOOP
			INSERT INTO dims SELECT 100000 + i * 1000 + g, g % 20, 'ins' || i FROM generate_series(1, 500) g;
		END LOOP;
	END \$\$;" >"$flag_dir/ins.out" 2>&1
) &
pid_ins=$!

(
	for i in 1 2 3 4 5 6; do
		sql htap50k "DELETE FROM dims WHERE id BETWEEN 8000 + ($i - 1) * 200 AND 8000 + $i * 200 - 1" >/dev/null 2>&1 || true
		sql htap50k "VACUUM dims" >/dev/null 2>&1 || true
	done
) &
pid_vac=$!

wait "$pid_ins" || bail "concurrent insert failed: $(cat "$flag_dir/ins.out")"
wait "$pid_vac" || bail "concurrent vacuum failed"

dup_tids=$(sql htap50k "SELECT count(*) - count(DISTINCT ctid) FROM dims")
dims_chk=$(sql htap50k "SELECT count(*) FROM sift.check('dims', true)")
sql htap50k "TRUNCATE dims; INSERT INTO dims VALUES (1, 1, 'ok'); DROP TABLE dims;" >/dev/null || bail "truncate/drop failed"

plan 15
check "session A 50K update had zero relation lock escalation" test "$a_esc" == "0"
check "session B concurrent 50K update had zero relation lock escalation" test "$b_esc" == "0"
check "all 100K rows preserved after crash recovery and rollback" test "$got_post_rb_cnt" == "100000"
check "exact sum preserved after concurrent 50K, 70K commit, 70K rollback, and post-rollback updates" test "$got_post_rb_sum" == "$want_post_rb_sum"
check "sift.check reports 0 errors after recovery and rollback" test "$(sql htap50k "SELECT count(*) FROM sift.check('facts', true)")" == "0"
check "70K-row spilled tier-1 update had zero relation lock escalation" test "$spill_esc" == "0"
check "70K-row spilled ROLLBACK had zero relation lock escalation" test "$rb_esc" == "0"
check "disjoint UPDATE (id > 70000) completed without blocking during 70K spilled txn" test "$rb_disjoint_ok" == "1"
check "post-ROLLBACK UPDATE (id <= 70000) acquired locks immediately without blocking" test "$rb_reacquire_ok" == "1"
check "0 leaked temp files in base/pgsql_tmp after 70K spilled ROLLBACK" test "$tmp_leaks" == "0"
if [[ "$dbg_assert" == "on" ]]; then
	skip "70K spilled UPDATE peak RSS delta skipped under debug_assertions"
else
	check "70K spilled UPDATE during-execution peak RSS delta < 64 MB (${rb_rss_delta} kB)" test "$rb_rss_delta" -lt 65536
fi
check "concurrent VACUUM + INSERT vblock recycle produced 0 duplicate TIDs" test "$dup_tids" == "0"
check "sift.check reports 0 errors after concurrent vblock recycle" test "$dims_chk" == "0"
check "pre-rollback committed sum matched 5001620000" test "$pre_rb_sum" == "5001620000"
check "sift._test_rss_peak_stop returned valid peak RSS (${rb_rss_peak} kB)" test "$rb_rss_peak" -ge "$rb_rss_base" -a "$rb_rss_peak" -gt 0

finish
