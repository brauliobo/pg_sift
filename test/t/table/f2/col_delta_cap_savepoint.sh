#!/usr/bin/env bash
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
# Column deltas a transaction staged before a savepoint, written inside it after other writers filled the chain to its cap: the flush moves each row to a new address (a sift_table:
# a new version of the row; a sift_col index: a tombstone and a new entry for the heap tuple) under the subtransaction of the record, not the one that flushed. A rollback to the savepoint
# keeps the updates of the outer transaction and never leaves the old and the new version both live. The moved rows are then read and changed by their address (a TID scan, WHERE CURRENT
# OF a cursor) and by an index scan a nested loop scans again, and the table and the index answer as the heap twin does.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 11
node_init cs 104 "autovacuum = off
sift.maintenance_naptime = 60000
sift.async_maintenance = off
sift.test_create_format1 = off
sift.test_limits = 'col_delta_max_pages=2'"
node_start cs || bail "start failed"
D=$(dir cs)
sql cs "CREATE EXTENSION pg_sift_test CASCADE" \
	"CREATE TABLE ct (id int PRIMARY KEY, k int, v1 int, v2 text) USING sift_table WITH (autovacuum_enabled = false)" \
	"INSERT INTO ct SELECT g, g % 50, g, 'a' || g FROM generate_series(1, 2000) g" \
	"CREATE TABLE ch AS SELECT * FROM ct" \
	"CREATE TABLE ci (id int, k int, v1 int, v2 text) WITH (autovacuum_enabled = false)" \
	"INSERT INTO ci SELECT * FROM ct" \
	"CREATE INDEX ci_s ON ci USING sift_col (id, k, v1, v2) WITH (track_changes = 'ctid')" \
	"SELECT sift.maintain('ct'), sift.maintain('ci_s')" >/dev/null || bail "setup failed"
before=$(sql cs "SELECT string_agg(ctid::text, ',') FROM ct WHERE id BETWEEN 5 AND 7")

sess_open cs a
# the transaction stages ~3 kB column deltas for rows 5 to 7 of the table and of the index while their chains are empty
sess_say a "BEGIN;
UPDATE ct SET v1 = -(id - 4), v2 = repeat(chr(92 + id), 3000) WHERE id IN (5, 6, 7);
UPDATE ci SET v1 = -(id - 4), v2 = repeat(chr(92 + id), 3000) WHERE id IN (5, 7);
\\echo @@staged"
wait_for "grep -q '@@staged' '$D/a.out'" 30 || bail "the transaction did not stage: $(cat "$D/a.out")"

# other writers fill both chains to the cap
for i in 1 2 3 4 5 6; do
	sql cs "UPDATE ct SET v2 = repeat('x$i', 1800) || id WHERE id = $((100 + i))" "UPDATE ch SET v2 = repeat('x$i', 1800) || id WHERE id = $((100 + i))" \
		"UPDATE ci SET v2 = repeat('x$i', 1800) || id WHERE id = $((100 + i))" >/dev/null || bail "filler $i failed"
done

# reads inside a savepoint write the stage (the chains are full: the rows move), the savepoint is rolled back; then a TID scan, WHERE CURRENT OF and a nested loop over the index
sess_say a "SAVEPOINT s;
SELECT 'in_sub', count(*) FROM ct WHERE v1 < 0;
SET LOCAL enable_seqscan = off;
SELECT 'in_sub_ci', count(*) FROM ci WHERE id BETWEEN 5 AND 8 AND k >= 0;
ROLLBACK TO s;
SELECT 'unmoved', count(*) FROM ct WHERE id BETWEEN 5 AND 7 AND ctid::text = ANY (string_to_array('$before', ','));
SELECT 'after_rollback', string_agg(id || ':' || v1 || ':' || length(v2), ',' ORDER BY id) FROM ct WHERE id BETWEEN 5 AND 8;
UPDATE ct SET v1 = -50 WHERE ctid = (SELECT ctid FROM ct WHERE id = 7);
DECLARE c CURSOR FOR SELECT id FROM ct WHERE id BETWEEN 5 AND 6 ORDER BY id FOR UPDATE;
FETCH c;
UPDATE ct SET v1 = -40 WHERE CURRENT OF c;
FETCH c;
DELETE FROM ct WHERE CURRENT OF c;
CLOSE c;
SET enable_hashjoin = off;
SET enable_mergejoin = off;
SET enable_seqscan = off;
SELECT 'nested', string_agg(ct.id || ':' || ct.v1, ',' ORDER BY ct.id) FROM generate_series(4, 8) g JOIN ct ON ct.id = g;
COMMIT;
\\echo @@done"
sess_close a
check "the transaction finished" grep -q '^@@done$' "$D/a.out"
check "the chain at its cap moved the rows of the transaction" grep -q '^unmoved|0$' "$D/a.out"
check "a rollback to a savepoint keeps the outer updates the flush moved" grep -q '^after_rollback|5:-1:3000,6:-2:3000,7:-3:3000,8:8:2$' "$D/a.out"
check "a nested loop over the index finds each row once with its last values" grep -q '^nested|4:4,5:-40,7:-50,8:8$' "$D/a.out"
sql cs "UPDATE ch SET v1 = -(id - 4), v2 = repeat(chr(92 + id), 3000) WHERE id IN (5, 6, 7)" "UPDATE ch SET v1 = -50 WHERE id = 7" "UPDATE ch SET v1 = -40 WHERE id = 5" \
	"DELETE FROM ch WHERE id = 6" >/dev/null

out=$(sql cs "SELECT * FROM ((TABLE ct EXCEPT ALL TABLE ch) UNION ALL (TABLE ch EXCEPT ALL TABLE ct)) d")
check "the table is its heap twin" test -z "$out"
heap=$(sql cs "SET enable_indexscan = off" "SET enable_bitmapscan = off" "SELECT string_agg(id || ':' || v1 || ':' || length(v2), ',' ORDER BY id) FROM ci WHERE k >= 0")
out=$(sql cs "SET enable_seqscan = off" "SELECT string_agg(id || ':' || v1 || ':' || length(v2), ',' ORDER BY id) FROM ci WHERE k >= 0")
check "the index of the heap answers as the heap" test "$out" == "$heap"
check "sift.check of the table and the index is clean" test "$(sql cs "SELECT (SELECT count(*) FROM sift.check('ct'::regclass, true)) + (SELECT count(*) FROM sift.check('ci_s'::regclass, true))")" == 0

# An index read in a savepoint writes the column deltas the outer transaction staged (live when the read begins) and sees the moved rows; the moved rows are staged for the unique
# check of other writers under the outer (sub)transaction that wrote their records, so its end, a commit or a rollback, leaves no entry of them announcing a staged insert
for end in COMMIT ROLLBACK; do
	t=lk_$end
	sql cs "CREATE TABLE $t (id int PRIMARY KEY, k int, v1 int, v2 text) USING sift_table WITH (autovacuum_enabled = false)" \
		"INSERT INTO $t SELECT g, g % 50, g, 'a' || g FROM generate_series(1, 2000) g" "SELECT sift.maintain('$t')" >/dev/null || bail "setup of $t failed"
	sess_open cs b
	sess_say b "BEGIN;
UPDATE $t SET v1 = -(id - 4), v2 = repeat(chr(92 + id), 3000) WHERE id IN (5, 6, 7);
\\echo @@staged"
	wait_for "grep -q '@@staged' '$D/b.out'" 30 || bail "the transaction on $t did not stage: $(cat "$D/b.out")"
	for i in 1 2 3 4 5 6; do
		sql cs "UPDATE $t SET v2 = repeat('x$i', 1800) || id WHERE id = $((100 + i))" >/dev/null || bail "filler $i of $t failed"
	done
	sess_say b "SAVEPOINT s;
SET LOCAL enable_seqscan = off;
SET LOCAL enable_bitmapscan = off;
SELECT 'moved_in_sub', string_agg(id || ':' || v1, ',' ORDER BY id) FROM $t WHERE id BETWEEN 5 AND 7 AND v1 < 0;
ROLLBACK TO s;
$end;
\\echo @@done"
	sess_close b
	out=$(cat "$D/b.out")
	check "an index read in a savepoint before a $end sees the outer updates it moved" grep -q '^moved_in_sub|5:-1,6:-2,7:-3$' "$D/b.out"
	out=$(sql cs "SELECT sift._test_rowlock_staged()")
	check "a $end after the flush in a savepoint leaves no row lock entry of the moved rows announcing a staged insert" test "$out" == 0
done
finish
