#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"
if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then echo '1..0 # SKIP requires Format 2 testing'; exit 0; fi

plan 44
node_init ru 0 "autovacuum = off
sift.async_maintenance = off
min_parallel_table_scan_size = 0
max_parallel_workers = 2
max_parallel_maintenance_workers = 4"
node_start ru || bail "start failed"
D=$(dir ru)
sql ru "CREATE EXTENSION pg_sift_test CASCADE" "CREATE ROLE denied" "CREATE DATABASE other" \
	"CREATE TABLE facts AS SELECT i id, i%64 score FROM generate_series(1,16384) i" "ANALYZE facts" || bail "setup failed"
query="FROM sift.resource_usage() WHERE source = 'live' AND resource_id = 'rows.done'"
agg="$query AND scope = 'aggregate'"
check "another database has its own reader" sql ru "\\c other" "CREATE EXTENSION pg_sift VERSION '5.1'" "ALTER EXTENSION pg_sift UPDATE TO '6.0'"
catalog="SELECT proname, pg_get_function_result(oid), proacl, proconfig, provolatile, proparallel, prosecdef
	FROM pg_proc WHERE pronamespace='sift'::regnamespace AND proname IN ('resource_usage','resource_bounds') ORDER BY 1"
fresh_catalog=$(sql ru "$catalog") || bail "fresh catalog failed"
upgraded_catalog=$(sql ru '\c other' "$catalog") || bail "upgraded catalog failed"
check "upgrade and fresh install have the same signatures and permissions" test -n "$fresh_catalog" -a "$fresh_catalog" = "$upgraded_catalog"
bounds="SELECT * FROM sift.resource_bounds() ORDER BY 5,6"
fresh=$(sql ru "$bounds") || bail "fresh bounds failed"
updated=$(sql ru '\c other' "$bounds") || bail "upgraded bounds failed"
check "both expose the same declarations" test -n "$fresh" -a "$fresh" = "$updated"
sql ru "CREATE DATABASE restored" || bail "restore target failed"
pg_dump -Fc -h "$(node_sock ru)" -p "$(port ru)" -U postgres -d other -f "$D/upgrade.dump" || bail "dump failed"
pg_restore -e -h "$(node_sock ru)" -p "$(port ru)" -U postgres -d restored "$D/upgrade.dump" || bail "restore failed"
check "upgrade dump restores the catalog in a new session" test "$fresh_catalog" = "$(sql ru '\c restored' "$catalog")"
check "default limits remain discoverable" test "$(sql ru "SELECT limit_ids,limit_defaults FROM sift.resource_bounds() WHERE resource_id='frontier.tokens'")" = '{topn_frontier}|{64}'
limits=$(sql ru "SELECT string_agg(id||'='||dflt, ',' ORDER BY id) FROM sift._test_limits() WHERE id LIKE 'progress_%'")
check "fixed reporting capacities and checkpoint interval" test "$limits" = \
	'progress_attempts=3,progress_cells=5,progress_depth=8,progress_history=31,progress_pages=64,progress_participants=5,progress_slots=256,progress_summary=65536,progress_total=528384'
unavailable=$(sql ru "LOAD 'pg_sift'" "SET sift.test_dsm_fail='sift_progress_3'" "SET max_parallel_maintenance_workers=0" \
	"CREATE INDEX unreported ON facts USING sift_col(id)" \
	"SELECT source,measurement_state,done,generation IS NULL FROM sift.resource_usage()
		WHERE source='registry' OR (scope='aggregate' AND resource_id='rows.done') ORDER BY source" \
	"DROP INDEX unreported") || bail "could not build without DSM"
check "DSM shortage keeps local progress with no invented generation" test "$unavailable" = $'last|incomplete|16384|t\nregistry|unavailable||t'
check "frame setup distinguishes missing relations from invalid counts" sql ru <<'SQL'
DO $$
BEGIN
	BEGIN
		PERFORM sift._test_progress_frames(0::regclass, 1);
		RAISE EXCEPTION 'accepted a missing relation';
	EXCEPTION WHEN undefined_table THEN NULL;
	END;
	BEGIN
		PERFORM sift._test_progress_frames('facts', -1);
		RAISE EXCEPTION 'accepted an invalid count';
	EXCEPTION WHEN invalid_parameter_value THEN NULL;
	END;
END $$;
SQL
nested=$(sql ru <<'SQL'
SET sift.test_limits = 'progress_slots=2';
SELECT sift._test_progress_frames('facts',2);
WITH u AS MATERIALIZED (SELECT * FROM sift.resource_usage() WHERE source='last' AND scope='aggregate')
SELECT count(*),max(done),sum(reserved),min(concurrent_peak),max(effective_bound),count(*) FILTER (WHERE status='exceeded')
FROM u WHERE (resource_id='rows.done' AND parent_generation IS NULL)
	OR (resource_id='grant.bytes' AND parent_generation=(SELECT generation FROM u WHERE resource_id='rows.done'));
SELECT sift._test_progress_frames('facts',32);
SELECT count(*),bool_and(reason='truncated') FROM sift.resource_usage()
	WHERE source='last' AND scope='aggregate' AND resource_id='grant.bytes';
SQL
) || bail "nested reports failed"
check "stale handle rejected and two nested releases preserve outer progress" test "$(head -2 <<<"$nested")" = $'t\n3|16|0|8192|8192|1'
check "history truncation is explicit" test "$(tail -2 <<<"$nested")" = $'t\n30|t'
hold() { tap_tx_hold ru "g$1" "SELECT pg_advisory_lock(20983,$1)"; }
parked() { [[ $(sql ru "SELECT count(*) FROM pg_locks WHERE locktype='advisory' AND classid=20983 AND objid=$1 AND NOT granted") == "$2" ]]; }
gate() { wait_for "parked $1 $2" 20 || bail "gate $1: $(tail -8 "$D/build.out")"; }
setup="LOAD 'pg_sift'; SET sift.test_progress_gate = 10; SET sift.test_limits = 'f2_granule_rows=64,progress_slots=2';"
build="CREATE INDEX f_idx ON facts USING sift_col(id,score) WITH (key_order='id');"
for planned in 0 2 4; do
	workers=$((planned > 2 ? 2 : planned))
	sql ru "ALTER TABLE facts SET (parallel_workers=$planned)"
	for key in 30 31 32; do hold "$key"; done
	sess_open ru build
	sess_say build "\set ON_ERROR_STOP on"
	sess_say build "$setup SET max_parallel_maintenance_workers=$planned; $build"
	gate 30 1
	row=$(sql ru "SELECT generation,update_seq,done $agg AND status='waiting' AND goal IS NULL AND wait_event='AdvisoryLock'")
	IFS='|' read -r gen seq done <<<"$row"
	check "$planned setup has a generation and measured zero" test -n "$gen" -a "$done" = 0
	if ((planned == 0)); then
		check "denied role sees no operations" test "$(sql ru 'SET ROLE denied' "SELECT count(*) $query")" = 0
		sql ru "GRANT SELECT ON facts TO denied"
		check "relation access alone hides another role's counters" test "$(sql ru 'SET ROLE denied' "SELECT count(*) $query")" = 0
		sql ru "GRANT pg_read_all_stats TO denied"
		check "stats reader with access sees the same generation" test "$(sql ru 'SET ROLE denied' "SELECT generation $agg")" = "$gen"
		sql ru "REVOKE SELECT ON facts FROM denied"
		check "stats reader loses visibility on revoke" test "$(sql ru 'SET ROLE denied' "SELECT count(*) $query")" = 0
		check "other database sees no operations" test "$(sql ru '\c other' "SELECT count(*) $query")" = 0
	fi
	tap_tx_release g30
	gate 31 "$((workers+1))"
	mid="SELECT generation,update_seq,done,planned,launched,attached $agg
		AND measurement_state = CASE WHEN launched=0 THEN 'measured' ELSE 'incomplete' END
		AND (launched=0 OR reason='partial checkpoint')"
	snap=$(sql ru "$mid")
	check "$planned stable snapshot while held" test "$snap" = "$(sql ru "$mid")"
	IFS='|' read -r next advanced total topology <<<"$snap"
	diag "$planned mid=$snap"
	check "$planned one bounded claim from each actual participant" test "$next" = "$gen" -a "$advanced" -gt "$seq" -a "$total" = "$((64*(workers+1)))" -a "$topology" = "$planned|$workers|$workers"
	tap_tx_release g31
	gate 32 1
	final=$(sql ru "SELECT generation,done,finished,measurement_state,update_seq > $advanced $agg")
	check "$planned all workers flushed before the final barrier" test "$final" = "$gen|16384|$workers|measured|t"
	check "$planned aggregate agrees with participant counters" test "$(sql ru "SELECT sum(total) $query AND scope='participant'")" = 16384
	tap_tx_release g32
	sess_say build "WITH u AS MATERIALIZED (SELECT * FROM sift.resource_usage() WHERE source='last' AND scope='aggregate')
		SELECT generation,done,status FROM u WHERE resource_id='rows.done'
		AND generation IN (SELECT generation FROM u WHERE phase_id='publish' AND status='complete' AND resource_id='coverage');"
	sess_close build
	check "$planned same generation survives completion" grep -qx "$gen|16384|complete" "$D/build.out"
	check "$planned no stale live rows" test "$(sql ru "SELECT count(*) $query")" = 0
	sql ru "DROP INDEX f_idx"
done
hold 30
for i in 1 2 3; do
	sql ru "CREATE TABLE part$i AS SELECT * FROM facts LIMIT 128"
	sess_open ru "job$i"
	sess_say "job$i" "$setup CREATE INDEX ON part$i USING sift_col(id); SELECT 'done';"
	gate 30 "$i"
done
check "third claim marks saturation and leaves the first two intact" test "$(sql ru "SELECT count(*) $agg" "SELECT status FROM sift.resource_usage() WHERE source='registry'")" = $'2\nsaturated'
sql ru "SELECT pg_cancel_backend(leader_pid) $agg AND rel_oid='part1'::regclass" >/dev/null
gate 30 2
tap_tx_release g30
for i in 1 2 3; do sess_close "job$i"; done
check "cancellation and saturated completion both retire" test "$(sql ru "SELECT count(*) $query")" = 0
check "reporting capacity never rejects the third job" grep -qx done "$D/job3.out"
sql ru "SET max_parallel_maintenance_workers=0" "SET sift.test_limits='f2_granule_rows=512'" "$build" || bail "top-n setup"
result=$(sql ru <<'SQL'
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET sift.agg_force = on;
SET enable_seqscan = off;
SET enable_sort = off;
SET enable_indexscan = off;
SET enable_bitmapscan = off;
SET enable_indexonlyscan = off;

DO $$
DECLARE
	p jsonb;
	node jsonb;
	saved record;
	token jsonb;
	matches int;
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, VERBOSE, COSTS OFF, TIMING OFF, SUMMARY OFF, FORMAT JSON)
		SELECT id,score FROM facts ORDER BY score DESC,id LIMIT 5' INTO p;
	node := jsonb_path_query_first(p, 'strict $.** ? (@."Custom Plan Provider" == "Sift Top-N")');
	SELECT count(*) INTO matches FROM sift.resource_usage() u
		JOIN jsonb_array_elements(node->'Sift Resources') e ON e->>'Resource ID'=u.resource_id
		WHERE source='last' AND scope='aggregate' AND e @> jsonb_build_object('Generation', generation,
			'Update Sequence', update_seq, 'Unit', unit, 'Measurement State', measurement_state, 'Bound State', bound_state)
			AND (e->>'Total')::numeric IS NOT DISTINCT FROM total
			AND (e->>'Remaining')::numeric IS NOT DISTINCT FROM remaining;
	IF matches <> 26 THEN RAISE EXCEPTION 'expected 4 declarations and 22 observations, got %',matches; END IF;
	SELECT * INTO STRICT saved FROM sift.resource_usage() WHERE source='last' AND scope='aggregate' AND resource_id='frontier.tokens';
	SELECT entry INTO STRICT token FROM jsonb_array_elements(node->'Sift Resources') entry WHERE entry->>'Resource ID'='frontier.tokens';
	IF (saved.generation > 0 AND saved.update_seq < saved.pass_no AND saved.effective_bound = 64 AND saved.concurrent_peak BETWEEN 2 AND 64
		AND saved.current_value = 0 AND saved.concurrent_peak = (node->>'Frontier Tokens')::numeric AND saved.status='complete'
		AND token @> jsonb_build_object('Generation', saved.generation, 'Phase ID',saved.phase_id, 'Unit',saved.unit,
		'Concurrent Peak',saved.concurrent_peak,'Status',saved.status,'Schema Digest',saved.schema_digest)) IS NOT TRUE THEN
		RAISE EXCEPTION 'mismatched resources: %, %',token,saved;
	END IF;
	EXECUTE 'EXPLAIN (COSTS OFF, FORMAT JSON) SELECT id,score FROM facts ORDER BY score DESC,id LIMIT 5' INTO p;
	node := jsonb_path_query_first(p, 'strict $.** ? (@."Custom Plan Provider" == "Sift Top-N")');
	IF jsonb_array_length(node->'Sift Resources') IS DISTINCT FROM 4
		OR (node->'Sift Resources'->0) ? 'Generation' THEN RAISE EXCEPTION 'expected declarations only'; END IF;
END $$;
SELECT count(*) FROM sift.resource_usage() WHERE source='last' AND resource_id='payload.loads' AND total IS NULL;
SET ROLE denied;
SELECT count(*) FROM sift.resource_usage() WHERE source='last';
RESET ROLE;
BEGIN;
SAVEPOINT child;
SELECT id FROM facts ORDER BY score DESC,id LIMIT 5;
ROLLBACK TO child;
SELECT count(*) FROM sift.resource_usage() WHERE source='last';
COMMIT;
SQL
) || bail "top-n explain or last operation failed"
check "short query agrees with EXPLAIN, preserves unknowns and rechecks role and rollback" test "$result" = $'2\n0\n63\n127\n191\n255\n319\n0'
off=$(sql ru "LOAD 'pg_sift'" "SET sift.test_progress_off=on" "SET max_parallel_workers_per_gather=0" \
	"SELECT id FROM facts ORDER BY score DESC,id LIMIT 5" "SELECT count(*) FROM sift.resource_usage() WHERE source='last'")
check "disabled reporting leaves the ordered result intact" test "$off" = $'63\n127\n191\n255\n319\n0'
sql ru "DROP INDEX f_idx"
hold 31
sess_open ru victim
sess_say victim "$setup SET max_parallel_maintenance_workers=2; $build"
gate 31 3
cancel=$(sql ru "SELECT pg_cancel_backend(participant_pid) $query AND participant_id=1")
check "worker acknowledged before cancellation" test "$cancel" = t
tap_tx_release g31
sess_say victim "RESET sift.test_progress_gate; SET max_parallel_maintenance_workers=0; $build"
sess_say victim "SELECT done,status FROM sift.resource_usage() WHERE source='last' AND scope='aggregate' AND resource_id='rows.done';"
sess_close victim
check "same backend can report a new generation after worker cancellation" grep -qx '16384|complete' "$D/victim.out"
check "no abandoned participant" test "$(sql ru "SELECT count(*) $query")" = 0
finish
