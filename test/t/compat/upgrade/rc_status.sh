#!/usr/bin/env bash
# The update to 6.0 over a database whose SQL is that of the release candidate: sift.status had 44 columns (no dirty_granules, no stale_scopes) and sift.indexes read it. The update
# script drops both before it declares the function again (CREATE OR REPLACE cannot change the result row) and makes the view again; sift.health and sift.indexes answer after it. The same holds
# for sift_internal.maint_queue and sift.activity without last_skip and last_sqlstate, and for sift.index_size_breakdown without exact, whose overload goes.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

q() { PGOPTIONS="-c client_min_messages=warning" psql -X -At -q -v ON_ERROR_STOP=1 -h "$(dir rc)/sock" -p "$(port rc)" -U postgres -d rc "${@/#/--command=}"; }

RC_QUEUE="pid int4, relation oid, part_id int8, job text, phase text, priority int4, done int8, total int8, bytes_written int8, started_at timestamptz, queued bool"

RC_COLUMNS="relation regclass, table_name regclass, am text, format_major int2, format_minor int2, format_note text, state text, quarantined bool, quarantine_reason text,
	live_rows int8, dead_rows int8, dirty_rows int8, dead_pct numeric(5,2), size_bytes int8, heap_bytes int8, b_per_row numeric(8,2), compression_ratio numeric(6,2), util_pct numeric(5,2),
	data_bytes int8, meta_bytes int8, scope_bytes int8, skip_bytes int8, free_bytes int8, reusable_bytes int8, slack_bytes int8,
	partitions int4, l0_slabs int4, l0_parts int4, l1_parts int4, l2_parts int4, hot_parts int4, cold_parts int4, granules int8, scopes int2, vblocks_left int8,
	maint_running bool, maint_due text, maint_failures int4, last_maint_at timestamptz, last_shrink_at timestamptz, shrink_blocked_by text,
	shm_manifest_cached bool, shm_manifest_bytes int8, shm_hit_pct numeric(5,2)"

plan 10
node_init rc 26
node_start rc || bail "start failed"
psql -X -q -h "$(dir rc)/sock" -p "$(port rc)" -U postgres -d postgres -c "CREATE DATABASE rc" >/dev/null || bail "database setup failed"

q "CREATE EXTENSION pg_sift VERSION '5.1'" >/dev/null || bail "5.1 install failed"
q "ALTER EXTENSION pg_sift DROP VIEW sift.indexes" "DROP VIEW sift.indexes" \
	"CREATE FUNCTION sift.status(rel regclass DEFAULT NULL) RETURNS TABLE ($RC_COLUMNS) AS 'pg_sift', 'sift_status' LANGUAGE C STABLE" \
	"CREATE VIEW sift.indexes AS SELECT relation, am AS kind, table_name AS \"table\", size_bytes AS bytes FROM sift.status()" \
	"ALTER EXTENSION pg_sift ADD FUNCTION sift.status(regclass)" "ALTER EXTENSION pg_sift ADD VIEW sift.indexes" \
	"CREATE SCHEMA sift_internal" "ALTER EXTENSION pg_sift ADD SCHEMA sift_internal" \
	"CREATE FUNCTION sift_internal.maint_queue() RETURNS TABLE ($RC_QUEUE) AS 'pg_sift', 'sift_maint_queue' LANGUAGE C STABLE" \
	"CREATE FUNCTION sift.activity() RETURNS TABLE (kind text, pid int4) LANGUAGE sql AS 'SELECT NULL::text, pid FROM sift_internal.maint_queue()'" \
	"CREATE FUNCTION sift.index_size_breakdown(idx regclass) RETURNS TABLE (category text, bytes bigint, pct_of_total numeric, bytes_per_row numeric) AS 'pg_sift', 'sift_index_size_breakdown' LANGUAGE C STRICT STABLE" \
	"ALTER EXTENSION pg_sift ADD FUNCTION sift_internal.maint_queue()" "ALTER EXTENSION pg_sift ADD FUNCTION sift.activity()" \
	"ALTER EXTENSION pg_sift ADD FUNCTION sift.index_size_breakdown(regclass)" >/dev/null || bail "release candidate setup failed"
q "CREATE TABLE ev (id int, grp int)" "INSERT INTO ev SELECT i, i % 5 FROM generate_series(1, 2000) i" "CREATE INDEX ev_col ON ev USING sift_col (id, grp)" >/dev/null || bail "table setup failed"
check "the release candidate shape has 44 columns" test "$(q "SELECT cardinality(proallargtypes) - 1 FROM pg_proc WHERE oid = 'sift.status(regclass)'::regprocedure")" == 44
check "the release candidate sift.status answers on the 6.0 library" test "$(q "SELECT state FROM sift.status('ev_col')")" == ready
check "the release candidate maint_queue and index_size_breakdown answer on the 6.0 library" \
	test "$(q "SELECT count(*) >= 0 FROM sift.activity()" "SELECT count(*) > 0 FROM sift.index_size_breakdown('ev_col')" | tr '\n' ' ')" == "t t "

out=$(q "ALTER EXTENSION pg_sift UPDATE TO '6.0'" 2>&1); rc=$?
check "the update over the release candidate SQL succeeds" test $rc -eq 0
check "sift.status has every column of 6.0" test "$(q "SELECT proargnames[cardinality(proargnames)] FROM pg_proc WHERE oid = 'sift.status(regclass)'::regprocedure")" == struct_pending_blocks
check "sift.indexes is made again as a member of the extension" test "$(q "SELECT count(*) FROM pg_depend WHERE objid = 'sift.indexes'::regclass AND refclassid = 'pg_extension'::regclass AND deptype = 'e'")" == 1
check "sift.indexes reads the new sift.status" test "$(q "SELECT kind || ':' || health FROM sift.indexes WHERE relation = 'ev_col'::regclass")" == sift_col:ok
check "maint_queue and sift.activity have last_sqlstate" \
	test "$(q "SELECT count(*) FROM pg_proc WHERE oid IN ('sift.activity()'::regprocedure, 'sift_internal.maint_queue()'::regprocedure) AND proargnames[cardinality(proargnames)] = 'last_sqlstate'")" == 2
check "sift.index_size_breakdown has one overload, with exact" \
	test "$(q "SELECT string_agg(oid::regprocedure::text, ',') FROM pg_proc WHERE proname = 'index_size_breakdown'" "SELECT count(*) > 0 FROM sift.index_size_breakdown('ev_col')" | tr '\n' ' ')" == "sift.index_size_breakdown(regclass,boolean) t "
check "sift.health answers after the update" test "$(q "SELECT count(*) FROM sift.health('ev_col') WHERE severity = 'error'")" == 0

finish
