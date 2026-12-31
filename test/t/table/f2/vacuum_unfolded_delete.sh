#!/usr/bin/env bash
# A dead row leaves its part only once no index has an entry of it: an entry that stays behind returns the deleted row to an index-only scan as soon as its page is all-visible.
# 1. ALTER TABLE rewrites parts to fold their column updates. 2. to 4. A writer puts an old delete into a part after VACUUM looked for dead rows and before it rewrites the part, moves the parts at the
# end of the file, or cuts the expired rows out of the parts.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 31
G=7800
node_init vud 1 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.async_maintenance = off
${SIFT_TESTING:+sift.test_create_format1 = off}"
node_start vud || bail "start failed"
D=$(dir vud)
INDEX="SET enable_seqscan = off; SET enable_bitmapscan = off; SET sift.enable_col_scan = off"
ONLY="$INDEX; SET enable_indexonlyscan = on"
FETCH="$INDEX; SET enable_indexonlyscan = off"
TABLE="SET enable_indexscan = off; SET enable_indexonlyscan = off; SET enable_bitmapscan = off"
OPTIONS="USING sift_table WITH (autovacuum_enabled = false)"
only_index() { grep -q "Index Only Scan" <<<"$(sql vud "$ONLY" "EXPLAIN SELECT id FROM $1 WHERE id >= $2")"; }
# same DESC TABLE FROM ANSWER: an index-only scan, an index scan and a table scan give ANSWER
same() {
	local how out=
	for how in "$ONLY" "$FETCH" "$TABLE"; do out+="$(sql vud "$how" "SELECT count(*), sum(id) FROM $2 WHERE id >= $3") "; done
	check "$1" test "$out" = "$4 $4 $4 "
}
# insert_again DESC TABLE KEY ANSWER: the unique index takes the key of the deleted row once, and refuses it then
insert_again() {
	sql vud "INSERT INTO $2 (id) VALUES ($3)" >/dev/null 2>&1
	check "$1" test "$(sql vud "INSERT INTO $2 (id) VALUES ($3)" 2>&1 | grep -c 'duplicate key') $(sql vud "$TABLE" "SELECT count(*) FROM $2 WHERE id = $3")" = "1 1"
}
sound() { check "$1: sift.check finds nothing" test "$(sql vud "SELECT count(*) FROM sift.check('$2'::regclass, true)")" = 0; }

sql vud "CREATE EXTENSION pg_sift" "CREATE TABLE d (id int8 PRIMARY KEY, a int, b varchar(20)) $OPTIONS" \
	"INSERT INTO d SELECT g, g, g::text FROM generate_series(1, 5000) g" "VACUUM (FREEZE) d" \
	"UPDATE d SET a = a + 1 WHERE id % 50 = 0" "DELETE FROM d WHERE id % 10 = 3" "ALTER TABLE d ALTER COLUMN b TYPE varchar(30)" "VACUUM d" >/dev/null || bail "setup of d failed"
check "ALTER TABLE: the query reads only the index" only_index d 1
same "ALTER TABLE: no deleted row comes back" d 1 "4500|11253500"
sql vud "VACUUM d" >/dev/null || bail "VACUUM of d failed"
same "ALTER TABLE: nor after another VACUUM" d 1 "4500|11253500"
check "ALTER TABLE: VACUUM removes the dead rows" test "$(sql vud "SELECT sum(dead_rows) FROM sift.parts('d')")" = 0
insert_again "ALTER TABLE: the key of a deleted row can be used once more" d 13
sound "ALTER TABLE" d

if [[ $(sql vud "SELECT count(*) FROM pg_settings WHERE name = 'sift.test_phase_gate'") != 1 ]]; then
	skip 25 "the release library has no test phase gate"
	finish
	exit 0
fi

# race NAME TABLE GATE FIRST LAST: row 1000001 is deleted and still in the row buffer when VACUUM looks for dead rows; at GATE a writer moves the buffer to a part and deletes the rows FIRST to LAST
race() {
	local name=$1 t=$2 phase=$((G + $(phase "$3"))) pid
	PLACE=$(sql vud "INSERT INTO $t (id, v) VALUES (1000001, 1), (1000002, 2)" "DELETE FROM $t WHERE id = 1000001 RETURNING ctid") || bail "setup of $t failed"
	sess_open vud "gate_$t"
	sess_say "gate_$t" "SELECT pg_advisory_lock($phase); \echo held"
	wait_for "grep -q '^held$' '$D/gate_$t.out'" 30 || bail "gate lock failed"
	(sql vud "SET sift.test_dsm_fail = 'l0_slab_flush_skip'" "SET sift.test_limits = 'del_lockfree_retries=1'" "SET sift.test_phase_gate = $G" "VACUUM (FREEZE) $t" >"$D/$t.vac" 2>&1; echo $? >"$D/$t.rc") &
	pid=$!
	wait_for "[[ \$(sql vud \"SELECT count(*) FROM pg_stat_activity WHERE query LIKE 'VACUUM (FREEZE) $t%' AND wait_event = 'advisory'\") == 1 ]]" 30 || bail "VACUUM of $t did not reach the gate"
	sql vud "UPDATE $t SET v = v + 1 WHERE id = 1000002" "DELETE FROM $t WHERE id BETWEEN $4 AND $5" >/dev/null || bail "the writer of $t failed"
	check "$name: the writer put the old delete into a part" test "$(sql vud "SELECT count(*) FROM sift.parts('$t') WHERE rows = 2 AND dead_rows = 1")" = 1
	sess_say "gate_$t" "SELECT pg_advisory_unlock($phase);"
	wait "$pid" || true
	sess_close "gate_$t"
	check "$name: VACUUM ends without an error" test "$(cat "$D/$t.rc")" = 0
	same "$name: no deleted row comes back" "$t" 1000000 "1|1000002"
	sql vud "VACUUM $t" >/dev/null || bail "the next VACUUM of $t failed"
	check "$name: the query reads only the index" only_index "$t" 1000000
	same "$name: nor after the next VACUUM" "$t" 1000000 "1|1000002"
}

# reuse NAME TABLE: a new row gets the row id PLACE of row 1000001
reuse() {
	local name=$1 t=$2
	sql vud "DELETE FROM $t" "VACUUM (FREEZE) $t" "VACUUM (FREEZE) $t" "INSERT INTO $t (id, v) SELECT g, g FROM generate_series(2000001, 2060000) g" >/dev/null || bail "refill of $t failed"
	check "$name: a new row gets the place of the deleted one" test "$(sql vud "$TABLE" "SELECT count(*) FROM $t WHERE ctid = '$PLACE' AND id > 2000000")" = 1
	check "$name: the key of the deleted row does not lead to it" test -z "$(sql vud "$FETCH" "SELECT id FROM $t WHERE id = 1000001")"
	check "$name: ON CONFLICT does not take it for the row of the key" test "$(sql vud "BEGIN" "INSERT INTO $t (id) VALUES (1000001) ON CONFLICT (id) DO NOTHING RETURNING id" "ROLLBACK")" = 1000001
}

sql vud "CREATE TABLE r (id int8 PRIMARY KEY, v int8, body text) $OPTIONS" "INSERT INTO r SELECT g, g, 'row ' || g FROM generate_series(1, 2000) g" "VACUUM (FREEZE) r" \
	"INSERT INTO r SELECT g, g, 'row ' || g FROM generate_series(2001, 9000) g" >/dev/null || bail "setup of r failed"
race "rewrite" r SIFT_F2_GATE_COMPACT 3000 8900
reuse "rewrite" r
insert_again "rewrite: the key of the deleted row can be used once more" r 1000001
sound "rewrite" r

sql vud "CREATE TABLE m (id int8 PRIMARY KEY, v int8, body text) $OPTIONS" "INSERT INTO m SELECT g, g, md5(g::text) FROM generate_series(1, 20000) g" "VACUUM (FREEZE) m" \
	"INSERT INTO m SELECT g, g, md5(g::text) FROM generate_series(20001, 29000) g" "VACUUM (FREEZE) m" "DELETE FROM m WHERE id <= 20000" "VACUUM (TRUNCATE OFF) m" >/dev/null || bail "setup of m failed"
race "move to the front" m SIFT_F2_GATE_REHOME_WINDOW 23000 28900
reuse "move to the front" m
insert_again "move to the front: the key of the deleted row can be used once more" m 1000001

sql vud "CREATE TABLE x (id int8 PRIMARY KEY, v int8, at timestamptz NOT NULL DEFAULT now()) $OPTIONS" "SELECT sift.set_ttl('x', 'at', interval '1 day')" \
	"INSERT INTO x SELECT g, g, now() - CASE WHEN g <= 50 THEN interval '1 day' - interval '2 seconds' ELSE interval '0' END FROM generate_series(1, 9000) g" "VACUUM (FREEZE) x" >/dev/null || bail "setup of x failed"
wait_for "[[ \$(sql vud \"SELECT count(*) FROM x WHERE at < now() - interval '1 day'\") == 50 ]]" 30 || bail "the rows of x did not expire"
race "expired rows" x SIFT_F2_GATE_COMPACT 3000 8900
insert_again "expired rows: the key of the deleted row can be used once more" x 1000001
finish
