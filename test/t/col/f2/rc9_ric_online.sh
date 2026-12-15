#!/usr/bin/env bash
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
# RC9 REINDEX INDEX CONCURRENTLY (RIC) online test:
# Builds a Format 2.3 sift_col index, then runs REINDEX INDEX CONCURRENTLY under Format 2.4
# while concurrent readers and DML writers (INSERT/UPDATE/DELETE) execute against the table.
# Verifies RIC completes online, upgrades format to 2.4, preserves exact parity, and passes sift.check().
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 8
node_init ric 6 "autovacuum = off
shared_preload_libraries = 'pg_sift'
sift.async_maintenance = off
sift.test_create_format1 = off
shared_buffers = 64MB"
node_start ric || bail "start failed"
LOG=$(dir ric)/postgres.log

sql ric "CREATE EXTENSION pg_sift_test CASCADE" \
	"CREATE TABLE facts (id int PRIMARY KEY, entity_id int NOT NULL, event_date date NOT NULL, metric int NOT NULL)" \
	"INSERT INTO facts SELECT g, 1 + (g % 20), date '2025-01-01' + (g % 30), (g * 7) % 300 FROM generate_series(1, 3000) g" \
	"SET sift.format_version = '2.3'; CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, event_date, metric) WITH (key_order = 'event_date, id', preagg = 'off')" >/dev/null || bail "setup failed"

check "initial index starts at Format 2.3" test "$(sql ric "SELECT major || '.' || minor FROM sift.index_format('facts_col')")" == "2.3"

# Start concurrent DML + read traffic while REINDEX INDEX CONCURRENTLY runs
(
	for i in 1 2 3 4 5; do
		psql -X -qAt -U postgres -h "$(dir ric)/sock" -p "$(port ric)" -d postgres >/dev/null 2>&1 <<SQL || exit 1
INSERT INTO facts SELECT 3000 + ($i - 1) * 100 + g, 1 + (g % 20), date '2025-02-01' + (g % 10), g * 5
FROM generate_series(1, 100) g;
UPDATE facts SET metric = metric + 1 WHERE id % 50 = $i;
DELETE FROM facts WHERE id = 100 + $i;
SELECT count(*), sum(metric) FROM facts WHERE entity_id = $i;
SQL
	done
) &
dml_pid=$!

ric_rc=0
sql ric "REINDEX INDEX CONCURRENTLY facts_col" >/dev/null 2>&1 || ric_rc=$?
dml_rc=0
wait "$dml_pid" || dml_rc=$?

check "REINDEX INDEX CONCURRENTLY succeeded online" test "$ric_rc" -eq 0
check "concurrent DML and reads succeeded without error" test "$dml_rc" -eq 0
check "reindexed index upgraded to Format 2.4" test "$(sql ric "SELECT major || '.' || minor FROM sift.index_format('facts_col')")" == "2.4"
check "index is valid in pg_index" test "$(sql ric "SELECT indisvalid FROM pg_index WHERE indexrelid = 'facts_col'::regclass")" == "t"

idx_res=$(sql ric "SET sift.enable_agg = on; SELECT count(*) || ':' || sum(metric) FROM facts")
heap_res=$(sql ric "SET sift.enable_agg = off; SET enable_seqscan = on; SELECT count(*) || ':' || sum(metric) FROM facts")
check "post-RIC aggregate parity matches heap" test "$idx_res" == "$heap_res"
check "sift.check reports zero errors after RIC" test "$(sql ric "SELECT count(*) FROM sift.check('facts_col', true)")" == 0
check "no backend invariant or crash in server log" test "$(grep -c 'INVARIANT\|terminated by signal' "$LOG")" == 0
