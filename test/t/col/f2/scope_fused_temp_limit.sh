#!/usr/bin/env bash
# A parallel CREATE INDEX that summarizes two scopes with its parts and runs out of temp_file_limit while its participants and its leader write and
# join the scope objects stops with that error alone: the cleanup that closes the files it was writing raises no second error, double-closes nothing
# and leaves no temporary file, and a build that catches the error in PL/pgSQL commits without a leaked file warning. The build run again verifies.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP Format 2 only'; exit 0; fi

plan 6
[[ -n ${SIFT_TESTING:-} ]] || { skip 6 "needs pg_sift_test"; finish; }

NROWS=${NROWS:-200000}
LIMITS=${LIMITS:-"64kB 256kB 1MB 2MB 4MB"}

node_init ftl 0 "autovacuum = off
sift.async_maintenance = off
sift.test_create_format1 = off
max_worker_processes = 16
max_parallel_workers = 8
max_parallel_maintenance_workers = 4
min_parallel_table_scan_size = 0"
node_start ftl || bail "start failed"
D=$(dir ftl)
TMPD="$D/data/base/pgsql_tmp"

sql ftl "CREATE EXTENSION pg_sift_test CASCADE" \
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
	sql ftl "SELECT md5(string_agg(scope_key || ':' || rows || ':' || coalesce(time_min::text, '') || ':' || sums::text, '|' ORDER BY scope_key))
		FROM sift._test_f2_scope_keys('$1', 0)" "SELECT md5(string_agg(scope_key || ':' || rows || ':' || coalesce(time_min::text, '') || ':' || sums::text,
		'|' ORDER BY scope_key)) FROM sift._test_f2_scope_keys('$1', 1)" | tr '\n' ' '
}
left() { echo "$(sql ftl "SELECT count(*) FROM pg_ls_tmpdir()") $(find "$TMPD" -mindepth 1 -type f 2>/dev/null | wc -l)"; }

sql ftl "SET max_parallel_maintenance_workers = 0" "SET maintenance_work_mem = '256MB'" "CREATE INDEX facts_ser ON facts $SPEC" || bail "serial build failed"
serial=$(digests facts_ser)
sql ftl "DROP INDEX facts_ser" || bail "drop failed"

limited=0 others="" dirty=""
for lim in $LIMITS; do
	out=$(sql ftl "$SETUP SET temp_file_limit = '$lim'; CREATE INDEX facts_idx ON facts $SPEC;" 2>&1)
	if [[ $out =~ ^ERROR:\ +temporary\ file\ size\ exceeds[^$'\n']*$ ]]; then
		limited=$((limited + 1))
	elif [[ -n $out ]]; then
		others+="$lim: $out; "
	fi
	sql ftl "DROP INDEX IF EXISTS facts_idx" >/dev/null
	[[ $(left) == "0 0" ]] || dirty+="$lim "
done
diag "temp_file_limit builds that ran out: $limited of $(wc -w <<<"$LIMITS")"
check "a parallel build runs out of temp_file_limit" test "$limited" -ge 1
check "running out raises temp_file_limit alone (${others:-none})" test -z "$others"
check "no temporary file is left after each limited build (${dirty:-none})" test -z "$dirty"

sql ftl "DO \$\$ BEGIN SET LOCAL maintenance_work_mem = '8MB'; SET LOCAL max_parallel_maintenance_workers = 4; SET LOCAL temp_file_limit = '256kB';
	CREATE INDEX facts_idx ON facts $SPEC; EXCEPTION WHEN configuration_limit_exceeded THEN RAISE NOTICE 'caught'; END \$\$" >/dev/null 2>&1
leaks=$(grep -cE 'temporary file leak|snapshot reference leak|resource was not closed|while in ABORT state|TRAP:|PANIC:|terminated by signal' <(node_log ftl) || true)
check "no leak warning or crash, a caught error committed too ($leaks)" test "$leaks" -eq 0

sql ftl "DROP INDEX IF EXISTS facts_idx" "SET maintenance_work_mem = '8MB'" "SET max_parallel_maintenance_workers = 4" "CREATE INDEX facts_idx ON facts $SPEC" ||
	bail "the build run again failed"
check "the build run again verifies" \
	test "$(sql ftl "SELECT sift.col_verify('facts_idx', true) IS NOT NULL" "SELECT count(*) FROM sift.check('facts_idx', true)" | tr '\n' ' ')" = "t 0 "
check "its scope summaries are the serial build's" test "$(digests facts_idx)" = "$serial"

finish
