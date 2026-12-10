#!/usr/bin/env bash
# An unlogged table with a Format 2 sift_col index, and an unlogged sift_table, made logged by ALTER TABLE SET LOGGED: the rewrite writes the table and the index to the WAL, and the
# changes after it are logged too. An immediate stop of the primary before any checkpoint replays them all: after the restart the rows are those of a logged heap that had the same
# statements, in every plan, sift.verify and sift.check find nothing, and a streaming standby that replayed the same WAL answers the same rows.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"
plan 9

p=uslp
s=usls
F2="SET sift.test_create_format1 = off"
node_init "$p" 4 "wal_level = replica
max_wal_senders = 4
autovacuum = off
checkpoint_timeout = 1h
max_wal_size = 1GB
sift.async_maintenance = off"
node_start "$p" || bail "primary start failed"
sql "$p" "CREATE EXTENSION pg_sift" "$F2" \
	"CREATE UNLOGGED TABLE u (id int PRIMARY KEY, n int, v text)" \
	"CREATE INDEX u_col ON u USING sift_col (id, n, v)" \
	"CREATE UNLOGGED TABLE ut (id int PRIMARY KEY, n int, v text) USING sift_table" \
	"CREATE TABLE h (id int PRIMARY KEY, n int, v text)" \
	"INSERT INTO u SELECT i, i % 17, 'row ' || i FROM generate_series(1, 20000) i" \
	"INSERT INTO ut SELECT * FROM u" "INSERT INTO h SELECT * FROM u" "CHECKPOINT" >/dev/null || bail "setup failed"
node_clone "$p" "$s" 5 "hot_standby = on"
node_start "$s" || bail "standby start failed"

sql "$p" "$F2" "ALTER TABLE u SET LOGGED" "ALTER TABLE ut SET LOGGED" >/dev/null || bail "SET LOGGED failed"
out=$(sql "$p" "SELECT string_agg(relname || '=' || relpersistence::text, ',' ORDER BY relname) FROM pg_class WHERE relname IN ('u', 'u_col', 'ut')")
check "the tables and the index are logged" test "$out" == "u=p,u_col=p,ut=p"
for t in u ut h; do
	sql "$p" "$F2" "UPDATE $t SET n = n + 100 WHERE id % 7 = 0" "DELETE FROM $t WHERE id % 11 = 0" \
		"INSERT INTO $t SELECT i, i % 5, 'late ' || i FROM generate_series(20001, 21000) i" >/dev/null || bail "changes of $t failed"
done
check "the standby caught up before the crash" catchup "$p" "$s"
check "every change is flushed to the WAL" wait_for "wal_flushed $p" 10
pg_ctl -D "$(dir "$p")/data" -m immediate -w stop >/dev/null || bail "immediate stop failed"
node_start "$p" || bail "restart failed"

Q="SELECT count(*) || '|' || sum(n) || '|' || md5(string_agg(v, ',' ORDER BY id))"
# answers NODE: the rows of u in the heap plan, the sift_col scan and the index only scan, and of ut, each against h
answers() {
	local heap col ios tbl want
	want=$(sql "$1" "$Q FROM h")
	heap=$(sql "$1" "SET sift.enable_agg = off" "SET enable_indexscan = off" "SET enable_indexonlyscan = off" "SET enable_bitmapscan = off" "$Q FROM u")
	col=$(sql "$1" "SET sift.enable_agg = on" "SET sift.agg_force = on" "SELECT count(*) || '|' || sum(n) FROM u")
	ios=$(sql "$1" "SET sift.enable_agg = off" "SET enable_seqscan = off" "SET enable_bitmapscan = off" "SET max_parallel_workers_per_gather = 0" "$Q FROM u")
	tbl=$(sql "$1" "$Q FROM ut")
	out="h=$want u heap=$heap col=$col ios=$ios ut=$tbl"
	[[ -n $want && $heap == "$want" && $ios == "$want" && $tbl == "$want" && $col == "${want%|*}" ]]
}
check "after the crash the primary answers the rows of the logged heap in every plan" answers "$p"
out=$(sql "$p" "SELECT sift.verify('u_col', true)" "SELECT problem FROM sift.check('u_col', true)" "SELECT problem FROM sift.check('ut')" 2>&1)
check "sift.verify and sift.check are clean on the primary" test -z "$out"
sql "$p" "$F2" "UPDATE u SET n = 0 WHERE id <= 10" "UPDATE ut SET n = 0 WHERE id <= 10" "UPDATE h SET n = 0 WHERE id <= 10" "VACUUM u, ut, h" >/dev/null
check "the primary writes after the crash" test $? -eq 0
check "the standby replays the writes after the crash" catchup "$p" "$s"
check "the standby answers the same rows" answers "$s"
out=$(sql "$s" "SELECT sift.verify('u_col')" "SELECT problem FROM sift.check('ut')" 2>&1)
check "sift.verify and the sift.check of the sift_table are clean on the standby" test -z "$out"
finish
