scope_limits='f2_granule_rows=64,scope_build_mem_min=1048576,scope_pool_inline=12288'

scope_fixture_init() {
	node_init mem 0 "autovacuum = off
sift.async_maintenance = off
maintenance_work_mem = '6MB'
work_mem = '2MB'
jit = off
temp_file_limit = -1
max_worker_processes = 8
max_parallel_workers = 4
max_parallel_workers_per_gather = 0
max_parallel_maintenance_workers = 0"
	node_start mem || bail "start server"
	sql mem <<'SQL' >/dev/null || bail "create pairs"
CREATE EXTENSION pg_sift_test CASCADE;
CREATE TABLE links(entity_id int NOT NULL, group_id int NOT NULL, active boolean) WITH (parallel_workers = 2);
CREATE UNIQUE INDEX links_active_pairs ON links(entity_id, group_id) WHERE active;
INSERT INTO links SELECT i, i % 4, true FROM generate_series(0, 255) i;
INSERT INTO links VALUES (0, 1, false);
VACUUM (FREEZE, ANALYZE) links;
SQL
}

scope_fixture_base() {
	local layout=$1 granules=$2 slice=0 actual expected="1|$2|$2"
	if [[ $layout == many ]]; then
		slice='(i - 1) / 64'
		expected="$granules|$granules|1"
	fi
	actual=$(sql mem <<SQL
SET sift.test_limits = '$scope_limits';
SET max_parallel_maintenance_workers = 0;
SET maintenance_work_mem = '256MB';
CREATE TABLE facts(id int, entity_id int, day date, a int, b int, c int, d int, amount int, score int, j jsonb,
	deleted_at timestamp, bucket date) WITH (parallel_workers = 2);
INSERT INTO facts SELECT i, ((i - 1) / 32) % 256, date '2025-01-01' + i % 7, i % 2, i % 3, i % 4, i % 5, i % 97, i % 23,
	jsonb_build_object('x', i % 10, 'y', i % 11), CASE WHEN i % 31 = 0 THEN timestamp '2025-01-01' END,
	date '2025-01-01' + $slice FROM generate_series(1, $((granules * 64))) i;
VACUUM (FREEZE, ANALYZE) facts;
SET sift.test_par_workers = 0;
CREATE INDEX facts_base ON facts USING sift_col(id, entity_id, day, a, b, c, d, amount, score, j, deleted_at, bucket)
	WITH (key_order = 'bucket, id', time_slice = '1 day', paths = 'j.* float8', preagg = 'off', track_changes = 'ctid');
SELECT count(*), sum(granules), max(granules), sum(rows),
	(SELECT count(*) FROM sift.parts('facts_base') WHERE level = 0), current_setting('sift.test_par_workers')
	FROM sift.parts('facts_base') WHERE level > 0;
SQL
	) || bail "base build failed"
	diag "$layout $granules parts|granules|max|rows|tail|workers $actual"
	[[ $actual == "$expected|$((granules * 64))|0|0" ]] || bail "unexpected base geometry"
}

scope_fixture_ddl() {
	local workers=$1 concurrently=${2:-} savepoint=${3:-}
	cat <<SQL
SET sift.test_limits = '$scope_limits';
SET max_parallel_maintenance_workers = $workers;
SET client_min_messages = debug1;
SET sift.test_par_workers = 0;
$savepoint
CREATE INDEX $concurrently facts_scope ON facts USING sift_scope(entity_id, day)
	WITH (base = 'facts_base', pairs = 'links(entity_id, group_id) using links_active_pairs', dims = 'a, b, c, d',
	measures = 'amount, score, j.*: [6.0, 8.0]') WHERE deleted_at IS NULL;
SQL
}

scope_fixture_check() {
	local label=$1 coverage=$2 group=${3:-1} result
	result=$(sql mem <<SQL
CREATE TEMP VIEW cuts AS SELECT count(*), sum(amount) AS total, sum(score) AS points,
	count(*) FILTER (WHERE (j->>'x')::float8 < 6) AS low,
	count(*) FILTER (WHERE (j->>'y')::float8 >= 8) AS high
	FROM facts JOIN links USING (entity_id) WHERE active AND group_id = $group AND deleted_at IS NULL;
SET sift.agg_force = on;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF) TABLE cuts;
CREATE TEMP TABLE actual AS TABLE cuts;
SELECT 'answer', * FROM actual;
SET sift.enable_agg = off;
SET sift.enable_scan = off;
SELECT 'matches', NOT EXISTS ((TABLE cuts EXCEPT ALL TABLE actual) UNION ALL (TABLE actual EXCEPT ALL TABLE cuts));
SELECT 'clean', NOT EXISTS (SELECT FROM sift.check('facts_scope'));
SQL
	) || bail "oracle failed"
	diag "$(grep -E 'Scope Source|Summary Coverage|Stored Summaries Read|^answer' <<<"$result")"
	check "$label group $group reads the stored scope" grep -q 'Scope Source: Stored summary' <<<"$result"
	check "$label group $group consumes the summary" grep -q 'Stored Summaries Read: 1$' <<<"$result"
	check "$label group $group coverage" grep -q "Summary Coverage: $coverage" <<<"$result"
	check "$label group $group matches PostgreSQL" grep -qx 'matches|t' <<<"$result"
	check "$label passes sift.check" grep -qx 'clean|t' <<<"$result"
	scope_answer=$(grep '^answer|' <<<"$result") || bail "missing stored answer"
}

scope_at_gate() {
	[[ $(sql mem "SELECT count(*) FROM pg_stat_activity JOIN pg_locks USING (pid)
		WHERE application_name = 'scope_build' AND locktype = 'advisory' AND NOT granted
		AND classid = $1 AND objid = $2") == "$3" ]]
}

scope_wait_gate() {
	local file
	file=$(dir mem)/build.out
	wait_for "scope_at_gate $1 $2 $3 || grep -Eq '^state[|]|ERROR:' '$file'" 60 &&
		! grep -Eq '^state[|]|ERROR:' "$file" || bail "gate $2: $(tail "$file")"
}

scope_progress() {
	sql mem "SELECT pid, tuples_done, tuples_total, blocks_done, blocks_total
		FROM pg_stat_progress_create_index WHERE relid = 'facts'::regclass"
}

scope_edit_links() {
	sql mem "BEGIN; LOCK TABLE links IN ROW EXCLUSIVE MODE NOWAIT;
		UPDATE links SET active = true WHERE entity_id = 0 AND group_id = 1;
		DELETE FROM links WHERE entity_id = 1;
		INSERT INTO links VALUES (2, 1, true); COMMIT;" || bail "edit pairs during scan"
	check "edits committed during scan" test "$(sql mem "SELECT count(*) FROM links WHERE active AND group_id = 1")" = 65
}

scope_fixture_build() {
	local label=$1 granules=$2 mode=$3 action=${4:-build} workers=2 concurrent= gate=6200
	local file lookup pid rows total blocks pages stage end state savepoint=
	file=$(dir mem)/build.out
	lookup=$((gate + $(phase SIFT_F2_GATE_SCOPE_LOOKUP)))
	[[ $mode == serial ]] && workers=0
	[[ $mode == cic ]] && concurrent=CONCURRENTLY
	tap_tx_hold mem scan "SELECT pg_advisory_lock($lookup)"
	sess_open mem build
	sess_say build "\set ON_ERROR_STOP on"
	sess_say build "SET application_name = 'scope_build'; SET sift.test_phase_gate = $gate; SET sift.test_build_gate = on;"
	[[ $action == rollback ]] && savepoint="BEGIN; SAVEPOINT before_build;"
	[[ $action == cancel* || $action == rollback ]] && sess_say build "\set ON_ERROR_STOP off"
	sess_say build "$(scope_fixture_ddl "$workers" "$concurrent" "$savepoint")"
	sess_say build "\echo state|:SQLSTATE"
	scope_wait_gate 0 "$lookup" "$((workers + 1))"
	stage=$(scope_progress) || bail "read scan progress"
	IFS='|' read -r pid rows total blocks pages <<<"$stage"
	scope_pids=$(sql mem "SELECT string_agg(pid::text, ',' ORDER BY pid) FROM pg_stat_activity
		WHERE (pid = $pid OR leader_pid = $pid) AND wait_event = 'advisory'") || bail "participant IDs"
	diag "$label lookup pid|rows|total|blocks|pages $stage participants=$scope_pids"
	check "$label partial progress" test "$rows" -gt 0 -a "$rows" -lt "$total" -a "$total" = "$((64 * granules))" \
		-a "$blocks" -gt 0 -a "$blocks" -lt "$pages"
	[[ $action == edit ]] && scope_edit_links
	if [[ $action == cancel_scan || $action == rollback ]]; then
		end=scan
	else
		tap_tx_hold mem publish "SELECT pg_advisory_lock(20983, 8)"
		tap_tx_release scan
		scope_wait_gate 20983 8 1
		stage=$(scope_progress) || bail "read publication progress"
		diag "$label publish pid|rows|total|blocks|pages $stage"
		check "$label complete progress" test "$stage" = "$pid|$total|$total|$pages|$pages"
		end=publish
	fi
	if [[ $action == cancel* || $action == rollback ]]; then
		state=57014
		[[ $(sql mem "SELECT pg_cancel_backend($pid)") == t ]] || bail "cancel failed"
		wait_for "grep -q '^state|' '$file'" 60 || bail "cancel: $(tail "$file")"
	else
		state=00000
	fi
	tap_tx_release "$end"
	sess_say build "\set ON_ERROR_STOP on"
	[[ $action == rollback ]] && sess_say build "ROLLBACK TO before_build; COMMIT;"
	sess_say build "SELECT 'summary', pg_backend_pid(), current_setting('sift.test_par_workers'), last_mode, granules,
		sift._test_mem_admitted() FROM sift._test_f2_scope_build_stats();"
	sess_close build || bail "scope build: $(tail "$file")"
	scope_output=$(grep -E 'scope (launch|inference|summary|handoff)|participant granules|^summary\||^state\|' "$file")
	diag "$scope_output"
	grep -qx "state|$state" "$file" || bail "$label unexpected SQLSTATE"
	grep -Eq "^summary[|]$pid[|]$workers[|].*[|]0$" "$file" || bail "$label workers or admission"
	[[ $(tr ',' ' ' <<<"$scope_pids" | wc -w) -eq $((workers + 1)) ]] || bail "$label missing live participants"
	check "$label clears progress, parallel workers, read locks and temp files" test "$(sql mem "
		SELECT (SELECT count(*) FROM pg_stat_progress_create_index),
			(SELECT count(*) FROM pg_stat_activity WHERE backend_type = 'parallel worker'),
			(SELECT count(*) FROM pg_locks WHERE locktype = 'page' AND relation = 'facts_base'::regclass),
			(SELECT count(*) FROM pg_ls_tmpdir())")" = '0|0|0|0'
	if [[ $action == rollback ]]; then
		check "$label rolled back the index" test "$(sql mem "SELECT to_regclass('facts_scope') IS NULL")" = t
	elif [[ $state == 57014 ]]; then
		[[ $(sql mem "SELECT NOT indisvalid FROM pg_index WHERE indexrelid = 'facts_scope'::regclass
			AND indrelid = 'facts'::regclass") == t ]] || bail "expected invalid index"
		sql mem "DROP INDEX facts_scope" || bail "drop invalid index"
		if [[ $action == cancel_spill ]]; then
			check "$label spilled before cancellation" grep -Eq 'scope handoff id=0 spill=[1-9]' "$file"
		fi
	else
		check "$label published a valid index" test "$(sql mem "SELECT indisready AND indisvalid FROM pg_index
			WHERE indexrelid = 'facts_scope'::regclass")" = t
	fi
}
