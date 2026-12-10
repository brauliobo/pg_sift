#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP Format 2 only'; exit 0; fi

plan 36
node_init derived 0 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.async_maintenance = on
sift.max_maint_workers = 2
max_worker_processes = 8
statement_timeout = '60s'"
node_start derived || bail "node failed to start"
D=$(dir derived)
connect=(-h "$(node_sock derived)" -p "$(port derived)" -U postgres)
sql derived <<'SQL' >/dev/null || bail "fixture setup"
CREATE EXTENSION pg_sift;
CREATE TABLE org_members (member_id int, tenant_id int, PRIMARY KEY (tenant_id, member_id));
INSERT INTO org_members SELECT g, g % 4 FROM generate_series(0, 63) g;
CREATE INDEX org_members_col ON org_members USING sift_col (member_id, tenant_id) WITH (track_changes = 'ctid');
CREATE TABLE events (id int, member_id int, amount int);
INSERT INTO events SELECT g, g % 64, g % 97 FROM generate_series(1, 32000) g;
CREATE INDEX events_col ON events USING sift_col (id, member_id, amount) WITH (key_order = 'id', preagg = 'off');
CREATE TABLE orders (id int, amount int) USING sift_table;
INSERT INTO orders SELECT g, g % 97 FROM generate_series(1, 10000) g;
VACUUM (FREEZE, ANALYZE) events, orders, org_members;
SQL

out=$(sql derived <<'SQL'
SELECT pg_stat_force_next_flush(), pg_stat_clear_snapshot() \g /dev/null
SELECT pg_stat_get_numscans('events'::regclass) AS scans,
	pg_stat_get_blocks_fetched('events'::regclass) AS blocks,
	clock_timestamp() AS started \gset
CREATE INDEX events_pa ON events USING sift_preagg (member_id) INCLUDE (amount)
	WITH (populate = 'async', granularity = 'global');
SELECT (clock_timestamp() - :'started'::timestamptz) < interval '500 milliseconds';
SELECT pg_stat_force_next_flush(), pg_stat_clear_snapshot() \g /dev/null
SELECT pg_stat_get_numscans('events'::regclass) - :scans = 0,
	pg_stat_get_blocks_fetched('events'::regclass) - :blocks = 0;
SQL
) || bail "async CREATE INDEX failed"
check "async CREATE INDEX returns in under 500 ms with zero heap scans or block fetches" test "$out" = $'t\nt|t'

createdb "${connect[@]}" --template=template0 restored || bail "create restore database"
restored_sql() {
	psql -XAtq -v ON_ERROR_STOP=1 "${connect[@]}" -d restored "${@/#/--command=}"
}

rollup="SELECT member_id, count(*), sum(amount) FROM events GROUP BY member_id ORDER BY member_id"
sess_open derived writer
sess_say writer "BEGIN; INSERT INTO events SELECT g, g % 64, g % 97 FROM generate_series(32001, 36000) g; \echo staged"
writer_out="$D/writer.out"
wait_for '[[ -f "$writer_out" && $(tail -n 1 "$writer_out") == staged ]]' 60 || bail "writer did not stage inserts"
actual=$(sql derived "$rollup") || bail "mixed rollup"
oracle=$(sql derived "SET sift.enable_agg = off" "SET sift.enable_scan = off" "$rollup") || bail "native rollup"
check "async rollup matches the native snapshot with a writer in flight" test "$actual" = "$oracle"
sess_say writer "COMMIT;"
sess_close writer
sql derived "SELECT sift.promote('events_col')" >/dev/null || bail "promote live writes"

covered() {
	[[ $(sql derived "SELECT state = 'ready' AND live_rows = 36000 FROM sift.status('events_pa')") == t ]]
}
check "async maintenance covers all rows after live writes" wait_for covered 60

out=$(sql derived "SELECT format_note = 'Format 2.1' FROM sift.status('events_col')" \
	"SELECT format_minor >= 1 AND format_note = format('Format %s.%s', format_major, format_minor) FROM sift.status('events_pa')") ||
	bail "read format notes"
check "format notes report the stored minor version on base and derived indexes" test "$out" = $'t\nt'

observe_build() {
	local mode=$1 workers=$2 target=$3 statement=$4 expected=$5 out
	local phase="SELECT phase FROM pg_stat_progress_create_index WHERE relid = 'events'::regclass"
	local gate_wait="SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND classid = 20983 AND objid = 8 AND NOT granted"
	local health="SELECT NOT EXISTS (SELECT FROM sift.health('$target') WHERE severity IN ('error', 'warn'))"
	local status="SELECT state FROM sift.status('$target')"
	sess_open derived gate
	sess_say gate "SELECT pg_advisory_lock(20983, 8); SELECT 'locked';"
	wait_for "grep -qx locked '$D/gate.out'" 20 || bail "lock build gate"
	sess_open derived writer
	sess_say writer "BEGIN; LOCK TABLE events IN ROW EXCLUSIVE MODE; SELECT 'before_build';"
	wait_for "grep -qx before_build '$D/writer.out'" 20 || bail "lock before build"
	sess_open derived build
	sess_say build "\set ON_ERROR_STOP on"
	sess_say build "SET sift.test_build_gate = on; SET max_parallel_maintenance_workers = $workers;" \
		"$statement; SELECT 'stats:' || (partitions > 0 AND parts_written > 0 AND workers_launched $expected) FROM sift._test_build_stats();"
	wait_for '[[ $(sql derived "$phase") == "waiting for writers before build" ]]' 20 || bail "$mode did not wait before build"
	out=$(sql derived "SET ROLE events_observer" "$status" "$health") || bail "read health before build"
	check "$mode reports building before the first writer wait ends" test "$out" = $'building\nt'
	sess_say writer "ROLLBACK;"
	wait_for '[[ $(sql derived "$gate_wait") == 1 ]]' 20 ||
		bail "$mode did not reach the build gate"
	out=$(sql derived "SELECT phase = 'building index: writing parts',
		tuples_done = tuples_total AND tuples_done > 0, partitions_done = partitions_total AND partitions_done > 0
		FROM pg_stat_progress_create_index WHERE index_relid = '$target'::regclass") || bail "read build progress"
	check "$mode reports the write subphase and completed source rows and parts" test "$out" = 't|t|t'
	sess_say writer "BEGIN; LOCK TABLE events IN ROW EXCLUSIVE MODE; SELECT 'before_validation';"
	wait_for "grep -qx before_validation '$D/writer.out'" 20 || bail "lock before validation"
	sess_close gate
	wait_for '[[ $(sql derived "$phase") == "waiting for writers before validation" ]]' 20 || bail "$mode did not wait before validation"
	out=$(sql derived "SET ROLE events_observer" "$status" "$health" \
		"SELECT indisready AND NOT indisvalid FROM pg_index WHERE indexrelid = '$target'::regclass") || bail "read health before validation"
	check "$mode reports building while its ready index awaits validation" test "$out" = $'building\nt\nt'
	if [[ $mode == REINDEX ]]; then
		sess_open derived reader
		sess_say reader "BEGIN; LOCK TABLE events IN ACCESS SHARE MODE; SELECT 'before_swap';"
		wait_for "grep -qx before_swap '$D/reader.out'" 20 || bail "lock before swap"
	fi
	sess_say writer "ROLLBACK;"
	sess_close writer
	if [[ $mode == REINDEX ]]; then
		wait_for '[[ $(sql derived "$phase") == "waiting for readers before marking dead" ]]' 20 || bail "REINDEX did not wait after swap"
		out=$(sql derived "SET ROLE events_observer" "SELECT state FROM sift.status('events_proj_ccold')" \
			"SELECT NOT EXISTS (SELECT FROM sift.health('events_proj_ccold') WHERE severity IN ('error', 'warn'))") ||
			bail "read health after swap"
		check "REINDEX reports the old index as building until it can remove it" test "$out" = $'building\nt'
		sess_close reader
	fi
	sess_close build || bail "$mode failed"
	check "$mode records source parts, parts written and actual worker participation" grep -qx 'stats:true' "$D/build.out"
}

if [[ -n ${SIFT_TESTING:-} ]]; then
	sql derived "CREATE EXTENSION pg_sift_test" "ALTER TABLE events SET (parallel_workers = 2)" \
		"CREATE ROLE events_observer" "GRANT USAGE ON SCHEMA sift TO events_observer" \
		"GRANT SELECT ON events TO events_observer" >/dev/null || bail "configure build observer"
	observe_build CIC 0 events_proj "CREATE INDEX CONCURRENTLY events_proj ON events USING sift_proj (amount DESC NULLS LAST, id)" '= 0'
	sess_open derived writer
	sess_say writer "BEGIN; LOCK TABLE events IN ROW EXCLUSIVE MODE; SELECT 'before_interrupt';"
	wait_for "grep -qx before_interrupt '$D/writer.out'" 20 || bail "lock before interrupt"
	sess_open derived build
	sess_say build "\set ON_ERROR_STOP on"
	sess_say build "CREATE INDEX CONCURRENTLY events_proj_interrupted ON events USING sift_proj (amount DESC NULLS LAST, id);"
	interrupted="FROM pg_stat_progress_create_index WHERE index_relid = to_regclass('events_proj_interrupted') AND phase = 'waiting for writers before build'"
	wait_for '[[ $(sql derived "SELECT count(*) $interrupted") == 1 ]]' 20 || bail "wait before interrupt"
	[[ $(sql derived "SELECT pg_cancel_backend(pid) $interrupted") == t ]] || bail "interrupt build"
	sess_close build
	sess_close writer
	observe_build REINDEX 2 events_proj_ccnew "REINDEX INDEX CONCURRENTLY events_proj" '> 0'
	out=$(sql derived "SELECT state FROM sift.status('events_proj_interrupted')" \
		"SELECT check_name FROM sift.health('events_proj_interrupted') WHERE severity = 'error'") || bail "read interrupted build"
	check "an interrupted build remains invalid and is reported by health" test "$out" = $'invalid\nindex_invalid'
	sql derived "DROP INDEX events_proj, events_proj_interrupted" >/dev/null || bail "remove progress fixtures"
	out=$(sql derived "SELECT NOT EXISTS (SELECT FROM sift.status() WHERE table_name = 'events'::regclass AND state = 'building')") ||
		bail "read completed builds"
	check "completed concurrent builds leave no building row" test "$out" = t
else
	skip 11 "needs pg_sift_test"
fi

out=$(sql derived <<'SQL'
SELECT pg_stat_force_next_flush(), pg_stat_clear_snapshot() \g /dev/null
SELECT pg_stat_get_numscans('orders'::regclass) AS scans \gset
CREATE INDEX CONCURRENTLY orders_proj ON orders USING sift_proj (amount DESC NULLS LAST, id);
SELECT pg_stat_force_next_flush(), pg_stat_clear_snapshot() \g /dev/null
SELECT pg_stat_get_numscans('orders'::regclass) - :scans = 0, indisvalid AND indisready
FROM pg_index WHERE indexrelid = 'orders_proj'::regclass;
SQL
) || bail "sift_table concurrent build failed"
check "sift_table concurrent build completes validation without a table scan" test "$out" = 't|t'
out=$(sql derived <<'SQL'
SELECT pg_stat_force_next_flush(), pg_stat_clear_snapshot() \g /dev/null
SELECT pg_stat_get_numscans('orders'::regclass) AS scans \gset
CREATE INDEX CONCURRENTLY orders_control ON orders (id);
SELECT pg_stat_force_next_flush(), pg_stat_clear_snapshot() \g /dev/null
SELECT pg_stat_get_numscans('orders'::regclass) - :scans >= 2;
DROP INDEX orders_control;
SQL
) || bail "CIC scan control failed"
check "the scan counter detects a conventional concurrent index build" test "$out" = t

sql derived "CREATE INDEX events_scope ON events USING sift_scope (member_id)
	WITH (pairs = 'org_members(member_id, tenant_id)', measures = 'amount')" >/dev/null ||
	bail "scope build failed"
mkdir "$D/space" || bail "create tablespace directory"
sql derived "CREATE TABLESPACE derived_space LOCATION '$D/space'" >/dev/null || bail "tablespace setup"
base_path=$(sql derived "SELECT pg_relation_filepath('events_col')") || bail "read base path"
sql derived "ALTER INDEX events_pa SET TABLESPACE derived_space" >/dev/null || bail "move derived index"
out=$(sql derived "SELECT pg_relation_filepath('events_col') = '$base_path',
	pg_relation_filepath('events_pa') LIKE 'pg_tblspc/%', NOT EXISTS (SELECT FROM sift.check('events_pa'))")
check "tablespace move preserves the base path and the derived index contents" test "$out" = 't|t|t'

sql derived <<'SQL' >/dev/null || bail "reverse-alphabetical index setup"
CREATE TABLE event_samples (id int, amount int);
INSERT INTO event_samples SELECT g, g % 97 FROM generate_series(1, 1024) g;
CREATE INDEX z_events_col ON event_samples USING sift_col (id, amount) WITH (key_order = 'id', preagg = 'off');
CREATE INDEX a_events_proj ON event_samples USING sift_proj (amount DESC NULLS LAST, id);
SQL
check "archive dump succeeds" pg_dump "${connect[@]}" -d postgres -Fc -f "$D/derived.dump"
toc=$(pg_restore -l "$D/derived.dump") || bail "archive contents"
check "archive carries no custom event triggers" test "${toc/EVENT TRIGGER/}" = "$toc"
check "archive lists the base before its auto-bound projection" awk '
	$4 == "INDEX" && $5 == "public" && $6 == "z_events_col" { base = NR }
	$4 == "INDEX" && $5 == "public" && $6 == "a_events_proj" { projection = NR }
	END { exit !(base && projection && base < projection) }
' <<< "$toc"
check "archive restores in parallel into a fresh database" pg_restore "${connect[@]}" -d restored --exit-on-error -j 2 "$D/derived.dump"
out=$(restored_sql "SELECT NOT EXISTS (SELECT FROM sift.check('a_events_proj'))") || bail "check restored projection"
check "restored auto-bound projection passes sift.check" test "$out" = t
out=$(restored_sql "SELECT string_agg(amname, ',' ORDER BY amname)
	FROM pg_class JOIN pg_am ON pg_am.oid = relam
	WHERE relname IN ('orders_proj', 'events_pa', 'events_scope') AND relnamespace = 'public'::regnamespace")
check "restore recreates all three derived access methods" test "$out" = 'sift_preagg,sift_proj,sift_scope'
out=$(restored_sql "SELECT NOT EXISTS (
		SELECT FROM pg_event_trigger e
		WHERE e.evtname IN ('sift_projection_defs_bind', 'sift_projection_defs_drop')
			OR NOT EXISTS (
			SELECT FROM pg_depend d WHERE d.classid = 'pg_event_trigger'::regclass AND d.objid = e.oid AND d.deptype = 'e')
	),
	pg_relation_filepath('events_pa') LIKE 'pg_tblspc/%',
	NOT EXISTS (SELECT FROM unnest(ARRAY['orders_proj', 'events_pa', 'events_scope']::regclass[]) AS idx(rel)
		CROSS JOIN LATERAL sift.check(idx.rel))")
check "restored indexes pass sift.check in the restored tablespace without custom or orphaned projection event triggers" test "$out" = 't|t|t'

answers=(
	"$rollup"
	"SELECT id, amount FROM orders ORDER BY amount DESC NULLS LAST, id LIMIT 32"
	"SELECT member_id, count(*), sum(amount) FROM events
	 WHERE member_id IN (SELECT member_id FROM org_members WHERE tenant_id = 1) GROUP BY member_id ORDER BY member_id")
actual=$(restored_sql "${answers[@]}") || bail "restored queries"
oracle=$(restored_sql "SET sift.enable_agg = off" "SET sift.enable_scan = off" "${answers[@]}") || bail "native queries"
check "restored derived queries agree with native PostgreSQL" test "$actual" = "$oracle"
sql derived "ALTER INDEX orders_proj SET (populate = 'async')" \
	"ALTER INDEX events_scope SET (populate = 'async')" >/dev/null || bail "set async population"
createdb "${connect[@]}" --template=template0 restored_async || bail "create async restore database"
async_sql() {
	psql -XAtq -v ON_ERROR_STOP=1 "${connect[@]}" -d restored_async "${@/#/--command=}"
}

pg_dump "${connect[@]}" -d postgres -Fc --schema-only -f "$D/schema.dump" || bail "dump schema"
pg_restore "${connect[@]}" -d restored_async --exit-on-error --section=pre-data "$D/schema.dump" ||
	bail "restore pre-data"
for table in org_members events orders event_samples; do
	sql derived "COPY $table TO STDOUT" >"$D/$table.copy" || bail "export $table"
	async_sql "COPY $table FROM STDIN" <"$D/$table.copy" || bail "load $table"
done
async_sql "VACUUM (FREEZE, ANALYZE) org_members, events, orders" >/dev/null || bail "analyze async restore"
check "schema-only archive restores post-data in parallel after COPY" \
	pg_restore "${connect[@]}" -d restored_async --exit-on-error --section=post-data -j 2 "$D/schema.dump"

indexes="'events_pa'::regclass, 'orders_proj'::regclass, 'events_scope'::regclass"
out=$(async_sql "SELECT count(*) = 3 AND bool_and('populate=async' = ANY(reloptions))
	FROM pg_class WHERE oid IN ($indexes)") ||
	bail "read restored population options"
check "all three restored indexes preserve async population" test "$out" = t
async_ready() {
	[[ $(async_sql "SELECT count(*) = 3 AND bool_and(state = 'ready')
		FROM sift.status() WHERE relation IN ($indexes)") == t ]]
}
check "the worker populates all three restored derived indexes" wait_for async_ready 60
out=$(async_sql "SELECT NOT EXISTS (SELECT FROM sift.check())") || bail "check async restore"
check "every index in the async restore passes sift.check" test "$out" = t

scope_query="SELECT count(*), sum(e.amount) FROM events e JOIN org_members m USING (member_id) WHERE m.tenant_id = 1"
queries=("$rollup" "${answers[1]}" "$scope_query")
expected_index=(events_pa orders_proj events_scope)
settings=("SET sift.agg_force = on" "SET enable_sort = off" "SET sift.agg_force = on")
for i in "${!queries[@]}"; do
	query=${queries[i]}
	plan=$(async_sql "${settings[i]}" "EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, FORMAT JSON) $query") || bail "explain async restore"
	actual=$(async_sql "${settings[i]}" "$query") || bail "async restore query"
	oracle=$(async_sql "SET sift.enable_agg = off" "SET sift.enable_scan = off" "$query") || bail "native async restore query"
	check "${expected_index[i]} serves the restored query with exact native parity" \
		bash -c '[[ -n $1 && $1 == "$2" ]] && grep -Eq "\"(Derived Index|Index Name|Index)\": \"$3\"" <<< "$4"' \
		_ "$actual" "$oracle" "${expected_index[i]}" "$plan"
done
health="SELECT NOT EXISTS (SELECT FROM sift.health('events_scope') WHERE check_name = 'derived_lag')"
race derived "REINDEX INDEX org_members_col" "$health" ROLLBACK
check "sift.health skips a scope whose journal index is locked" \
	bash -c '[[ $1 == 0 ]] && grep -qx t "$2"' _ "$RACE_WAITED" "$D/rb.out"

race derived "LOCK TABLE org_members IN ACCESS EXCLUSIVE MODE" "$health" "DROP TABLE org_members CASCADE; COMMIT"
check "sift.health skips a scope while its pairs table is locked" \
	bash -c '[[ $1 == 0 ]] && grep -qx t "$2"' _ "$RACE_WAITED" "$D/rb.out"
out=$(sql derived "SELECT to_regclass('org_members') IS NULL AND to_regclass('events_scope') IS NULL")
check "DROP TABLE CASCADE completes after concurrent scope health inspection" test "$out" = t
finish
