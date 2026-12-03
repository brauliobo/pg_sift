#!/usr/bin/env bash
# The update to 6.0 over a database whose SQL is that of the release candidate: sift.status had 44 columns (no dirty_granules, no stale_scopes) and sift.indexes read it. The update
# script drops both before it declares the function again (CREATE OR REPLACE cannot change the result row) and makes the view again; sift.health and sift.indexes answer after it.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

q() { PGOPTIONS="-c client_min_messages=warning" psql -X -At -q -v ON_ERROR_STOP=1 -h "$(dir rc)/sock" -p "$(port rc)" -U postgres -d rc "${@/#/--command=}"; }

RC_COLUMNS="relation regclass, table_name regclass, am text, format_major int2, format_minor int2, format_note text, state text, quarantined bool, quarantine_reason text,
	live_rows int8, dead_rows int8, dirty_rows int8, dead_pct numeric(5,2), size_bytes int8, heap_bytes int8, b_per_row numeric(8,2), compression_ratio numeric(6,2), util_pct numeric(5,2),
	data_bytes int8, meta_bytes int8, scope_bytes int8, skip_bytes int8, free_bytes int8, reusable_bytes int8, slack_bytes int8,
	partitions int4, l0_slabs int4, l0_parts int4, l1_parts int4, l2_parts int4, hot_parts int4, cold_parts int4, granules int8, scopes int2, vblocks_left int8,
	maint_running bool, maint_due text, maint_failures int4, last_maint_at timestamptz, last_shrink_at timestamptz, shrink_blocked_by text,
	shm_manifest_cached bool, shm_manifest_bytes int8, shm_hit_pct numeric(5,2)"

plan 7
node_init rc 26
node_start rc || bail "start failed"
psql -X -q -h "$(dir rc)/sock" -p "$(port rc)" -U postgres -d postgres -c "CREATE DATABASE rc" >/dev/null || bail "database setup failed"

q "CREATE EXTENSION pg_sift VERSION '5.1'" >/dev/null || bail "5.1 install failed"
q "ALTER EXTENSION pg_sift DROP VIEW sift.indexes" "DROP VIEW sift.indexes" \
	"CREATE FUNCTION sift.status(rel regclass DEFAULT NULL) RETURNS TABLE ($RC_COLUMNS) AS 'pg_sift', 'sift_status' LANGUAGE C STABLE" \
	"CREATE VIEW sift.indexes AS SELECT relation, am AS kind, table_name AS \"table\", size_bytes AS bytes FROM sift.status()" \
	"ALTER EXTENSION pg_sift ADD FUNCTION sift.status(regclass)" "ALTER EXTENSION pg_sift ADD VIEW sift.indexes" >/dev/null || bail "release candidate setup failed"
q "CREATE TABLE ev (id int, grp int)" "INSERT INTO ev SELECT i, i % 5 FROM generate_series(1, 2000) i" "CREATE INDEX ev_col ON ev USING sift_col (id, grp)" >/dev/null || bail "table setup failed"
check "the release candidate shape has 44 columns" test "$(q "SELECT cardinality(proallargtypes) - 1 FROM pg_proc WHERE oid = 'sift.status(regclass)'::regprocedure")" == 44
check "the release candidate sift.status answers on the 6.0 library" test "$(q "SELECT state FROM sift.status('ev_col')")" == ready

out=$(q "ALTER EXTENSION pg_sift UPDATE TO '6.0'" 2>&1); rc=$?
check "the update over the release candidate SQL succeeds" test $rc -eq 0
check "sift.status has every column of 6.0" test "$(q "SELECT proargnames[cardinality(proargnames)] FROM pg_proc WHERE oid = 'sift.status(regclass)'::regprocedure")" == stale_scopes
check "sift.indexes is made again as a member of the extension" test "$(q "SELECT count(*) FROM pg_depend WHERE objid = 'sift.indexes'::regclass AND refclassid = 'pg_extension'::regclass AND deptype = 'e'")" == 1
check "sift.indexes reads the new sift.status" test "$(q "SELECT kind || ':' || health FROM sift.indexes WHERE relation = 'ev_col'::regclass")" == sift_col:ok
check "sift.health answers after the update" test "$(q "SELECT count(*) FROM sift.health('ev_col') WHERE severity = 'error'")" == 0

finish
