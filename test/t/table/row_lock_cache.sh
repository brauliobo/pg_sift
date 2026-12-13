#!/usr/bin/env bash
# tap: pooled
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 6
node_init locks 0 "autovacuum = off
work_mem = '1MB'"
node_start locks || bail "start failed"
sql locks "CREATE EXTENSION pg_sift" \
	"CREATE TABLE events (id int, tenant_id int, counter_a int) USING sift_table" \
	"INSERT INTO events SELECT g, g % 2, 0 FROM generate_series(1, 32) g" >/dev/null || bail "setup failed"

tap_tx_hold locks holder "BEGIN; SELECT id FROM events WHERE id = 1 FOR UPDATE"
out=$(sql locks "SELECT id FROM events WHERE id = 1 FOR UPDATE NOWAIT" 2>&1)
check "another backend cannot take the held row lock" grep -qi 'could not obtain lock' <<<"$out"
out=$(sql locks "UPDATE events SET counter_a = 1 WHERE id = 2 RETURNING counter_a")
check "another row in the same table can be updated" test "$out" = 1

tap_tx_release holder
out=$(sql locks "UPDATE events SET counter_a = 2 WHERE id = 1 RETURNING counter_a")
check "the former lock holder leaves no conflicting intention" test "$out" = 2
if [[ -n ${SIFT_TESTING-1} ]]; then
	out=$(sql locks "CREATE EXTENSION pg_sift_test" "SELECT count(*) FROM sift._test_reloptions()")
	check "the index methods register 104 reloptions" test "$out" = 104
	sql locks "CREATE TABLE facts (id int, tenant_id int, counter_a int)" \
		"INSERT INTO facts SELECT g, g % 4, g FROM generate_series(1, 256) g" \
		"CREATE INDEX facts_idx ON facts USING sift_col (tenant_id, counter_a)" \
		"SELECT sift._test_poke('facts_idx', min(first_block), 8176, 9, 2) FROM sift.col_extents('facts_idx') WHERE what IN ('segment extent', 'part')" \
		>/dev/null || bail "quarantine setup failed"
	out=$(sql locks "SET sift.agg_force = on" "SELECT sum(counter_a) FROM facts WHERE tenant_id = 0" 2>&1)
	check "the scan reports damage when it first encounters the index" grep -q 'is corrupted' <<<"$out"
	out=$(sql locks "SELECT count(*) FROM sift.quarantine WHERE index = 'facts_idx'::regclass" \
		"SELECT sum(counter_a) FROM facts WHERE tenant_id = 0")
	check "fresh readers find the shared quarantine and query the heap" test "$out" = $'1\n8320'
	sql locks "DROP TABLE facts" "DROP EXTENSION pg_sift_test" >/dev/null
else
	out=$(sql locks "LOAD 'pg_sift'" "SELECT count(*) FROM pg_settings WHERE name LIKE 'sift.%'")
	check "the release library registers 27 settings" test "$out" = 27
	skip 2 "quarantine fixture requires the testing library"
fi

sql locks "DROP TABLE events" "DROP EXTENSION pg_sift" >/dev/null
finish
