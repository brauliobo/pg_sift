#!/usr/bin/env bash
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
# Column deltas a transaction staged while another writer filled the chain to its cap: the flush moves each row to a new address instead (a sift_table: a new version of the row;
# a sift_col index: a tombstone and a new entry for the heap tuple), under the command that updated it, before the next statement reads the table. A row the transaction then deleted,
# through an index or a sequential scan, stays deleted, a row is never seen twice, and the table and the index answer as the heap twin does.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 9
node_init cm 76 "autovacuum = off
sift.maintenance_naptime = 60000
sift.async_maintenance = off
sift.test_create_format1 = off
sift.test_limits = 'col_delta_max_pages=2'"
node_start cm || bail "start failed"
D=$(dir cm)
sql cm "CREATE EXTENSION pg_sift" \
	"CREATE TABLE ct (id int PRIMARY KEY, k int, v1 int, v2 text) USING sift_table WITH (autovacuum_enabled = false)" \
	"INSERT INTO ct SELECT g, g % 50, g, 'a' || g FROM generate_series(1, 2000) g" \
	"CREATE TABLE ch AS SELECT * FROM ct" \
	"CREATE TABLE ci (id int, k int, v1 int, v2 text) WITH (autovacuum_enabled = false)" \
	"INSERT INTO ci SELECT * FROM ct" \
	"CREATE INDEX ci_s ON ci USING sift_col (id, k, v1, v2) WITH (track_changes = 'ctid')" \
	"SELECT sift.maintain('ct'), sift.maintain('ci_s')" >/dev/null || bail "setup failed"
ctid6=$(sql cm "SELECT ctid FROM ct WHERE id = 6")

rm -f "$D/A.in"; mkfifo "$D/A.in"
psql -X -At -q -v ON_ERROR_STOP=1 -h "$D/sock" -p "$(port cm)" -U postgres -d postgres <"$D/A.in" >"$D/A.out" 2>&1 &
A=$!
exec {W}>"$D/A.in"
# the transaction stages ~3 kB column deltas for rows 5 to 7 of the table and 5, 7 of the index while their chains are empty
echo "BEGIN;
UPDATE ct SET v1 = -(id - 4), v2 = repeat(chr(92 + id), 3000) WHERE id IN (5, 6, 7);
UPDATE ci SET v1 = -(id - 4), v2 = repeat(chr(92 + id), 3000) WHERE id IN (5, 7);
\\echo @@staged" >&"$W"
wait_for "grep -q '@@staged' '$D/A.out'" 30 || bail "the transaction did not stage: $(cat "$D/A.out")"

# other writers fill both chains to the cap
for i in 1 2 3 4 5 6; do
	sql cm "UPDATE ct SET v2 = repeat('x$i', 1800) || id WHERE id = $((100 + i))" "UPDATE ch SET v2 = repeat('x$i', 1800) || id WHERE id = $((100 + i))" \
		"UPDATE ci SET v2 = repeat('x$i', 1800) || id WHERE id = $((100 + i))" >/dev/null || bail "filler $i failed"
done

# the transaction deletes row 5 through the primary key, updates row 6 again, deletes row 7 in a sequential scan and row 5 of the index, then commits
echo "DELETE FROM ct WHERE id = 5;
UPDATE ct SET v1 = -22 WHERE id = 6;
SET enable_indexscan = off;
SET enable_bitmapscan = off;
DELETE FROM ct WHERE v1 = -3;
RESET enable_indexscan;
RESET enable_bitmapscan;
DELETE FROM ci WHERE id = 5;
SELECT 'seen', count(*) FROM ct WHERE id BETWEEN 5 AND 7;
COMMIT;
\\echo @@done" >&"$W"
exec {W}>&-
wait "$A" || bail "the transaction failed: $(cat "$D/A.out")"
check "the transaction sees each row it kept once" grep -q '^seen|1$' "$D/A.out"
sql cm "UPDATE ch SET v1 = -(id - 4), v2 = repeat(chr(92 + id), 3000) WHERE id IN (6, 7)" "UPDATE ch SET v1 = -22 WHERE id = 6" "DELETE FROM ch WHERE id IN (5, 7)" >/dev/null

check "the chain at its cap moved the rows of the transaction" test "$(sql cm "SELECT ctid FROM ct WHERE id = 6")" != "$ctid6"
check "the deleted rows stay deleted" test "$(sql cm "SELECT count(*) FROM ct WHERE id IN (5, 7)")" == 0
check "the table is its heap twin" test "$(sql cm "SELECT count(*) FROM ((TABLE ct EXCEPT ALL TABLE ch) UNION ALL (TABLE ch EXCEPT ALL TABLE ct)) d")" == 0
check "the primary key finds every moved row once" test "$(sql cm "SET enable_seqscan = off" "SET enable_bitmapscan = off" \
	"SELECT string_agg(id || ':' || v1, ',' ORDER BY id) FROM ct WHERE id BETWEEN 5 AND 8")" == "6:-22,8:8"
check "the index of the heap holds the moved entries" test "$(sql cm "SET enable_seqscan = off" \
	"SELECT string_agg(id || ':' || v1 || ':' || length(v2), ',' ORDER BY id) FROM ci WHERE id BETWEEN 5 AND 8 AND k >= 0")" == "6:6:2,7:-3:3000,8:8:2"
check "the index scan is a sift_col scan" grep -q "ci_s" <<<"$(sql cm "SET enable_seqscan = off" "EXPLAIN (COSTS OFF) SELECT id FROM ci WHERE id BETWEEN 5 AND 8 AND k >= 0")"
check "sift.check of the table is clean" test "$(sql cm "SELECT count(*) FROM sift.check('ct'::regclass, true)")" == 0
check "sift.check of the index is clean" test "$(sql cm "SELECT count(*) FROM sift.check('ci_s'::regclass, true)")" == 0
finish
