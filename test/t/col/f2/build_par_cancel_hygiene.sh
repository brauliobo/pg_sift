#!/usr/bin/env bash
# tap: pooled
# A worker of a parallel CREATE INDEX terminated while it scans: the leader stops the build at once with the worker's error instead of waiting
# for it at the next phase, no temp file is left, and the build run again succeeds and verifies.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP Format 2 only'; exit 0; fi

plan 6
[[ -n ${SIFT_TESTING:-} ]] || { skip 6 "needs pg_sift_test"; finish; }

NROWS=${NROWS:-400000}
G=6200

node_init pch 0 "autovacuum = off
sift.async_maintenance = off
sift.test_create_format1 = off
max_worker_processes = 16
max_parallel_workers = 8
max_parallel_maintenance_workers = 4
min_parallel_table_scan_size = 0"
node_start pch || bail "start failed"
D=$(dir pch)

sql pch "CREATE EXTENSION pg_sift_test CASCADE" \
	"CREATE TABLE facts (id int NOT NULL, grp int NOT NULL, metric float8 NOT NULL, label text NOT NULL)
		WITH (parallel_workers = 4, autovacuum_enabled = false)" \
	"INSERT INTO facts SELECT i, 1 + (i::int8 * 7919) % 5000, (i % 97) * 0.5, md5(i::text) FROM generate_series(1, $NROWS) i ORDER BY md5(i::text)" \
	"VACUUM (FREEZE, ANALYZE) facts" >/dev/null || bail "setup failed"

SPEC="USING sift_col (grp, id, metric, label) WITH (key_order = 'grp')"
SETUP="SET maintenance_work_mem = '16MB'; SET max_parallel_maintenance_workers = 4;"

sess_open pch gate
sess_say gate "SELECT pg_advisory_lock($((G + $(phase SIFT_TEST_PHASE_COL_BUILD_SCAN)))); \\echo @@held"
wait_for "grep -q '@@held' '$D/gate.out'" 30 || bail "gate lock failed"

sess_open pch build
sess_say build "SET application_name = 'pch_build'; $SETUP SET sift.test_phase_gate = $G;" \
	"CREATE INDEX facts_idx ON facts $SPEC;" \
	"SELECT 'build_done';"

wait_for "[[ \$(sql pch \"SELECT count(*) FROM pg_stat_activity WHERE application_name = 'pch_build' AND backend_type = 'parallel worker' AND wait_event = 'advisory'\") -ge 1 ]]" 60 ||
	bail "no parallel worker reached the scan gate"
t0=$(date +%s%N)
killed=$(sql pch "SELECT count(*) FILTER (WHERE pg_terminate_backend(pid)) FROM (SELECT pid FROM pg_stat_activity
	WHERE application_name = 'pch_build' AND backend_type = 'parallel worker' AND wait_event = 'advisory' LIMIT 1) w")
wait_for "grep -q build_done '$D/build.out'" 30 || bail "the leader did not stop"
elapsed_ms=$((($(date +%s%N) - t0) / 1000000))
sess_say gate "SELECT pg_advisory_unlock($((G + $(phase SIFT_TEST_PHASE_COL_BUILD_SCAN))));"
sess_close gate
sess_close build
msg=$(grep -m1 'ERROR' "$D/build.out" || true)

check "the leader stopped with the terminated worker's error within 5 s (killed=$killed elapsed=${elapsed_ms}ms: $msg)" \
	test "${killed:-0}" -eq 1 -a "$elapsed_ms" -lt 5000 -a -n "$msg"
wait_for "[[ \$(sql pch \"SELECT count(*) FROM pg_stat_activity WHERE application_name = 'pch_build'\") == 0 ]]" 20
check "no worker of the build is left" test "$(sql pch "SELECT count(*) FROM pg_stat_activity WHERE application_name = 'pch_build'")" -eq 0
# the cache of an object store tier lives in pgsql_tmp across sessions by design (scripts/mem/leakcheck.sh): a pooled lane may hold one of an earlier job
check "no temp file is left (pg_ls_tmpdir, pgsql_tmp)" \
	test "$(sql pch "SELECT (SELECT count(*) FROM pg_ls_tmpdir()) + (SELECT count(*) FROM pg_ls_dir('base/pgsql_tmp', true, false) f
		WHERE f NOT LIKE 'pgsql\_tmp\_sift\_tier.%')")" -eq 0

sql pch "$SETUP" "CREATE INDEX facts_idx ON facts $SPEC" >/dev/null
check "the build run again succeeds" test "$(sql pch "SELECT count(*) FROM pg_class WHERE relname = 'facts_idx'")" -eq 1
check "sift.col_verify passes on it" test "$(sql pch "SELECT sift.col_verify('facts_idx', true) IS NOT NULL")" = "t"
traps=$(grep -cE 'TRAP:|PANIC:|terminated by signal' <(node_log pch) || true)
check "server log has no crash ($traps)" test "$traps" -eq 0

finish
