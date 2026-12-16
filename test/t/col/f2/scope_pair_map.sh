#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then
	echo '1..0 # SKIP requires Format 2 and testing functions'
	exit 0
fi

deep=$(knob SIFT_PAIR_FULL 1 0)
plan $((9 + 11 * (deep ? 16 : 5)))
node_init pairs 0 "autovacuum = off
sift.async_maintenance = off
jit = off
temp_file_limit = -1
max_worker_processes = 8
max_parallel_workers = 4
max_parallel_workers_per_gather = 0
max_parallel_maintenance_workers = 0"
node_start pairs || bail "start server"
limits=f2_granule_rows=64,scope_build_mem_min=1048576,scope_pool_inline=12288
out=$(sql pairs <<SQL
CREATE EXTENSION pg_sift_test CASCADE;
CREATE FUNCTION stored_totals(regclass, regclass) RETURNS TABLE(group_id bigint, n bigint, total bigint)
	LANGUAGE C STRICT AS 'pg_sift', 'sift_test_scope_totals';
SET sift.test_limits = '$limits';
CREATE TABLE facts(id int, entity_id int, day date, amount int) WITH (parallel_workers = 2);
INSERT INTO facts SELECT i, i, date '2025-01-01' + i / 64, i % 97 FROM generate_series(0, 8191) i;
VACUUM (FREEZE, ANALYZE) facts;
SET sift.test_par_workers = 0;
CREATE INDEX facts_base ON facts USING sift_col(id, entity_id, day, amount)
	WITH (key_order = 'day, id', preagg = 'off', track_changes = 'ctid');
SELECT count(*) FILTER (WHERE level > 0), sum(granules) FILTER (WHERE level > 0), max(granules),
	sum(rows) FILTER (WHERE level > 0), sum(rows) FROM sift.parts('facts_base');
SQL
) || bail "create facts"
check "one part with 128 granules holds all facts" test "$out" = '1|128|128|8192|8192'

out=$(sql pairs 2>&1 <<SQL
SET sift.test_limits = 'f2_granule_rows=64';
CREATE TABLE links(entity_id int NOT NULL, group_id int NOT NULL);
INSERT INTO links SELECT i, i % 4 FROM generate_series(0, 2047) i;
CREATE UNIQUE INDEX links_pairs ON links(group_id, entity_id);
SET temp_file_limit = 0;
CREATE INDEX facts_scope ON facts USING sift_scope(entity_id, day)
	WITH (pairs = 'links(entity_id, group_id) using links_pairs', measures = 'amount', refresh = 'manual');
RESET temp_file_limit;
SET sift.enable_agg = off;
CREATE TEMP TABLE expected AS SELECT group_id, count(*), sum(amount) FROM facts JOIN links USING (entity_id) GROUP BY group_id;
CREATE TEMP TABLE actual AS SELECT * FROM stored_totals('facts_base', 'facts_scope');
SELECT NOT EXISTS (TABLE expected EXCEPT ALL TABLE actual) AND NOT EXISTS (TABLE actual EXCEPT ALL TABLE expected);
DROP INDEX facts_scope;
DROP TABLE links;
SQL
) || bail "$out"
check "a full pair run matches the native join without temporary files" test "$out" = t

verify="SET sift.agg_force = on;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF) TABLE totals;
CREATE TEMP TABLE stored AS SELECT * FROM stored_totals('facts_base', 'facts_scope');
SELECT 'stored', count(*), sum(n) FROM stored;
CREATE TEMP TABLE joined AS TABLE totals;
CREATE TEMP TABLE semi AS TABLE selected;
SET sift.enable_agg = off;
SET sift.enable_scan = off;
SELECT 'matches', NOT EXISTS (TABLE totals EXCEPT ALL TABLE stored)
	AND NOT EXISTS (TABLE stored EXCEPT ALL TABLE totals),
	NOT EXISTS (TABLE totals EXCEPT ALL TABLE joined)
	AND NOT EXISTS (TABLE joined EXCEPT ALL TABLE totals),
	NOT EXISTS (TABLE selected EXCEPT ALL TABLE semi) AND NOT EXISTS (TABLE semi EXCEPT ALL TABLE selected),
	NOT EXISTS (SELECT FROM sift.check('facts_scope'));
DROP TABLE joined, semi, stored;
RESET sift.enable_agg;
RESET sift.enable_scan;"

measure() {
	local peak sort
	local mb=$1 workers=$2 mode=$3 n=$4 settings=${5:-$limits} ddl=${6:-}
	local order='group_id, entity_id' unique=UNIQUE extra='' rows=$n stats=$n admitted=$workers
	local analyze='VACUUM (FREEZE, ANALYZE) links;' label="$mb MiB request $workers $mode $n $ddl $settings"
	case $mode in
		forward) order='entity_id, group_id' ;;
		stale) order='entity_id, group_id'; analyze=''; stats=1 ;;
		duplicates) unique=''; extra='INSERT INTO links VALUES (1, 1), (1, 1), (1, 2);'; rows=$((n+3)); stats=$rows ;;
	esac
	if [[ $mb == 1 || $settings == f2_granule_rows=64 ]]; then admitted=0; fi
	out=$(sql pairs 2>&1 <<SQL
SET sift.test_limits = '$settings';
SET maintenance_work_mem = '${mb}MB';
CREATE TABLE links(entity_id int NOT NULL, group_id int NOT NULL) WITH (parallel_workers = 2);
CREATE $unique INDEX links_pairs ON links($order);
INSERT INTO links VALUES (0, 0);
ANALYZE links;
INSERT INTO links SELECT i, i % 4 FROM generate_series(1, $n - 1) i;
$extra
$analyze
SET sift.test_create_format1 = on;
SET sift.test_par_workers = 0;
CREATE INDEX links_journal ON links USING sift_col(entity_id, group_id) WITH (track_changes = 'ctid');
RESET sift.test_create_format1;
SELECT 'input', pg_get_indexdef(indexrelid, 1, false) || ', ' || pg_get_indexdef(indexrelid, 2, false),
	CASE WHEN indisunique THEN 'UNIQUE' ELSE '' END, (SELECT count(*) FROM links),
	(SELECT count(DISTINCT entity_id) FROM links), (SELECT count(DISTINCT group_id) FROM links), reltuples
FROM pg_index JOIN pg_class ON oid = indrelid WHERE indrelid = 'links'::regclass AND indexrelid = 'links_pairs'::regclass;
SET max_parallel_maintenance_workers = $workers;
SELECT count(*) FROM sift._test_mem_highwater(true);
SELECT count(*) FROM sift._test_f2_scope_build_stats(true);
SET client_min_messages = debug1;
SET sift.test_par_workers = 0;
CREATE INDEX $ddl facts_scope ON facts USING sift_scope(entity_id, day)
	WITH (pairs = 'links(entity_id, group_id) using links_pairs', measures = 'amount', refresh = 'manual');
RESET client_min_messages;
SELECT 'workers', current_setting('sift.test_par_workers'), last_mode, granules FROM sift._test_f2_scope_build_stats();
SELECT scope, peak, budget, begins, checks FROM sift._test_mem_highwater() WHERE scope LIKE 'scope pair%';
CREATE TEMP VIEW totals AS SELECT group_id, count(*), sum(amount) FROM facts JOIN links USING (entity_id) GROUP BY group_id;
CREATE TEMP VIEW selected AS SELECT count(*), sum(amount) FROM facts
	WHERE entity_id IN (SELECT entity_id FROM links WHERE group_id = 1);
$verify
UPDATE links SET group_id = 3 WHERE entity_id = 0;
SELECT * FROM sift.maintain('facts_scope');
$verify
DROP INDEX facts_scope;
DROP TABLE links CASCADE;
SQL
	) || bail "$out"
	diag "$label $(grep -E '^(input|workers|matches|stored)\||scope pair|scope publication|participant granules|Scope Source:|Stored Summaries Read:|^Custom Scan|building sift_scope' <<<"$out" | xargs)"
	check "$label index, rows, members, keys and statistics" test "$(grep '^input|' <<<"$out")" = "input|$order|$unique|$rows|$n|4|$stats"
	if ((admitted)); then
		check "$label two workers and leader fold 128 granules" test "$(grep '^workers|' <<<"$out")" = 'workers|2|parallel|0' -a \
			"$(sed -n 's/.*participant granules = \([0-9]*\),.*/\1/p' <<<"$out" | sort -n | xargs)" = '42 43 43'
	else
		check "$label leader folds 128 granules" test "$(grep '^workers|' <<<"$out")" = 'workers|0|build|128' -a \
			"$(grep -c 'participant granules' <<<"$out")" = 0
	fi
	check "$label join, semi-join and integrity before and after maintenance" test "$(grep -cx 'matches|t|t|t|t' <<<"$out")" = 2
	if [[ $mode == duplicates ]]; then
		check "$label stored multiset" test "$(grep -cx 'stored|4|8195' <<<"$out")" = 2
	else
		check "$label stored plan" test "$(grep -c 'Scope Source: Stored summary' <<<"$out")" = 2 -a \
			"$(grep -c 'Stored Summaries Read: 4' <<<"$out")" = 2
	fi
	check "$label one source traversal and paged view" test "$(grep -c 'scope pair source:' <<<"$out")" = 1 -a \
		"$(grep -c "scope pair source: visits=$rows$" <<<"$out")" = 1 -a \
		"$(grep -c "scope pair build: .*probe=1 stats=$stats members=$n keys=4 rows=$rows " <<<"$out")" = 1
	check "$label fold lookup, ordinal and page counts" awk -v participants="$((admitted + 1))" -v links="$rows" '
		BEGIN {limit = 2; for (p = 1; p < links; p *= 32) limit++}
		/scope pair fold:/ {
			split($0, v, /[= ]+/)
			if (++seen[v[6]] != 1 || v[8] <= 0 || v[10] <= 0 || v[12] <= 0 || v[14] <= 0 ||
				v[16] <= 0 || v[16] + 2 > limit || v[18] <= 0 || v[18] > 131072) bad++
			n++
			points += v[8]
			ords += v[10]
		}
		END {exit bad || n != participants || points != 8192 || ords != 8192 + links % 8192}' <<<"$out"
	check "$label shared layout and participant grants" awk -v workers="$admitted" '
		/participant granules/ {
			if ($NF <= 0 || $NF > 1835008 || $(NF-3) + 0 <= 0 || $(NF-3) + 0 > $NF) bad++
			folds++
		}
		/scope pair shared:/ {
			split($0, v, /[= ]+/)
			n++
			if (v[6] <= 0 || v[8] != 0 || v[10] <= 12288 || v[10] > 524288) bad++
		}
		END {exit bad || n != (workers > 0) || folds != (workers ? workers+1 : 0)}' <<<"$out"
	check "$label publication fits the leader budget" awk -v limit="$((admitted ? 2097152 : mb * 1048576))" -v mode="$mode" '
		/scope publication live=/ {
			split($NF, v, "=")
			if (v[2] <= 0 || v[2] > limit) bad++
			n++
		}
		END {exit bad || (!n && (mode == "reverse" || mode == "duplicates"))}' <<<"$out"
	local budget=$((mb * 262144)) max_run=$((mb * 4096))
	peak=$(awk -F'|' -v b="$budget" '$1 == "scope pair map" && $3 == b && $4 == 1 && $5 > 0 {print $2}' <<<"$out")
	sort=$(awk -F'|' -v b="$budget" '$1 == "scope pairs" && $3 == b && $4 == 1 && $5 > 0 {print $2}' <<<"$out")
	[[ $peak =~ ^[1-9][0-9]*$ && $sort =~ ^[1-9][0-9]*$ ]] || bail "missing map or transient peak: $out"
	check "$label bounded member and key sort passes" awk -v rows="$rows" -v max_run="$max_run" '
		BEGIN {for (run = 256; run * 2 <= max_run; run *= 2) {} for (; run < rows; run *= 8) passes++}
		/scope pair sort:/ {
			split($0, v, /[= ]+/)
			n++
			streams[v[16]]++
			if (v[6] != rows || v[8] != passes || v[10] != rows * (passes+1) ||
				v[12] != rows * (passes+1) || v[14] <= 0 || v[14] > 16 * rows * (passes+1)) bad++
		}
		END {exit n != 2 || bad || streams["members"] != 1 || streams["keys"] != 1}' <<<"$out"
	check "$label transient within $budget bytes" test "$sort" -le "$budget"
	check "$label pair map within 131072 bytes" test "$peak" -le 131072
}

for n in 8192 32768 131072; do measure 1 0 reverse "$n"; done
measure 1 2 reverse 131072
measure 6 2 reverse 32768 "$limits" CONCURRENTLY
if ((deep)); then
	for n in 24576 32768 131072; do measure 6 2 reverse "$n"; done
	for mode in forward stale duplicates; do
		measure 1 0 "$mode" 131072
		measure 6 2 "$mode" 131072
	done
	measure 1 2 reverse 131072 "${limits%,*}"
	measure 6 2 reverse 131072 f2_granule_rows=64
fi

check "paged members, ordinal remapping and key subsets agree with held pairs" test \
	"$(sql pairs "SELECT sift._test_scope_summary('probed', 42) LIKE '%failures=0'")" = t
spec="ON facts USING sift_scope(entity_id, day)
	WITH (pairs = 'links(entity_id, group_id) using links_pairs', measures = 'amount', refresh = 'manual')"
sql pairs <<SQL || bail "prepare pair spill controls"
CREATE TABLE links(entity_id int NOT NULL, group_id int NOT NULL) WITH (parallel_workers = 2);
CREATE UNIQUE INDEX links_pairs ON links(group_id, entity_id);
INSERT INTO links SELECT i, i % 4 FROM generate_series(0, 63) i;
SET sift.test_create_format1 = on;
SET sift.test_par_workers = 0;
CREATE INDEX links_journal ON links USING sift_col(entity_id, group_id) WITH (track_changes = 'ctid');
SQL
serial="SET sift.test_limits = '$limits'; SET maintenance_work_mem = '1MB'; SET temp_file_limit = 0;
	SET sift.test_par_workers = 0; CREATE INDEX facts_scope $spec;"
check "a small serial map fits without temporary files" sql pairs "$serial" "DROP INDEX facts_scope"
sql pairs "INSERT INTO links SELECT i, i % 4 FROM generate_series(64, 32767) i" \
	"VACUUM (FREEZE, ANALYZE) links" || bail "extend pair spill control"
out=$(sql pairs "$serial" 2>&1)
check "an external sort respects disabled temporary files" grep -q 'temporary file size exceeds' <<<"$out"

tmpdir="$(dir pairs)/data/base/pgsql_tmp"
gate=6200
for phase_name in SIFT_F2_GATE_BUILD_SCAN SIFT_F2_GATE_SCOPE_LOOKUP; do
	lock=$((gate + $(phase "$phase_name")))
	tap_tx_hold pairs stop "SELECT pg_advisory_lock($lock)"
	sess_open pairs cancel
	sess_say cancel "\set ON_ERROR_STOP off"
	sess_say cancel "SET sift.test_limits = '$limits'; SET maintenance_work_mem = '6MB'; SET max_parallel_maintenance_workers = 2;" \
		"SET sift.test_phase_gate = $gate; SET sift.test_par_workers = 0; CREATE INDEX CONCURRENTLY facts_scope $spec;"
	sess_say cancel "\echo state|:SQLSTATE"
	sess_say cancel "SELECT 'admitted', sift._test_mem_admitted();"
	leader="FROM pg_stat_progress_create_index WHERE relid = 'facts'::regclass"
	at_gate() {
		[[ $(sql pairs "SELECT count(*) FROM pg_stat_activity a JOIN pg_locks l USING (pid)
			WHERE coalesce(leader_pid, a.pid) IN (SELECT pid $leader)
			AND locktype = 'advisory' AND objid = $lock AND NOT granted") = 3 ]]
	}
	wait_for at_gate 60 || bail "pair readers missing: $(tail -10 "$(dir pairs)/cancel.out")"
	check "$phase_name has live spill files" test "$(find "$tmpdir" -type f -size +0c \
		\( -name members -o -name keys -o -name ordinals \) | wc -l)" -eq 3
	[[ $(sql pairs "SELECT pg_cancel_backend(pid) $leader") == t ]] || bail "cancel failed"
	sess_close cancel || bail "close canceled build"
	tap_tx_release stop
	check "$phase_name releases readers, spill files and reservations" test \
		"$(find "$tmpdir" -mindepth 1 | wc -l)" -eq 0 -a \
		"$(grep -E '^(state|admitted)\|' "$(dir pairs)/cancel.out")" = $'state|57014\nadmitted|0' -a \
		"$(sql pairs "SELECT (SELECT count(*) FROM pg_stat_progress_create_index),
			(SELECT count(*) FROM pg_stat_activity WHERE backend_type = 'parallel worker'),
			(SELECT count(*) FROM pg_locks WHERE locktype = 'page' AND relation = 'facts_base'::regclass),
			(SELECT count(*) FROM pg_ls_tmpdir()), NOT indisvalid FROM pg_index
			WHERE indexrelid = 'facts_scope'::regclass AND indrelid = 'facts'::regclass")" = '0|0|0|0|t'
	sql pairs "DROP INDEX facts_scope" || bail "drop invalid index"
done
finish
