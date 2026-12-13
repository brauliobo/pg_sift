#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP Format 2 only'; exit 0; fi

plan 20
node_init cl 0 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.async_maintenance = on
sift.max_maint_workers = 2"
node_start cl || bail "start failed"

sql cl "CREATE EXTENSION pg_sift" \
	"CREATE TABLE org_members (member int NOT NULL, org int NOT NULL, PRIMARY KEY (member, org))" \
	"INSERT INTO org_members SELECT g, g % 3 FROM generate_series(1, 36) g" \
	"CREATE TABLE telemetry (member int, observed_at date, score int) USING sift_table" \
	"INSERT INTO telemetry SELECT g % 36 + 1, date '2025-01-01' + g % 10, g FROM generate_series(1, 6000) g" \
	"VACUUM (FREEZE, ANALYZE) telemetry, org_members" >/dev/null || bail "setup failed"

scope_source() {
	sql cl "CREATE FUNCTION pg_temp._src(q text) RETURNS text LANGUAGE plpgsql AS \$\$
DECLARE p jsonb;
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF, FORMAT JSON) ' || q INTO p;
	RETURN jsonb_path_query_first(p, '$.**.\"Scope Source\"') #>> '{}';
END \$\$;
SET sift.agg_force = on;
SELECT pg_temp._src(\$q\$$1\$q\$);" | tail -n 1
}

sql cl "CREATE INDEX CONCURRENTLY telemetry_scope ON telemetry USING sift_scope (member, observed_at)
	WITH (pairs = 'org_members(member, org)', measures = 'score', populate = 'async')" >/dev/null || bail "concurrent build failed"
check "concurrent build validates the scope index" test "$(sql cl "SELECT indisvalid FROM pg_index WHERE indexrelid = 'telemetry_scope'::regclass")" = t
check "concurrent build validates the sift_table pair journal" test "$(sql cl "SELECT indisvalid FROM pg_index WHERE indexrelid = 'org_members_member_org_sift_journal'::regclass")" = t
populated() { [[ $(sql cl "SELECT state FROM sift.status('$1')") == ready ]]; }
wait_for "populated telemetry_scope" 30 || bail "the worker did not populate the scope"
check "worker populated from the table's parts" populated telemetry_scope

query="SELECT count(*), sum(t.score) FROM telemetry t JOIN org_members p USING (member) WHERE p.org = 2"
check "sift_table CIC serves Stored summary" test "$(scope_source "$query")" = "Stored summary"
check "scope and native join agree" test "$(sql cl "SET sift.agg_force = on" "$query")" = "$(sql cl "SET sift.enable_agg = off" "$query")"
last_maint=$(sql cl "SELECT last_maint_at FROM sift.status('telemetry_scope')")
sql cl "UPDATE org_members SET org = 2 WHERE member = 1" \
	"INSERT INTO org_members SELECT g, g % 3 FROM generate_series(37, 1059) g" \
	"SET sift.agg_force = on" \
	"SELECT p.org, count(*) FROM telemetry t JOIN org_members p USING (member) GROUP BY p.org" >/dev/null || bail "async pair edit failed"
refreshed() { [[ $(sql cl "SELECT last_maint_at > '$last_maint' FROM sift.status('telemetry_scope')") == t ]]; }
wait_for refreshed 30 || bail "the worker did not refresh after the pair edit"
check "async scope serves Stored summary after a pair edit" test "$(scope_source "$query")" = "Stored summary"
check "async refresh agrees with the native join" test "$(sql cl "SET sift.agg_force = on" "$query")" = "$(sql cl "SET sift.enable_agg = off" "$query")"
check "async refresh passes sift.check" test "$(sql cl "SELECT count(*) FROM sift.check('telemetry_scope', true)")" = 0
sql cl "REINDEX INDEX CONCURRENTLY telemetry_scope" >/dev/null || bail "concurrent reindex failed"
wait_for "populated telemetry_scope" 30 || bail "the worker did not populate the rebuilt scope"
check "sift_table RIC keeps scope and pair journal valid" test "$(sql cl "SELECT bool_and(indisvalid) FROM pg_index WHERE indexrelid IN ('telemetry_scope'::regclass, 'org_members_member_org_sift_journal'::regclass)")" = t
check "sift_table RIC serves Stored summary" test "$(scope_source "$query")" = "Stored summary"
check "rebuilt scope passes sift.check" test "$(sql cl "SELECT count(*) FROM sift.check('telemetry_scope')")" = 0

sql cl "CREATE TABLE events AS SELECT * FROM telemetry" \
	"CREATE TABLE dept_members (member int NOT NULL, dept int NOT NULL, PRIMARY KEY (member, dept))" \
	"INSERT INTO dept_members SELECT g, g % 4 FROM generate_series(1, 36) g" \
	"CREATE INDEX events_base ON events USING sift_col (member, observed_at, score)" \
	"VACUUM (FREEZE, ANALYZE) events, dept_members" >/dev/null || bail "heap scope setup failed"

sql cl "CREATE INDEX CONCURRENTLY events_scope ON events USING sift_scope (member, observed_at)
	WITH (pairs = 'dept_members(member, dept)', base = 'events_base', measures = 'score')" >/dev/null || bail "heap concurrent build failed"
check "heap concurrent build validates the scope index" test "$(sql cl "SELECT indisvalid FROM pg_index WHERE indexrelid = 'events_scope'::regclass")" = t
check "heap concurrent build validates the auto-created pair journal" test "$(sql cl "SELECT indisvalid FROM pg_index WHERE indexrelid = 'dept_members_member_dept_sift_journal'::regclass")" = t

hquery="SELECT count(*), sum(e.score) FROM events e JOIN dept_members p USING (member) WHERE p.dept = 2"
check "heap CIC serves Stored summary" test "$(scope_source "$hquery")" = "Stored summary"
check "heap scope and native join agree" test "$(sql cl "SET sift.agg_force = on" "$hquery")" = "$(sql cl "SET sift.enable_agg = off" "$hquery")"

sql cl "REINDEX INDEX CONCURRENTLY events_scope" >/dev/null || bail "heap concurrent reindex failed"
check "heap RIC keeps scope and pair journal valid" test "$(sql cl "SELECT bool_and(indisvalid) FROM pg_index WHERE indexrelid IN ('events_scope'::regclass, 'dept_members_member_dept_sift_journal'::regclass)")" = t
check "heap RIC serves Stored summary" test "$(scope_source "$hquery")" = "Stored summary"
check "rebuilt heap scope passes sift.check" test "$(sql cl "SELECT count(*) FROM sift.check('events_scope')")" = 0

pg_dump -h "$(dir cl)/sock" -p "$(port cl)" -U postgres -Fc -f "$(dir cl)/telemetry.dump" postgres || bail "dump failed"
sql cl "CREATE DATABASE restored" >/dev/null || bail "restore database creation failed"
pg_restore -h "$(dir cl)/sock" -p "$(port cl)" -U postgres -j2 -e -d restored "$(dir cl)/telemetry.dump" || bail "restore failed"
restored=$(psql -h "$(dir cl)/sock" -p "$(port cl)" -U postgres -XAt -d restored -c "SELECT count(*) FROM sift.check('telemetry_scope')")
check "parallel restore reconstructs the scope and its dependencies" test "$restored" = 0
restored=$(psql -h "$(dir cl)/sock" -p "$(port cl)" -U postgres -XAt -d restored \
	-c "SELECT EXISTS (SELECT FROM pg_depend WHERE objid = 'events_scope'::regclass AND refobjid = 'events_base'::regclass AND deptype = 'n')")
check "parallel restore binds the heap scope to its base" test "$restored" = t
finish
