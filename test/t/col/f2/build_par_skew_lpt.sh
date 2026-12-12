#!/usr/bin/env bash
# tap: pooled
# A parallel CREATE INDEX over facts whose last key holds most rows: the merge claims the heaviest partition first, the spill files of the scan
# (f2_b*) are gone once every partition is merged (checked at the scope gate, after the merge and before the commit), and the index matches a
# serial build and the heap.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP Format 2 only'; exit 0; fi

plan 7
[[ -n ${SIFT_TESTING:-} ]] || { skip 7 "needs pg_sift_test"; finish; }

NROWS=${NROWS:-600000}
G=6100

node_init lpt 0 "autovacuum = off
sift.async_maintenance = off
sift.test_create_format1 = off
max_worker_processes = 16
max_parallel_workers = 8
max_parallel_maintenance_workers = 4
min_parallel_table_scan_size = 0"
node_start lpt || bail "start failed"
D=$(dir lpt)

# 55% of the rows spread over keys 1..1000, 45% on key 1001: the split keys of that share collapse into one, the last partition
sql lpt "CREATE EXTENSION pg_sift_test CASCADE" \
	"CREATE TABLE members (member_id int PRIMARY KEY)" \
	"INSERT INTO members SELECT g FROM generate_series(1, 200) g" \
	"CREATE TABLE links (member_id int NOT NULL, scope_id int NOT NULL, PRIMARY KEY (member_id, scope_id))" \
	"INSERT INTO links SELECT m, 1 + m % 16 FROM generate_series(1, 200) m" \
	"CREATE TABLE facts (id int NOT NULL, grp int NOT NULL, member_id int NOT NULL, metric float8 NOT NULL, label text NOT NULL)
		WITH (parallel_workers = 4, autovacuum_enabled = false)" \
	"INSERT INTO facts SELECT i, CASE WHEN i % 20 < 9 THEN 1001 ELSE 1 + (i::int8 * 7919) % 1000 END, 1 + i % 200, (i % 97) * 0.5, md5(i::text)
		FROM generate_series(1, $NROWS) i ORDER BY md5(i::text)" \
	"VACUUM (FREEZE, ANALYZE) members, links, facts" >/dev/null || bail "setup failed"

SPEC="USING sift_col (grp, id, member_id, metric, label) WITH (key_order = 'grp',
	scope = 'scope_id: member_id -> links(member_id, scope_id)')"
SETUP="SET maintenance_work_mem = '16MB'; SET max_parallel_maintenance_workers = 4;"

files_q() {
	echo "SELECT count(*) FILTER (WHERE f LIKE 'f2_b%') || '|' || count(*)
		FROM (SELECT d FROM pg_ls_dir('base/pgsql_tmp', true, false) d WHERE d LIKE '%.fileset' OFFSET 0) s,
			LATERAL pg_ls_dir('base/pgsql_tmp/' || s.d, true, false) f"
}

sess_open lpt gate
sess_say gate "SELECT pg_advisory_lock($((G + $(phase SIFT_F2_GATE_SCOPE)))); \\echo @@held"
wait_for "grep -q '@@held' '$D/gate.out'" 30 || bail "gate lock failed"

sess_open lpt par
sess_say par "SET application_name = 'lpt_par'; $SETUP SET sift.test_phase_gate = $G;" \
	"CREATE INDEX facts_par ON facts $SPEC;" \
	"SELECT 'STATS:' || partitions || '|' || workers_launched || '|' || ambuild_temp_files || '|' || spilled_slices || '|' || first_claim FROM sift._test_build_stats();" \
	"SELECT 'par_done';"

wait_for "[[ \$(sql lpt \"SELECT count(*) FROM pg_stat_activity WHERE application_name = 'lpt_par' AND backend_type = 'client backend' AND wait_event = 'advisory'\") -ge 1 ]]" 120 ||
	bail "parallel build did not reach the scope gate"
AT_GATE=$(sql lpt "$(files_q)")
sess_say gate "SELECT pg_advisory_unlock($((G + $(phase SIFT_F2_GATE_SCOPE))));"
sess_close gate
wait_for "grep -qx par_done '$D/par.out'" 120 || bail "parallel build did not finish"
STATS=$(sed -n 's/^STATS://p' "$D/par.out" | tail -n 1)
sess_close par
IFS='|' read -r parts workers tfiles spilled first <<<"$STATS"
IFS='|' read -r stage_files all_files <<<"$AT_GATE"

check "parallel build spilled its scan over several partitions (partitions=$parts workers=$workers temp_files=$tfiles spilled_slices=$spilled)" \
	test "${parts:-0}" -ge 4 -a "${workers:-0}" -ge 2 -a "${tfiles:-0}" -gt 0 -a "${spilled:-0}" -gt 0
check "the merge claimed the heaviest partition, the last one, first (first_claim=$first partitions=$parts)" \
	test "${first:--1}" -eq $((parts - 1))
check "no f2_b* spill file is left after the merge, before the commit (f2_b=$stage_files of $all_files fileset files)" \
	test "${stage_files:-9}" -eq 0 -a "${all_files:-0}" -gt 0

Q="SELECT md5(string_agg(r, ',' ORDER BY r)) FROM (
		SELECT 'a' || count(*) || ':' || sum(id) AS r FROM facts WHERE grp = 1001
		UNION ALL SELECT 'b' || count(*) || ':' || sum(id) FROM facts WHERE grp BETWEEN 10 AND 600
		UNION ALL SELECT 'c' || count(*) || ':' || sum(metric) FROM facts WHERE grp < 5) x"
READS="SET enable_seqscan = off; SET enable_indexscan = off; SET enable_bitmapscan = on; $Q"
HEAP=$(sql lpt "SET sift.enable_agg = off; SET sift.enable_col_scan = off; SET enable_indexscan = off; SET enable_bitmapscan = off; $Q")
PAR=$(sql lpt "$READS")
PAR_VERIFY=$(sql lpt "SELECT sift.col_verify('facts_par', true) IS NOT NULL")
sql lpt "DROP INDEX facts_par" >/dev/null || bail "drop facts_par failed"
sql lpt "$SETUP SET max_parallel_maintenance_workers = 0;" "CREATE INDEX facts_ser ON facts $SPEC" >/dev/null || bail "serial build failed"
SER=$(sql lpt "$READS")

check "parallel reads match the serial build and the heap ($PAR / $SER / $HEAP)" test -n "$HEAP" -a "$PAR" = "$HEAP" -a "$SER" = "$HEAP"
check "sift.col_verify passes on the parallel build" test "$PAR_VERIFY" = "t"
check "pg_ls_tmpdir is empty after the builds" test "$(sql lpt "SELECT count(*) FROM pg_ls_tmpdir()")" -eq 0
traps=$(grep -cE 'TRAP:|PANIC:|terminated by signal' <(node_log lpt) || true)
check "server log has no crash ($traps)" test "$traps" -eq 0

finish
