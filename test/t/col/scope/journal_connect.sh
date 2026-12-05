#!/usr/bin/env bash
# tap: pooled
# The journal a scope makes on its relation of pairs never connects to an index of the table that relation references: a CREATE INDEX CONCURRENTLY whose scope made a Format 1 journal on a relation
# with a foreign key to a table that has a Format 2.0 sift_col index tracking the key read that index's pages as Format 1 ones, failed at its end and quarantined the healthy parent index, whose
# writes were then dropped. A Format 1 index that connects to a Format 2.0 parent, by name or through a foreign key, does not read it either: the named one is refused, the foreign key is not followed.
. "${SIFT_REPO:?}/test/t/lib/common.bash"
plan 9

node_init jc 56 "autovacuum = off
sift.test_create_format1 = off"
node_start jc || bail "start failed"
sql jc "CREATE EXTENSION pg_sift" "CREATE EXTENSION pg_sift_test" \
	"CREATE TABLE parents (id int PRIMARY KEY, label text)" "INSERT INTO parents SELECT i, 'p' || i FROM generate_series(1, 100) i" \
	"CREATE TABLE pairs (member_id int NOT NULL REFERENCES parents (id), scope_id int NOT NULL)" "CREATE UNIQUE INDEX pairs_uq ON pairs (member_id, scope_id)" \
	"INSERT INTO pairs SELECT i, i % 5 FROM generate_series(1, 100) i" \
	"CREATE TABLE facts (id int PRIMARY KEY, member_id int REFERENCES parents (id), val int)" "INSERT INTO facts SELECT i, 1 + i % 100, i FROM generate_series(1, 1000) i" \
	"CREATE INDEX parents_sift ON parents USING sift_col (id, label) WITH (track_changes = 'id')" >/dev/null || bail "setup failed"

clean() { test "$(sql jc "SELECT count(*) FROM sift.check('parents_sift', true)")" == 0 && test "$(sql jc "SELECT count(*) FROM sift.quarantine")" == 0; }
routed() { # ID: a new row of parents is in parents_sift
	sql jc "INSERT INTO parents VALUES ($1, 'new')" >/dev/null
	test "$(sql jc "SET enable_seqscan = off" "SET sift.agg_force = on" "SELECT count(*) FROM parents WHERE id = $1")" == 1 && clean
}

check "CREATE INDEX CONCURRENTLY of a scope index that makes the journal of the pairs succeeds" \
	sql jc "CREATE INDEX CONCURRENTLY facts_sift ON facts USING sift_col (id, member_id, val) WITH (scope = 'scope_id: member_id -> pairs(member_id, scope_id)')"
check "the journal does not connect through the foreign key of the pairs" \
	test "$(sql jc "SELECT count(*) FROM pg_index i JOIN pg_class c ON c.oid = i.indexrelid WHERE i.indrelid = 'pairs'::regclass AND 'connect=off' = ANY (c.reloptions)")" == 1
check "the Format 2.0 parent index is sound" clean
check "... and the rows inserted into its table after the build are in it" routed 101
check "a Format 1 index that names the Format 2.0 parent is refused" \
	test "$(sql jc "SET sift.test_create_format1 = on" "CREATE INDEX facts_f1 ON facts USING sift_col (id, member_id, val) WITH (connect = 'member_id -> parents(id)')" 2>&1 | grep -c 'is in format major 2')" == 1
check "... with no harm to the parent, whose new rows are still in it" routed 102
check "a Format 1 index does not follow a foreign key to the Format 2.0 parent" \
	test "$(sql jc "SET sift.test_create_format1 = on" "CREATE INDEX facts_f1 ON facts USING sift_col (id, member_id, val)" \
		"SELECT coalesce(array_to_string(reloptions, ','), '') LIKE '%connect=auto:%' FROM pg_class WHERE relname = 'facts_f1'" | tail -n 1)" == f
check "... and the parent stays sound with its new rows" routed 103
check "the parent index drops without CASCADE" sql jc "DROP INDEX parents_sift"
