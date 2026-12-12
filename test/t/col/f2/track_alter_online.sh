#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP Format 2 only'; exit 0; fi
plan 3
node_init tr 1 "autovacuum = off
sift.async_maintenance = off"
node_start tr || bail "start failed"
sql tr <<'SQL' >/dev/null || bail "setup failed"
CREATE EXTENSION pg_sift;
CREATE TABLE facts(id int PRIMARY KEY, amount int);
INSERT INTO facts SELECT i, 0 FROM generate_series(1,4096) i;
VACUUM FREEZE ANALYZE facts;
CREATE INDEX facts_col ON facts USING sift_col(id, amount) WITH (track_changes = 'off');
SQL

alter_while_writing() {
	local op=$1 stmt=$2 w i
	for w in 1 2; do
		sess_open tr "writer$w"
		sess_say "writer$w" "BEGIN; UPDATE facts SET amount = amount + 1 WHERE id = $w; SELECT 'writing';"
		wait_for "grep -qx writing '$(dir tr)/writer$w.out'" 5 || bail "writer did not start"
	done
	sess_open tr "$op"
	sess_say "$op" "SET lock_timeout = '30s'; ALTER INDEX facts_col $stmt; SELECT 'finished';"
	wait_for "grep -q ERROR '$(dir tr)/$op.out' || [[ \$(sql tr \"SELECT count(*) FROM pg_locks WHERE relation = 'facts'::regclass AND NOT granted\") == 1 ]]" 5 || bail "ALTER did not wait"
	for w in 1 2; do
		for i in {1..8}; do sess_say "writer$w" "UPDATE facts SET amount = amount + 1 WHERE id = $w;"; done
		sess_say "writer$w" "COMMIT;"
	done
	for w in 1 2; do sess_close "writer$w"; done
	sess_close "$op"
	check "$op waits for writers before locking the index" test "$(cat "$(dir tr)/$op.out")" = finished
}
alter_while_writing enable "SET (track_changes = 'id')"
alter_while_writing reset "RESET (track_changes)"
out=$(sql tr "SET sift.agg_force = on" "SELECT sum(amount) FROM facts" "SET sift.enable_agg = off" "SELECT sum(amount) FROM facts")
check "all changes match the heap" test "$out" = $'36\n36'
finish
