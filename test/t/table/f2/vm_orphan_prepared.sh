#!/usr/bin/env bash
# The orphans a writer leaves in the indexes of a sift_table are swept by VACUUM however its transaction ends (table/f2/vm/orphan_count.c): a ROLLBACK, a savepoint, a
# ROLLBACK PREPARED in another backend, before or after a restart, and a TRUNCATE or DROP that is prepared and rolled back keeps the count of the file that survives,
# and a DROP marks the table when the prepared transaction wrote it. Each table has 1000 rows and an index entry for each; the aborted row (5002, 4242) leaves one more entry, which
# VACUUM must sweep. PREPARE writes the row to a slab, which a plain VACUUM keeps: the aggressive VACUUM that flushes it removes the dead row and its entry.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 21
node_init vp 1 "shared_preload_libraries = 'pg_sift'
sift.async_maintenance = off
autovacuum = off
max_prepared_transactions = 8
max_parallel_workers_per_gather = 0
${SIFT_TESTING:+sift.test_create_format1 = off}"
node_start vp || bail "start failed"
sql vp "CREATE EXTENSION pg_sift" "CREATE EXTENSION pgstattuple" >/dev/null || bail "extension setup failed"

orphaned() { # $1 table, then the statements that leave the orphan
	local t=$1 s
	shift
	sql vp "CREATE TABLE $t (id int, v int) USING sift_table" "CREATE INDEX ${t}_v ON $t (v)" "CREATE UNIQUE INDEX ${t}_id ON $t (id)" \
		"INSERT INTO $t SELECT g, g FROM generate_series(1, 1000) g" "VACUUM $t" >/dev/null || bail "fill $t"
	for s in "$@"; do sql vp "$s" >/dev/null || bail "$t: $s"; done
}
entries() { sql vp "SELECT tuple_count + dead_tuple_count FROM pgstattuple('$1_v')"; }
swept() { sql vp "VACUUM $1" >/dev/null && [[ $(entries "$1") == 1000 ]]; }
slab_swept() { sql vp "VACUUM $1" "VACUUM (FREEZE) $1" >/dev/null && [[ $(entries "$1") == 1000 ]]; }
ins="INSERT INTO %s VALUES (5002, 4242)"

orphaned pc "BEGIN; $(printf "$ins" pc); ROLLBACK;"
check "rollback: the aborted row left an entry" test "$(entries pc)" = 1001
check "rollback: VACUUM sweeps it" swept pc

orphaned pk "BEGIN; $(printf "$ins" pk); COMMIT;"
sql vp "VACUUM pk" >/dev/null
check "commit: VACUUM keeps the entry of the committed row" test "$(entries pk)" = 1001

orphaned ps "BEGIN; SAVEPOINT s; $(printf "$ins" ps); ROLLBACK TO s; COMMIT;"
check "savepoint: VACUUM sweeps the entry of the rolled back savepoint" swept ps

orphaned pp "BEGIN; $(printf "$ins" pp); PREPARE TRANSACTION 'pp';" "ROLLBACK PREPARED 'pp'"
check "rollback prepared: the aborted row left an entry" test "$(entries pp)" = 1001
check "rollback prepared: VACUUM sweeps it" slab_swept pp
sql vp "DELETE FROM pp" "VACUUM pp" "VACUUM pp" "INSERT INTO pp SELECT g, g FROM generate_series(20001, 24000) g" "VACUUM pp" >/dev/null || bail "reuse failed"
check "rollback prepared: an index scan answers no row once the TID is used again" \
	test "$(sql vp "SET enable_seqscan = off" "SET enable_bitmapscan = off" "SELECT count(*) FROM pp WHERE v = 4242")" = 0

orphaned pv "BEGIN; $(printf "$ins" pv); PREPARE TRANSACTION 'pv';" "VACUUM pv"
check "pending prepared: VACUUM leaves the entry of the transaction that may still commit" test "$(entries pv)" = 1001
sql vp "ROLLBACK PREPARED 'pv'" >/dev/null
check "pending prepared: VACUUM after its rollback sweeps it" slab_swept pv

orphaned pt "BEGIN; $(printf "$ins" pt); ROLLBACK;" "BEGIN; TRUNCATE pt; PREPARE TRANSACTION 'pt';" "ROLLBACK PREPARED 'pt'"
check "truncate rolled back: the old file keeps the entry" test "$(entries pt)" = 1001
check "truncate rolled back: VACUUM sweeps it" swept pt

orphaned pd "BEGIN; $(printf "$ins" pd); ROLLBACK;" "BEGIN; DROP TABLE pd; PREPARE TRANSACTION 'pd';" "ROLLBACK PREPARED 'pd'"
check "drop rolled back: the table keeps the entry" test "$(entries pd)" = 1001
check "drop rolled back: VACUUM sweeps it" swept pd

orphaned pd2 "BEGIN; $(printf "$ins" pd2); DROP TABLE pd2; PREPARE TRANSACTION 'pd2';" "ROLLBACK PREPARED 'pd2'"
check "write then drop rolled back: the table keeps the entry" test "$(entries pd2)" = 1001
check "write then drop rolled back: VACUUM sweeps it" slab_swept pd2

orphaned pc2 "BEGIN; CREATE TABLE gone (id int) USING sift_table; INSERT INTO gone VALUES (1); $(printf "$ins" pc2); ROLLBACK;" \
	"BEGIN; SAVEPOINT s; CREATE TABLE gone (id int) USING sift_table; INSERT INTO gone VALUES (1); ROLLBACK TO s; $(printf "$ins" pc2); ROLLBACK;"
check "a table created and written by an aborted transaction leaves the others swept" swept pc2

# A restart forgets the counts in shared memory: a prepared transaction from before it rolls back to dead rows that VACUUM removes, as does a write followed by
# a TRUNCATE in the prepared transaction, which leaves the rows in the file it replaces
orphaned pr "BEGIN; $(printf "$ins" pr); PREPARE TRANSACTION 'pr';"
orphaned pw "BEGIN; $(printf "$ins" pw); TRUNCATE pw; PREPARE TRANSACTION 'pw';"
node_stop vp
node_start vp || bail "restart failed"
sql vp "VACUUM pr" >/dev/null
check "restart: VACUUM leaves the entry of a prepared transaction from before it" test "$(entries pr)" = 1001
sql vp "ROLLBACK PREPARED 'pr'" "ROLLBACK PREPARED 'pw'" >/dev/null || bail "rollback after restart failed"
check "restart: VACUUM after the rollback sweeps the entry" slab_swept pr
check "restart: the file a prepared TRUNCATE replaced keeps its entry" test "$(entries pw)" = 1001
check "restart: VACUUM sweeps it" slab_swept pw

check "sift.check finds nothing" test "$(sql vp "SELECT count(*) FROM sift.check('pp')")" = 0
sql vp "DROP TABLE pc, pk, ps, pp, pv, pt, pd, pd2, pc2, pr, pw" >/dev/null || bail "drop failed"
finish
