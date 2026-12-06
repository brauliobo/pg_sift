#!/usr/bin/env bash
# tap: pooled
# Concurrent UPDATE on a wide-value sift_table with a PRIMARY KEY alongside tight VACUUM passes.
# An UPDATE of a wide column replaces the row and checks the unique index with SnapshotDirty;
# VACUUM folding pending deletes into deletion vectors or compacting parts concurrently must
# never let SnapshotDirty read a stale deletion vector alongside a newer partition entry and
# raise a spurious duplicate-key violation.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 5
SECS=$(knob SIFT_VUU_SECS 8 4)
node_init vu 24 "autovacuum = off
sift.async_maintenance = off"
node_start vu || bail "start failed"
TESTING=$(sql vu "SELECT count(*) FROM pg_settings WHERE name = 'sift.test_create_format1'")
F2=$([[ $TESTING == 1 ]] && echo "SET sift.test_create_format1 = off" || echo "SELECT 1")
sql vu "CREATE EXTENSION pg_sift" "$F2" \
	"CREATE TABLE wb (id int PRIMARY KEY, w text NOT NULL) USING sift_table" \
	"INSERT INTO wb SELECT g, repeat(md5(g::text), 700) FROM generate_series(1, 60) g" \
	"VACUUM (FREEZE) wb" >/dev/null || bail "setup failed"

D=$(dir vu)
cat >"$D/upd.sql" <<'SQL'
\set wid random(1, 5)
\set myid (:client_id * 5) + :wid
UPDATE wb SET w = (SELECT string_agg(md5(:myid || ':' || i || ':' || clock_timestamp()), '') FROM generate_series(1, 700) i) WHERE id = :myid;
SQL

cat >"$D/bulk.sql" <<'SQL'
\set lo 1000 + (:client_id * 100) + 1
\set hi 1000 + (:client_id * 100) + 80
BEGIN;
DELETE FROM wb WHERE id BETWEEN :lo AND :hi;
INSERT INTO wb SELECT g, repeat(md5(g::text || ':' || clock_timestamp()), 700) FROM generate_series(:lo, :hi) g;
COMMIT;
SQL

vacuumer() { while [[ ! -e $D/stop ]]; do sql vu "VACUUM wb" "SELECT 1" >>"$D/vac.n" 2>>"$D/vac.err" || echo failed >>"$D/vac.err"; done; }

rm -f "$D/stop"
: >"$D/vac.err" >"$D/vac.n"
vacuumer & vp=$!
pgbench_bg vu 2 "$SECS" -f "$D/upd.sql"@9 -f "$D/bulk.sql"@1
wait "$PGBENCH_PID"; bench=$?
touch "$D/stop"
wait "$vp"

diag "$(grep -E 'transactions actually processed|tps' "$D/pgbench.log" | tr '\n' ' ') vacuums: $(wc -l <"$D/vac.n" | tr -d ' ')"
check "pgbench ran wide updates and bulk deletes beside VACUUM with zero errors" test "$bench" -eq 0
check "no duplicate key or statement error in pgbench log" test "$(grep -ac -E '^(pgbench: error|ERROR)|duplicate key|failed transactions: [1-9]' "$D/pgbench.log")" -eq 0
check "VACUUM loop ran cleanly beside updates" test ! -s "$D/vac.err" -a "$(wc -l <"$D/vac.n")" -ge 3
check "no crash, corruption, or quarantine in server log" test "$(grep -ac -E 'terminated by signal|is damaged|is corrupted|quarantine|TRAP|duplicate key' <(node_log vu))" -eq 0
check "wb verifies and holds the expected 60 base rows" test -z "$(sql vu "VACUUM wb" "SELECT problem FROM sift.check('wb'::regclass, true)" 2>&1)" -a "$(sql vu "SELECT count(*) || '|' || count(DISTINCT id) FROM wb WHERE id BETWEEN 1 AND 60")" == "60|60"
finish
