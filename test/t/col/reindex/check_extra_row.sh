#!/usr/bin/env bash
# sift.check with heapallindexed reports a row that an index counts and the table no longer has. An index that does not track
# deletes keeps such rows and reads the heap for them, so it is not a problem there.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 5
node_init n 1 "autovacuum = off
sift.async_maintenance = off"
node_start n || bail "start failed"
sql n "CREATE EXTENSION pg_sift CASCADE" \
	"CREATE TABLE h (id int PRIMARY KEY, g int NOT NULL)" \
	"INSERT INTO h SELECT i, i % 10 FROM generate_series(1, 2000) i" \
	"CREATE INDEX h_x ON h USING sift_col (id, g)" \
	"CREATE TABLE u (LIKE h)" "INSERT INTO u SELECT * FROM h" \
	"CREATE INDEX u_x ON u USING sift_col (id, g) WITH (track_changes = 'off')" \
	"VACUUM (FREEZE, ANALYZE) h, u" >/dev/null || bail "setup failed"
problems() { sql n "SELECT detail FROM sift.check('$1', true)"; }

sql n "DELETE FROM h WHERE id = 5" "DELETE FROM u WHERE id = 5" >/dev/null || bail "delete failed"
check "a delete the index heard of is no problem" test -z "$(problems h_x)"
check "a delete from a table whose index does not track is no problem" test -z "$(problems u_x)"
# a trigger function that records nothing: the index still answers without the heap and counts the deleted row
sql n "CREATE OR REPLACE FUNCTION sift.col_track_old_rows() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN RETURN NULL; END'" \
	"DELETE FROM h WHERE id = 6" >/dev/null || bail "the unrecorded delete failed"
check "the index counts the row the table lost" \
	test "$(sql n "SELECT count(*) FROM h")" == 1999
out=$(problems h_x)
check "sift.check reports it" grep -q "the table does not have: 1\." <<<"$out"
out=$(sql n "SELECT sift.verify('h_x', true)" 2>&1)
check "sift.verify with heapallindexed raises it" grep -q "the table does not have: 1\." <<<"$out"
finish
