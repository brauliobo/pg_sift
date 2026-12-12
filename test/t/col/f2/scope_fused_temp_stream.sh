#!/usr/bin/env bash
# A parallel CREATE INDEX that summarizes two scopes with its parts joins them one at a time: once the summary of scope 0 is written, the objects its
# participants wrote (fscope.0.*) and the Phase 3 shards of its merge (fmshard.0.*) are gone before scope 1 is joined. A cancel of the leader there leaves no
# temporary file and warns of no leaked snapshot or file, and the build run again matches the serial one and verifies.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP Format 2 only'; exit 0; fi

plan 7
[[ -n ${SIFT_TESTING:-} ]] || { skip 7 "needs pg_sift_test"; finish; }

NROWS=${NROWS:-200000}
G=7400
NEXT=$((G + $(phase SIFT_F2_GATE_SCOPE_NEXT)))

node_init fts 0 "autovacuum = off
sift.async_maintenance = off
sift.test_create_format1 = off
max_worker_processes = 16
max_parallel_workers = 8
max_parallel_maintenance_workers = 4
min_parallel_table_scan_size = 0"
node_start fts || bail "start failed"
D=$(dir fts)
TMPD="$D/data/base/pgsql_tmp"

sql fts "CREATE EXTENSION pg_sift_test CASCADE" \
	"CREATE TABLE links_g (member_id int NOT NULL, group_id int NOT NULL, PRIMARY KEY (member_id, group_id))" \
	"INSERT INTO links_g SELECT m, 1 + (m * 31 + j * 13) % 256 FROM generate_series(1, 8000) m, generate_series(0, 2) j WHERE j <= m % 3 ON CONFLICT DO NOTHING" \
	"CREATE TABLE links_k (member_id int NOT NULL, kind_id int NOT NULL, PRIMARY KEY (member_id, kind_id))" \
	"INSERT INTO links_k SELECT m, 1 + (m * 17) % 128 FROM generate_series(1, 8000) m" \
	"CREATE TABLE facts (id int NOT NULL, member_id int NOT NULL, ts timestamptz NOT NULL, metric int NOT NULL, payload text NOT NULL)
		WITH (parallel_workers = 4, autovacuum_enabled = false)" \
	"INSERT INTO facts SELECT i, 1 + ((i::int8 * 7919) % 8000)::int, timestamptz '2024-01-01 00:00:00+00' + (i::int8 * 7) % 730 * interval '1 day',
		i % 1000, md5(i::text) FROM generate_series(1, $NROWS) i" \
	"VACUUM (FREEZE, ANALYZE) facts, links_g, links_k" >/dev/null || bail "setup failed"

SPEC="USING sift_col (id, member_id, ts, metric, payload) WITH (key_order = 'member_id, id',
	scope = 'group_id: member_id -> links_g(member_id, group_id); kind_id: member_id -> links_k(member_id, kind_id)')"
SETUP="SET maintenance_work_mem = '8MB'; SET max_parallel_maintenance_workers = 4;"
digests() {
	sql fts "SELECT md5(string_agg(scope_key || ':' || rows || ':' || coalesce(time_min::text, '') || ':' || sums::text, '|' ORDER BY scope_key))
		FROM sift._test_f2_scope_keys('$1', 0)" "SELECT md5(string_agg(scope_key || ':' || rows || ':' || coalesce(time_min::text, '') || ':' || sums::text,
		'|' ORDER BY scope_key)) FROM sift._test_f2_scope_keys('$1', 1)" | tr '\n' ' '
}
files() { find "$TMPD" -type f -name "$1" 2>/dev/null | wc -l; }

sql fts "SET max_parallel_maintenance_workers = 0" "SET maintenance_work_mem = '256MB'" "CREATE INDEX facts_ser ON facts $SPEC" || bail "serial build failed"
serial=$(digests facts_ser)
sql fts "DROP INDEX facts_ser" || bail "drop failed"

sess_open fts gate
sess_say gate "SELECT pg_advisory_lock($NEXT); \\echo @@held"
wait_for "grep -q '@@held' '$D/gate.out'" 30 || bail "gate lock failed"
sess_open fts build
sess_say build "SET application_name = 'fts_build'; SET client_min_messages = debug1; $SETUP SET sift.test_phase_gate = $G;" \
	"CREATE INDEX facts_idx ON facts $SPEC;" "\\echo @@build_done"
wait_for "[[ \$(sql fts \"SELECT count(*) FROM pg_stat_activity WHERE application_name = 'fts_build' AND backend_type = 'client backend'
	AND wait_event = 'advisory'\") -ge 1 ]]" 120 || bail "the leader did not reach the gate between the scopes"

f0=$(files 'fscope.0.*') s0=$(files 'fmshard.0.*') f1=$(files 'fscope.1.*') s1=$(files 'fmshard.1.*')
diag "at the gate before scope 1: fscope.0=$f0 fmshard.0=$s0 fscope.1=$f1 fmshard.1=$s1"
check "Phase 3 merged both scopes in parallel" \
	bash -c 'grep -q "sift scope fused parallel merge: scope 0," "$1" && grep -q "sift scope fused parallel merge: scope 1," "$1"' _ "$D/build.out"
check "scope 0's objects and shards are gone before scope 1 is joined, scope 1's are there" test "$f0" -eq 0 -a "$s0" -eq 0 -a "$f1" -ge 1 -a "$s1" -ge 1

sql fts "SELECT pg_cancel_backend(pid) FROM pg_stat_activity WHERE application_name = 'fts_build' AND backend_type = 'client backend'" >/dev/null
sess_say gate "SELECT pg_advisory_unlock($NEXT);"
wait_for "grep -q '@@build_done' '$D/build.out'" 60 || bail "the cancelled build did not end"
sess_close build
sess_close gate
check "the cancel stopped the build between the scopes" grep -q 'canceling statement due to user request' "$D/build.out"
leaks=$(cat "$D/build.out" <(node_log fts) | grep -cE 'snapshot reference leak|temporary file leak|resource was not closed|TRAP:|PANIC:|terminated by signal' || true)
check "no leak warning or crash ($leaks)" test "$leaks" -eq 0
check "no index and no temporary file are left" \
	test "$(sql fts "SELECT to_regclass('facts_idx') IS NULL")" = t -a "$(sql fts "SELECT count(*) FROM pg_ls_tmpdir()")" -eq 0 \
	-a "$(find "$TMPD" -mindepth 1 2>/dev/null | wc -l)" -eq 0

sql fts "SET maintenance_work_mem = '8MB'" "SET max_parallel_maintenance_workers = 4" "CREATE INDEX facts_idx ON facts $SPEC" || bail "the build run again failed"
check "the build run again verifies" \
	test "$(sql fts "SELECT sift.col_verify('facts_idx', true) IS NOT NULL" "SELECT count(*) FROM sift.check('facts_idx', true)" | tr '\n' ' ')" = "t 0 "
check "its scope summaries are the serial build's" test "$(digests facts_idx)" = "$serial"

finish
