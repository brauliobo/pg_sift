#!/usr/bin/env bash
. "$SIFT_REPO/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then
	echo '1..0 # SKIP requires Format 2 and testing functions'
	exit 0
fi

done_testing
node_init daily 0 "autovacuum = off
sift.async_maintenance = off
sift.agg_force = on
jit = off
max_worker_processes = 8
max_parallel_workers = 4
max_parallel_workers_per_gather = 0
max_parallel_maintenance_workers = 2
maintenance_work_mem = '8MB'
work_mem = '4MB'"
node_start daily || bail "start preaggregate server"
sql daily 'CREATE EXTENSION pg_sift_test CASCADE' || bail "install testing functions"
helpers=$SIFT_REPO/test/common/sql/col/f2

for minor in 0 1; do
	out=$(sql daily <<SQL 2>&1
SET sift.format_version = '2.$minor';
CREATE TABLE source_rows (id int);
CREATE INDEX source_col ON source_rows USING sift_col (id);
CREATE FUNCTION pg_temp.pages(regclass, bigint, bigint, OUT parts int, OUT windows int, OUT depth int)
RETURNS record AS '\$libdir/pg_sift', 'sift_test_source_pages' LANGUAGE C;
CREATE TEMP TABLE generations AS SELECT i, sift._test_f2_add_part('source_col', 1, NULL, 96, i * 128, i * 128 + 1) AS gen
FROM generate_series(0, 47) i;
SELECT sift._test_f2_drop_part('source_col', 1, NULL, gen) FROM generations WHERE i IN (1, 40) \g /dev/null
SELECT sift._test_f2_delete('source_col', 1, NULL, 35 * 128 + 1, 0, 64) \g /dev/null
SELECT parts = 46, windows >= 3, (depth > 0) = ($minor = 1),
	(SELECT count(*) = 1 FROM sift._test_f2_parts('source_col', 1, NULL) WHERE has_dv AND ndead = 64)
FROM pg_temp.pages('source_col', 1, NULL);
DROP TABLE source_rows;
SQL
	) || { diag "$out"; bail "page the manifest"; }
	check "Format 2.$minor windows match the complete live list after drops and an update" test "$out" = 't|t|t|t'
done

declare -a baseline
for days in 16 64 256; do
	for workers in 0 2 1; do
		planned=$((workers ? 2 : 0))
		out=$(sql daily <<SQL 2>&1
\i $helpers/derived.sql
SET sift.format_version = '2.$((workers == 0 ? 0 : 1))';
\set days $days
\i $helpers/derived_daily.sql
\set planned $planned
\set available $workers
SET client_min_messages = debug1;
SET temp_file_limit = 0;
\i $helpers/derived_daily_build.sql
DROP TABLE daily;
SQL
		) || { diag "$out"; bail "daily build"; }
		schedule=$(sed -n 's/^.*sift preagg schedule: //p' <<<"$out")
		loads=$(sed -n 's/^.*participant granules = \([0-9]*\),.*/\1/p' <<<"$out")
		source=$(sed -n 's/^.*sift preagg source: //p' <<<"$out")
		scratch=${source##*scratch=}
		windows=${source%% *}
		windows=${windows#*=}
		descriptors=${source% scratch=*}
		descriptors=${descriptors##*=}
		io=$(sed -n 's/^.*sift preagg io: //p' <<<"$out")
		diag "$schedule $source loads=$(xargs <<<"$loads") $io"
		check "$days parts with $workers workers avoid temporary blocks" test "${io#* temp_in=}" = "0 temp_out=0"
		check "$days parts with $workers workers stay within the source window" test "$windows" -ge "$((days / 8))" -a \
			"$windows" -le "$((2 * days))" -a "$descriptors" -gt 0 -a "$descriptors" -le 16 -a "$scratch" -gt 0 -a "$scratch" -le 131072
		if ((days == 16)); then
			baseline[workers]=$scratch
		else
			check "$days parts with $workers workers bound scheduling growth" test "$((4 * scratch))" -le "$((5 * baseline[workers]))"
		fi
		check "$days parts with $workers workers use two clean granules each" grep -qx 'daily source|t' <<<"$out"
		check "$days parts with $workers workers return the stored native groups" grep -qx 'daily output|t|t|t|t' <<<"$out"
		check "$days parts with $workers workers publish one output per day without temp" \
			grep -qx "daily build|$workers|$workers|$days|0" <<<"$out"
		g=$((2 * days))
		check "$days parts with $workers workers use one unsorted schedule" test "$(wc -l <<<"$schedule")" = 1 -a \
			"${schedule% dsm=*}" = "planned=$planned launched=$workers parts=$days visits=$g claims=$g reads=$g records=$days"
		dsm=${schedule##*dsm=}
		check "$days parts with $workers workers fit the claim window" test "${dsm% *}" -le 524288 -a "${dsm##* }" = sorted=0
		check "$days parts with $workers workers distribute the granules exactly once" \
			awk -v g="$g" -v n="$((workers + 1))" '{sum+=$1; if ($1>g/n+2) bad=1} END {exit !(NR==n && sum==g && !bad)}' <<<"$loads"
	done
done

out=$(sql daily <<SQL 2>&1
\i $helpers/derived.sql
\set days 320
\i $helpers/derived_daily.sql
\set planned 2
\set available 2
\i $helpers/derived_daily_build.sql
SQL
) || { diag "$out"; bail "spill ordered records"; }
spill=$(awk -F'|' '/^daily build\|2\|2\|320\|/ {print $5}' <<<"$out")
diag "320 records spilled $spill bytes"
check "the ordered ledger writes at most one stream of records" test "$spill" -gt 0 -a "$spill" -le "$((320 * 384))"
check "spilled records serve the native groups" grep -qx 'daily output|t|t|t|t' <<<"$out"

out=$(sql daily <<SQL 2>&1
SET client_min_messages = debug1;
CREATE INDEX daily_async ON daily USING sift_preagg (vendor_id)
	WITH (granularity = 'granule', measures = 'count(*), sum(amount)', populate = 'async', refresh = 'manual');
SELECT busy FROM sift.maintain('daily_async');
SELECT 'async', count(*) = 320, NOT EXISTS (SELECT FROM sift.check('daily_async')) FROM sift.parts('daily_async');
SELECT 'dispatch', backend_visits > 0 FROM sift._test_phases()
WHERE phase_id = 'col.derived.schedule' AND unit = 'count' AND resource_id = 'dispatch.visits';
DROP INDEX daily_async;
SQL
) || { diag "$out"; bail "populate asynchronously"; }
check "manual population uses the same ordered windows" grep -q 'sift preagg schedule: .*parts=320 visits=640 claims=640 reads=640 records=320' <<<"$out"
check "manual population dispatches the scheduled parts" grep -qx 'dispatch|t' <<<"$out"
check "manual population leaves a complete ledger" grep -qx 'async|t|t' <<<"$out"

gate=$((7200 + $(phase SIFT_F2_GATE_BUILD_SCAN)))
ddl="CREATE INDEX daily_pa ON daily USING sift_preagg (vendor_id) WITH (granularity = 'granule', measures = 'count(*), sum(amount)');"
canceled=$(sql daily <<SQL
BEGIN;
SET LOCAL sift.test_dsm_fail = 'parallel_attach';
SAVEPOINT attach;
\set ON_ERROR_STOP off
$ddl
\echo :SQLSTATE
\set ON_ERROR_STOP on
ROLLBACK TO attach;
SELECT current_setting('sift.test_par_workers')::int = 2, to_regclass('daily_pa') IS NULL, sift._test_mem_admitted();
COMMIT;
SQL
) || bail "cancel during worker startup"
check "cancel while workers attach releases the schedule" test "$canceled" = $'57014\nt|t|0'

progress="FROM pg_stat_progress_create_index JOIN pg_stat_activity USING (pid) JOIN pg_locks USING (pid)
	WHERE application_name = 'daily_build' AND locktype = 'advisory' AND NOT granted"
for cancel in scan publish; do
	tap_tx_hold daily scan "SELECT pg_advisory_lock($gate)"
	tap_tx_hold daily publish 'SELECT pg_advisory_lock(20983, 8)'
	sess_open daily "build_$cancel"
	sess_say "build_$cancel" "SET application_name = 'daily_build'; SET sift.test_limits = 'f2_granule_rows=64'; BEGIN; SAVEPOINT before_build;"
	sess_say "build_$cancel" "SET LOCAL sift.test_phase_gate = 7200; SET LOCAL sift.test_build_gate = on;"
	sess_say "build_$cancel" "$ddl"
	sess_say "build_$cancel" '\echo state|:SQLSTATE'
	sess_say "build_$cancel" "ROLLBACK TO before_build; SELECT 'rollback', to_regclass('daily_pa') IS NULL, sift._test_mem_admitted(); COMMIT;"
	for stage in scan publish; do
		if [[ $stage == scan ]]; then key=$gate; parts=16; else key=8; parts=320; fi
		wait_for '[[ $(sql daily "SELECT count(*) $progress AND objid = $key") == 1 ]]' 60 || bail "reach $stage"
		check "$stage before $cancel reports completed rows and parts" test \
			"$(sql daily "SELECT tuples_done, tuples_total, partitions_done, partitions_total $progress")" = "$((128 * parts))|40960|$parts|320"
		if [[ $stage == "$cancel" ]]; then
			sql daily "SELECT pg_cancel_backend(pid) $progress" >/dev/null
			sess_close "build_$cancel"
			break
		fi
		tap_tx_release "$stage"
	done
	tap_tx_release "$cancel"
	if [[ $cancel == scan ]]; then tap_tx_release publish; fi
	check "cancel at $cancel rolls back and releases reservations" test \
		"$(grep -E '^(state|rollback)\|' "$(dir daily)/build_$cancel.out")" = $'state|57014\nrollback|t|0'
done
check "the same source and index can be reused after rollback" test "$(sql daily "$ddl" "SELECT NOT EXISTS (SELECT FROM sift.check('daily_pa'))")" = t
finish
