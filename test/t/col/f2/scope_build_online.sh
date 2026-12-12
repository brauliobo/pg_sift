#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then echo '1..0 # SKIP needs Format 2 and pg_sift_test'; exit 0; fi

plan 18
node_init online 0 "autovacuum = off
sift.async_maintenance = off
max_parallel_maintenance_workers = 2
min_parallel_table_scan_size = 0"
node_start online || bail "start failed"
D=$(dir online)
sql online <<'SQL' >/dev/null || bail "setup failed"
CREATE EXTENSION pg_sift_test CASCADE;
CREATE TABLE people (id int PRIMARY KEY, value int);
INSERT INTO people SELECT i, i FROM generate_series(1, 512) i;
CREATE INDEX people_col ON people USING sift_col (id, value);
CREATE TABLE members (member int NOT NULL REFERENCES people, grp int NOT NULL, PRIMARY KEY (member, grp));
INSERT INTO members SELECT i, i % 4 FROM generate_series(1, 512) i;
SET sift.test_create_format1 = on;
CREATE INDEX members_journal ON members USING sift_col (member, grp) WITH (track_changes = 'ctid');
RESET sift.test_create_format1;
CREATE TABLE facts (id int, member int REFERENCES people, day date, kind int, amount int, metrics jsonb, deleted_at date) WITH (parallel_workers = 2);
INSERT INTO facts SELECT i, i % 512 + 1, date '2025-01-01' + i % 30, i % 5, i % 97,
	jsonb_build_object('a', i % 10, 'b', i % 7), CASE WHEN i % 31 = 0 THEN current_date END
FROM generate_series(1, 48000) i;
VACUUM (FREEZE, ANALYZE) members, facts;
SET sift.test_limits = 'f2_granule_rows=64';
CREATE INDEX facts_base ON facts USING sift_col (id, member, day, kind, amount, metrics, deleted_at)
	WITH (key_order = 'id', paths = 'metrics.* float8', preagg = 'off');
SQL

gate=6200
lookup=$((gate + $(phase SIFT_F2_GATE_SCOPE_LOOKUP)))
at_gate() {
	[[ $(sql online "SELECT count(*) FROM pg_stat_progress_create_index JOIN pg_locks USING (pid)
		WHERE relid = 'facts'::regclass AND locktype = 'advisory' AND objid = $1 AND NOT granted") == 1 ]]
}
progress() {
	sql online "SELECT tuples_done, tuples_total, blocks_done, blocks_total
		FROM pg_stat_progress_create_index WHERE relid = 'facts'::regclass"
}
query="SELECT count(*), sum(amount) FROM facts JOIN members USING (member) WHERE grp = 3 AND deleted_at IS NULL"
answer() { sql online "SET sift.agg_force = on" "$query"; }
spec="ON facts USING sift_scope (member, day)
	WITH (base = 'facts_base', pairs = 'members(member, grp) using members_pkey', dims = 'kind',
	measures = 'amount, metrics.*: [6, 8]') WHERE deleted_at IS NULL"

for journal in existing automatic; do
	tap_tx_hold online scan "SELECT pg_advisory_lock($lookup)"
	sess_open online build
	sess_say build "\set ON_ERROR_STOP on"
	sess_say build "SET sift.test_phase_gate = $gate; SET sift.test_build_gate = on;" \
		"SET maintenance_work_mem = '12MB'; SET sift.test_limits = 'scope_build_mem_min=786432';" \
		"CREATE INDEX CONCURRENTLY facts_scope $spec; SELECT 'built';"
	wait_for "at_gate $lookup" 15 || bail "scan gate: $(tail -15 "$D/build.out")"
	IFS='|' read -r rows total blocks pages <<<"$(progress)"
	diag "$journal scan: rows=$rows/$total blocks=$blocks/$pages"
	check "$journal journal: the first granules advance both counters" \
		test "$rows" -gt 0 -a "$rows" -lt "$total" -a "$total" = 48000 -a "$blocks" -gt 0 -a "$blocks" -lt "$pages"
	check "$journal journal: parent writes commit during the scan" sql online "
		BEGIN;
		LOCK TABLE members, people, facts IN ROW EXCLUSIVE MODE NOWAIT;
		UPDATE people SET value = value + 1 WHERE id = 1;
		INSERT INTO members VALUES (1, 3);
		UPDATE members SET grp = 3 WHERE member = 2;
		DELETE FROM members WHERE member = 3;
		COMMIT;"
	check "$journal journal: edits visible before publication" test "$(sql online "SELECT count(*) FROM members WHERE grp = 3")" = 129
	tap_tx_hold online publish "SELECT pg_advisory_lock(20983, 8)"
	tap_tx_release scan
	wait_for 'at_gate 8' 20 || bail "write gate: $(tail -15 "$D/build.out")"
	check "$journal journal: all granules counted once" test "$(progress)" = "48000|48000|$pages|$pages"
	tap_tx_release publish
	wait_for "grep -qx built '$D/build.out'" 20 || bail "build failed: $(tail -15 "$D/build.out")"
	sess_close build || bail "concurrent build failed"
	plan_text=$(sql online "SET sift.agg_force = on" "EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF) $query")
	diag "$(grep -E 'Scope Source|Summary Coverage' <<<"$plan_text")"
	check "$journal journal: query uses the stored scope" grep -q 'Scope Source: Stored summary' <<<"$plan_text"
	check "$journal journal: summary applies the journal edits" grep -q 'Summary Coverage: Corrected with changes' <<<"$plan_text"
	actual=$(answer) || bail "scope query failed"
	check "$journal journal: scope agrees with the native join" test "$actual" = "$(sql online "SET sift.enable_agg = off" "$query")"
	tap_tx_hold online publish "SELECT pg_advisory_lock(20983, 8)"
	sess_open online fresh
	sess_say fresh "\set ON_ERROR_STOP on"
	sess_say fresh "SET max_parallel_maintenance_workers = 0; SET sift.test_build_gate = on; CREATE INDEX fresh_scope $spec;"
	wait_for 'at_gate 8' 20 || bail "serial write gate: $(tail -15 "$D/fresh.out")"
	check "$journal journal: serial scan reports the same totals" test "$(progress)" = "48000|48000|$pages|$pages"
	tap_tx_release publish
	sess_close fresh || bail "fresh build failed"
	sql online "DROP INDEX facts_scope" || bail "drop failed"
	check "$journal journal: scope agrees with a fresh serial build" test "$actual" = "$(answer)"
	if [[ $journal == existing ]]; then
		sql online "DROP INDEX fresh_scope, members_journal" "TRUNCATE members" \
			"INSERT INTO members SELECT i, i % 4 FROM generate_series(1, 512) i" "VACUUM (FREEZE, ANALYZE) members" || bail "reset failed"
	fi
done
finish
