#!/usr/bin/env bash
. "$SIFT_REPO/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then
	echo '1..0 # SKIP requires Format 2 and testing functions'
	exit 0
fi

done_testing
node_init spans 0 "autovacuum = off
sift.async_maintenance = off
max_worker_processes = 8
max_parallel_workers = 4
max_parallel_maintenance_workers = 2
sift.max_server_memory_usage = '1GB'"
node_start spans || bail "start server"
log=$(dir spans)/postgres.log
sql spans <<'SQL' >/dev/null || bail "create fixture helpers"
CREATE EXTENSION pg_sift_test CASCADE;
CREATE TABLE members (member int, grp int, PRIMARY KEY (member, grp));
INSERT INTO members SELECT i, i % 4 FROM generate_series(0, 63) i;
CREATE TABLE solo (member int, grp int, PRIMARY KEY (member, grp));
INSERT INTO solo SELECT i, i FROM generate_series(0, 63) i;
ANALYZE members, solo;
CREATE INDEX members_journal ON members USING sift_col (member, grp) WITH (track_changes = 'ctid');

CREATE FUNCTION uses_index(query text, index_name text) RETURNS bool
LANGUAGE plpgsql SET sift.enable_agg = on SET sift.enable_scan = on AS $$
DECLARE plan jsonb;
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, FORMAT JSON) ' || query INTO plan;
	RETURN EXISTS (SELECT FROM jsonb_path_query(plan, '$.**') item
		WHERE item = to_jsonb(index_name) OR item = to_jsonb(index_name || ' (granule)'));
END
$$;

CREATE FUNCTION same_rows(query text, expected text) RETURNS bool
LANGUAGE plpgsql SET sift.enable_agg = on SET sift.enable_scan = on AS $$
DECLARE same bool;
BEGIN
	EXECUTE 'CREATE TEMP TABLE actual AS ' || query;
	EXECUTE format('SELECT NOT EXISTS ((TABLE actual EXCEPT ALL TABLE %1$s) UNION ALL (TABLE %1$s EXCEPT ALL TABLE actual))', expected) INTO same;
	DROP TABLE actual;
	RETURN same;
END
$$;

CREATE FUNCTION base_blocks() RETURNS bigint LANGUAGE sql AS $$
	SELECT idx_blks_hit + idx_blks_read FROM pg_statio_user_indexes WHERE indexrelname = 'facts_base'
$$;
SQL

# build KIND ROWS MWM RUNS [LIMITS] [TEMP_FILE_LIMIT]: the derived index of KIND (preagg; scope of 4 groups; keys: scope of 64 groups; maps: scope that also cuts
# the 40 keys of a metrics map) built over
# ROWS fact rows with maintenance_work_mem MWM, by each run of RUNS (serial, parallel) on the same base; the answers of the last build with the index are compared with PostgreSQL and with those of a serial build
build() {
	local kind=$1 rows=$2 mwm=$3 runs=$4 limits=${5:-} tfl=${6:--1} first lines
	first=$(wc -l <"$log")
	if ! out=$(
		{
			printf '\\set rows %s\n\\set kind %s\n\\set mwm %s\n\\set tfl %s\n\\set days %s\n\\set dv_day %s\n' "$rows" "$kind" "$mwm" "$tfl" "${DAYS:-2}" "${DV_DAY:-}"
			printf "SET sift.test_limits = 'f2_granule_rows=64,scope_build_mem_min=786432%s';\n" "$limits"
			cat <<'SQL'
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET sift.agg_force = on;
SET jit = off;
CREATE TABLE facts (id int, member int, day date, kind int, amount int, metrics jsonb) WITH (parallel_workers = 2);
SELECT :'kind' = 'preagg' AS preagg, :'kind' = 'maps' AS maps, CASE :'kind' WHEN 'keys' THEN 'solo' ELSE 'members' END AS pairs \gset
SELECT :'pairs' || '(member, grp)' AS pairs_ref \gset
INSERT INTO facts
SELECT i, i % 64, date '2025-01-01' + CASE WHEN :'kind' <> 'preagg' THEN 0 WHEN :days > 2 AND i > :rows * 15 / 16 THEN 2 WHEN i > :rows * 7 / 8 THEN 1 ELSE 0 END, i % 5,
	CASE WHEN i % 11 <> 0 THEN i % 97 - 48 END,
	CASE WHEN :'kind' = 'maps' THEN (SELECT jsonb_object_agg('k' || k, (i + k) % 10) FROM generate_series(0, 39) k) END
FROM generate_series(1, :rows) i;
VACUUM (FREEZE, ANALYZE) facts;
\if :maps
	CREATE INDEX facts_base ON facts USING sift_col (day, id, member, kind, amount, metrics)
	WITH (key_order = 'day, id', time_slice = '1 day', preagg = 'off', paths = 'metrics.* float8', track_changes = 'ctid');
\else
	CREATE INDEX facts_base ON facts USING sift_col (day, id, member, kind, amount)
	WITH (key_order = 'day, id', time_slice = '1 day', preagg = 'off', track_changes = 'ctid');
\endif
SELECT :'dv_day' <> '' AS dv \gset
\if :dv
	DELETE FROM facts WHERE day = date '2025-01-01' + :'dv_day'::int AND id % 13 = 0;
	VACUUM facts;
\endif
SELECT 'parts|' || string_agg(granules::text, ',' ORDER BY granules DESC) FROM sift.parts('facts_base') WHERE level > 0;
SELECT 'dv|' || coalesce(string_agg(granules::text, ',' ORDER BY granules DESC), '') FROM sift.parts('facts_base') WHERE level > 0 AND has_dv;
\if :preagg
	SELECT 'SELECT kind, count(*), sum(amount), min(amount), max(amount) FROM facts GROUP BY kind' AS q, 'facts_derived' AS ix \gset
\elif :maps
	SELECT 'SELECT kind, count(*) AS n, count(*) FILTER (WHERE (metrics->>''k7'')::float8 < 6) AS low, count(*) FILTER (WHERE (metrics->>''k31'')::float8 >= 8) AS high ' ||
		'FROM facts WHERE member IN (SELECT member FROM members WHERE grp = 1) GROUP BY kind' AS q, 'facts_derived (_scope)' AS ix \gset
\else
	SELECT 'SELECT kind, count(*), sum(amount) FROM facts WHERE member IN (SELECT member FROM ' || :'pairs' || ' WHERE grp = 1) GROUP BY kind' AS q,
		'facts_derived' AS ix \gset
\endif
SET sift.enable_agg = off;
SET sift.enable_scan = off;
CREATE TEMP TABLE pg_answer AS :q;
RESET sift.enable_agg;
RESET sift.enable_scan;
SET maintenance_work_mem = :'mwm';
SQL
			for run in $runs; do
				printf '\\set run %s\n' "$run"
				cat <<'SQL'
SELECT pg_stat_force_next_flush();
SELECT base_blocks() AS blks \gset
SET sift.test_par_workers = 0;
SELECT :'run' = 'parallel' AS par \gset
\if :par
	SET max_parallel_maintenance_workers = 2;
	SET client_min_messages = debug1;
	SET log_temp_files = 0;
	SET temp_file_limit = :'tfl';
\endif
\if :preagg
	CREATE INDEX facts_derived ON facts USING sift_preagg (kind) INCLUDE (amount) WITH (base = 'facts_base', granularity = 'granule');
\elif :maps
	CREATE INDEX facts_derived ON facts USING sift_scope (member, day)
	WITH (base = 'facts_base', pairs = 'members(member, grp)', dims = 'kind', measures = 'amount, metrics.*: [6, 8]');
\else
	CREATE INDEX facts_derived ON facts USING sift_scope (member, day)
	WITH (base = 'facts_base', pairs = :'pairs_ref', dims = 'kind', measures = 'amount');
\endif
RESET temp_file_limit;
RESET log_temp_files;
RESET client_min_messages;
RESET max_parallel_maintenance_workers;
SELECT 'workers|' || :'run' || '|' || current_setting('sift.test_par_workers');
SELECT pg_stat_force_next_flush();
SELECT 'blks|' || :'run' || '|' || base_blocks() - :blks;
\if :par
	SELECT 'parity|' || uses_index(:'q', :'ix') || '|' ||
		CASE WHEN to_regclass('serial_answer') IS NULL THEN 'none' ELSE same_rows(:'q', 'serial_answer')::text END || '|' || same_rows(:'q', 'pg_answer');
	SELECT 'clean|' || NOT EXISTS (SELECT FROM sift.check('facts_derived'));
\else
	SELECT 'serial|' || uses_index(:'q', :'ix');
	SET sift.enable_agg = on;
	SET sift.enable_scan = on;
	CREATE TEMP TABLE serial_answer AS :q;
	RESET sift.enable_agg;
	RESET sift.enable_scan;
	DROP INDEX facts_derived;
\endif
SQL
			done
			echo 'DROP TABLE IF EXISTS facts, serial_answer, pg_answer;'
		} | sql spans 2>&1
	); then
		diag "$out"
		bail "build $kind with $rows rows, $mwm of maintenance_work_mem"
	fi
	PARTS=$(sed -n 's/^parts|//p' <<<"$out")
	DV=$(sed -n 's/^dv|//p' <<<"$out")
	WORKERS=$(sed -n 's/^workers|parallel|//p' <<<"$out")
	PARITY=$(sed -n 's/^parity|//p' <<<"$out")
	CLEAN=$(sed -n 's/^clean|//p' <<<"$out")
	SERIAL=$(sed -n 's/^serial|//p' <<<"$out")
	SER_BLKS=$(sed -n 's/^blks|serial|//p' <<<"$out")
	PAR_BLKS=$(sed -n 's/^blks|parallel|//p' <<<"$out")
	lines=$(sed -n "s/.*sift $kind build: participant granules = \([0-9]*\), directory loads = \([0-9]*\), peak bytes = \([0-9]*\), budget = \([0-9]*\)/\1 \2 \3 \4/p" <<<"$out")
	COUNTS=$(awk 'NF {print $1}' <<<"$lines" | sort -rn | xargs)
	read -r SPLITS SUM MAX LOADS OVER BUDGETS < <(awk 'NF {c++; n += $1; m = $1 > m ? $1 : m; l = $2 > l ? $2 : l; o += $3 > $4; b += $4}
		END {print c+0, n+0, m+0, l+0, o+0, b+0}' <<<"$lines")
	PEAKS=$(awk 'NF {printf "%s%.2f/%.2f", s, $3 / 1048576, $4 / 1048576; s = " "}' <<<"$lines")
	TEMP=$(tail -n "+$((first + 1))" "$log" | awk '/temporary file: path/ {n += $NF} END {print n + 0}')
	NPARTS=$(awk -F, '{print NF}' <<<"$PARTS")
	MWM_BYTES=$((${mwm%MB} * 1048576))
	diag "$kind rows=$rows mwm=$mwm parts=$PARTS${DV:+ dv=$DV} workers_launched=$WORKERS participant_granules=$(awk '{print $1}' <<<"$lines" | xargs)" \
		"max_participant_granules=$MAX directory_loads=$(awk '{print $2}' <<<"$lines" | xargs) MB_peak/budget=[$PEAKS]" \
		"temp_bytes=$TEMP base_blocks serial=$SER_BLKS parallel=$PAR_BLKS parity=$PARITY"
}

distributed() {
	local what=$1 total=$2 workers=$3
	local budget=$MWM_BYTES
	if [[ $what == preagg* ]]; then
		local participants=$((workers + 1)) share=$((MWM_BYTES / (workers + 1)))
		budget=$((participants * (share > 1048576 ? share : 1048576)))
		check "$what uses the maintenance budget share with a 1 MB floor" test "$BUDGETS" = "$budget"
	fi
	check "$what uses the derived index and equals PostgreSQL and a serial build" test "$PARITY" = 'true|true|true' -a "$SERIAL" = true
	check "$what launches $workers workers and summarizes $total granules once" \
		test "$WORKERS" = "$workers" -a "$SPLITS" = "$((workers + 1))" -a "$SUM" = "$total" -a "$MAX" -le "$(((total + workers) / (workers + 1) + 1))"
	check "$what loads the directory of each part once per participant" test "$LOADS" -le "$NPARTS"
	check "$what holds each participant within its share of maintenance_work_mem" test "$OVER" = 0 -a "$BUDGETS" -le "$budget"
}

# Parallel reads no more of the base per participant than the serial build and decodes half its granules on the critical path, with no temporary file
not_slower() {
	local what=$1 total=$2
	check "$what writes no temporary file" test "$TEMP" = 0
	check "$what reads the base and decodes granules faster than the serial build per participant" \
		test "$((PAR_BLKS / SPLITS))" -le "$SER_BLKS" -a "$((2 * MAX))" -le "$((total + 2))"
}

for rows in 4096 8192; do
	build scope "$rows" 4MB 'serial parallel'
	check "scope $rows has $((rows / 64)) source granules" test "$PARTS" = "$((rows / 64))"
	distributed "scope $rows" "$((rows / 64))" 2
	not_slower "scope $rows" "$((rows / 64))"
done

for mwm in 1MB 2MB 4MB; do
	build scope 16384 "$mwm" 'serial parallel'
	workers=$((${mwm%MB} == 1 ? 0 : ${mwm%MB} == 2 ? 1 : 2))
	check "scope 16384 with $mwm launches $workers workers" test "$WORKERS" = "$workers"
	if ((workers > 0)); then
		distributed "scope 16384 with $mwm" 256 "$workers"
	fi
done

build scope 4096 4MB parallel '' 1kB
check "scope 4096 builds in parallel under temp_file_limit = 1kB" test "$WORKERS" = 2 -a "$TEMP" = 0 -a "$PARITY" = 'true|none|true'

build scope 4096 4MB parallel ',scope_pool_inline=4096'
spill_small=$TEMP
check "scope 4096 spills past a 4 kB handoff and still equals PostgreSQL" test "$WORKERS" = 2 -a "$TEMP" -gt 0 -a "$PARITY" = 'true|none|true'
build scope 8192 4MB parallel ',scope_pool_inline=4096'
check "scope temporary bytes past the handoff grow at most 2.2x plus 8192 bytes" \
	test "$TEMP" -gt 0 -a "$((10 * TEMP))" -le "$((22 * spill_small + 81920))" -a "$PARITY" = 'true|none|true'

build maps 4096 4MB parallel ',scope_pool_inline=4096'
check "scope of 40 map keys spills its map discovery past a 4 kB handoff, checks clean and still equals PostgreSQL" \
	test "$WORKERS" = 2 -a "$TEMP" -gt 0 -a "$PARITY" = 'true|none|true' -a "$CLEAN" = true

build keys 4096 4MB parallel ',scope_pool_inline=393216'
check "scope of 64 keys first spills past a 128 kB handoff slot while it writes its keys, checks clean and still equals PostgreSQL" \
	test "$WORKERS" = 2 -a "$TEMP" -gt 0 -a "$PARITY" = 'true|none|true' -a "$CLEAN" = true

build preagg 8192 2MB 'serial parallel'
check "preagg 8192 has two parts of 112 and 16 granules" test "$PARTS" = '112,16'
distributed "preagg 8192" 128 2
not_slower "preagg 8192" 128

build preagg 4096 1MB 'serial parallel'
distributed "preagg 4096 with 1MB" 64 2

DAYS=3 build preagg 8192 4MB 'serial parallel'
check "preagg 8192 over three days has parts of 112, 8 and 8 granules" test "$PARTS" = '112,8,8'
distributed "preagg 8192 over skewed parts" 128 2

# A part with a deletion vector cannot split and goes whole to the least loaded participant, largest first: with parts of 112, 8 and 8
# granules, P = 3 participants and cap = 64, a deletion vector in the 112 part gives one participant all of it and the others an 8 part each
# (bound max(112, cap)); one in an 8 part leaves every participant within cap
for case in '0 112 112_8_8' '2 8 64'; do
	read -r day dv want <<<"$case"
	DAYS=3 DV_DAY=$day build preagg 8192 4MB 'serial parallel'
	check "preagg over parts 112,8,8 has a deletion vector in its $dv part" test "$PARTS" = '112,8,8' -a "$DV" = "$dv"
	check "preagg with a deletion vector in its $dv part uses the derived index and equals PostgreSQL and a serial build" \
		test "$PARITY" = 'true|true|true' -a "$SERIAL" = true
	check "preagg with a deletion vector in its $dv part summarizes 128 granules once over 3 participants" test "$WORKERS" = 2 -a "$SPLITS" = 3 -a "$SUM" = 128
	if [[ $want == *_* ]]; then
		check "preagg with a deletion vector in its $dv part keeps that part whole: participants hold ${want//_/, } granules" \
			test "$COUNTS" = "${want//_/ }"
	else
		check "preagg with a deletion vector in its $dv part holds every participant within $want granules" test "$MAX" -le "$want"
	fi
done

gate=6200
sql spans <<'SQL' >/dev/null || bail "create the canceled scope fixture"
SET sift.test_limits = 'f2_granule_rows=64';
SET max_parallel_maintenance_workers = 0;
CREATE TABLE facts (id int, member int, day date, kind int, amount int) WITH (parallel_workers = 2);
INSERT INTO facts SELECT i, i % 64, date '2025-01-01', i % 5, i % 97 FROM generate_series(1, 4096) i;
VACUUM (FREEZE, ANALYZE) facts;
CREATE INDEX facts_base ON facts USING sift_col (day, id, member, kind, amount)
WITH (key_order = 'day, id', time_slice = '1 day', preagg = 'off', track_changes = 'ctid');
SQL
tap_tx_hold spans lookup_gate "SELECT pg_advisory_lock($((gate + $(phase SIFT_F2_GATE_SCOPE_LOOKUP))))"
sess_open spans admit
sess_say admit "\\set ON_ERROR_STOP off"
sess_say admit "SET application_name = 'admit_build'; SET maintenance_work_mem = '4MB'; SET max_parallel_maintenance_workers = 2;" \
	"SET sift.test_limits = 'f2_granule_rows=64,scope_build_mem_min=786432'; SELECT sift._test_mem_highwater(true) \\g /dev/null"
sess_say admit "BEGIN; SET LOCAL sift.test_phase_gate = $gate; SAVEPOINT build;" \
	"CREATE INDEX facts_derived ON facts USING sift_scope (member, day) WITH (base = 'facts_base', pairs = 'members(member, grp)', dims = 'kind', measures = 'amount');"
sess_say admit "\\echo state|:SQLSTATE"
sess_say admit "ROLLBACK TO build; SELECT 'admitted|' || sift._test_mem_admitted() || '|' ||" \
	"(SELECT max(peak) >= 65536 FROM sift._test_mem_highwater() WHERE scope = 'scope_par_build'); COMMIT; DROP TABLE facts;"
leader="FROM pg_stat_activity JOIN pg_locks USING (pid) WHERE application_name = 'admit_build' AND backend_type = 'client backend'
 AND locktype = 'advisory' AND objid = $((gate + $(phase SIFT_F2_GATE_SCOPE_LOOKUP))) AND NOT granted"
wait_for '[[ $(sql spans "SELECT count(*) $leader") == 1 ]]' 60 || bail "the scope build leader did not reach the lookup gate"
sql spans "SELECT pg_cancel_backend(pid) $leader" >/dev/null
sess_close admit
tap_tx_release lookup_gate
out=$(sed -n 's/^\(state\|admitted\)|//p' "$(dir spans)/admit.out")
check "a scope build canceled under a savepoint returns its server memory admission" test "$out" = $'57014\n0|true'

out=$(sql spans <<'SQL' 2>&1
SET sift.test_limits = 'f2_granule_rows=64';
SET maintenance_work_mem = '4MB';
SET max_parallel_maintenance_workers = 0;
CREATE TABLE facts (id int, member int, day date, kind int, amount int) WITH (parallel_workers = 2);
INSERT INTO facts SELECT i, i % 64, date '2025-01-01' + (i > 7168)::int, i % 5, CASE WHEN i % 11 <> 0 THEN i % 97 - 48 END
FROM generate_series(1, 8192) i;
VACUUM (FREEZE, ANALYZE) facts;
CREATE INDEX facts_base ON facts USING sift_col (day, id, member, kind, amount)
WITH (key_order = 'day, id', time_slice = '1 day', preagg = 'off', track_changes = 'ctid');
SET max_parallel_maintenance_workers = 2;
SET max_parallel_workers = 1;
SET sift.test_par_workers = 0;
SELECT sift.stats_reset() \g /dev/null
CREATE INDEX facts_preagg ON facts USING sift_preagg (kind) INCLUDE (amount) WITH (base = 'facts_base', granularity = 'granule');
SELECT 'limited|' || current_setting('sift.test_par_workers') || '|' || value || '|' ||
	uses_index('SELECT kind, count(*), sum(amount) FROM facts GROUP BY kind', 'facts_preagg')
FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned';
DROP TABLE facts;
SQL
)
check "preagg covers every granule when only one worker launches" test "$(sed -n 's/^limited|//p' <<<"$out")" = '1|8192|true'
finish
