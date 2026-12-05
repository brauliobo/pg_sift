#!/usr/bin/env bash
# tap: pooled
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
# A scope index is replaced with no downtime: CREATE INDEX CONCURRENTLY of the new one takes the journal the old one made, DROP INDEX CONCURRENTLY of the old one (no CASCADE) leaves the
# journal to the new one, which keeps reading the pairs written before and after the drop exactly, and DROP INDEX CONCURRENTLY of the last one takes the journal with it.
# The index is of Format 2.0 on both runs: a Format 1 index has no scope read of its own.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 9
node_init fs 63 "autovacuum = off
sift.test_create_format1 = off"
node_start fs || bail "start failed"
sql fs "CREATE EXTENSION pg_sift_test CASCADE" \
	"CREATE TABLE tenant_scope (dim_a_id int NOT NULL, tenant_id int NOT NULL, PRIMARY KEY (dim_a_id, tenant_id))" \
	"INSERT INTO tenant_scope SELECT m, 1 + (m * 31 + j * 13) % 12 FROM generate_series(1, 400) m, generate_series(0, 3) j ON CONFLICT DO NOTHING" \
	"CREATE TABLE events (id int PRIMARY KEY, dim_a_id int, created_at timestamptz, v int)" \
	"INSERT INTO events SELECT i, 1 + i % 400, timestamptz '2026-01-01' + i * interval '1 minute', i % 10 FROM generate_series(1, 20000) i" \
	"VACUUM (FREEZE, ANALYZE) events, tenant_scope" >/dev/null || bail "setup failed"
SCOPE="scope = 'tenant_id: dim_a_id -> tenant_scope(dim_a_id, tenant_id) max_multiplicity(8)'"
READ="SELECT p.tenant_id, count(*), sum(v) FROM events e JOIN tenant_scope p ON p.dim_a_id = e.dim_a_id WHERE p.tenant_id IN (3, 12) GROUP BY 1 ORDER BY 1"
JOURNAL=tenant_scope_dim_a_id_tenant_id_sift_journal
users() { sql fs "SELECT coalesce(string_agg(objid::regclass::text, ' ' ORDER BY objid::regclass::text), '-') FROM pg_depend
	WHERE classid = 'pg_class'::regclass AND refclassid = 'pg_class'::regclass AND refobjid = to_regclass('$JOURNAL') AND deptype = 'n'"; }
journals() { sql fs "SELECT count(*) FROM pg_index i JOIN pg_class c ON c.oid = i.indexrelid WHERE i.indrelid = 'tenant_scope'::regclass AND c.relam = (SELECT oid FROM pg_am WHERE amname = 'sift_col')"; }
same() { [[ $(sql fs "$READ") == "$(sql fs "SET sift.enable_agg = off" "$READ")" ]]; }
verdict() { sql fs "EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF) $READ" | sed -n 's/^ *Scope Source: //p' | grep . || echo "no scope read"; }
edit() { sql fs "INSERT INTO tenant_scope VALUES ($1, 12) ON CONFLICT DO NOTHING" "DELETE FROM tenant_scope WHERE dim_a_id = $2 AND tenant_id = 3" \
	"UPDATE tenant_scope SET tenant_id = 12 WHERE ctid = (SELECT ctid FROM tenant_scope WHERE dim_a_id = $3 AND tenant_id <> 12 LIMIT 1)
	 AND NOT EXISTS (SELECT 1 FROM tenant_scope WHERE dim_a_id = $3 AND tenant_id = 12)" >/dev/null || bail "edit failed"; }

sql fs "CREATE INDEX old_scope_idx ON events USING sift_col (id, dim_a_id, created_at, v) WITH ($SCOPE)" >/dev/null || bail "old_scope_idx failed"
check "the first scope index makes the journal and depends on it ($(users))" test "$(users)" == "old_scope_idx"
edit 1 2 5
sql fs "CREATE INDEX CONCURRENTLY new_scope_idx ON events USING sift_col (id, dim_a_id, created_at, v) WITH ($SCOPE)" >/dev/null || bail "new_scope_idx failed"
check "the concurrent build of the new index takes the same journal ($(users))" test "$(users)" == "new_scope_idx old_scope_idx" -a "$(journals)" == 1
edit 7 8 11

# writers of the pairs keep going while the old index is dropped concurrently
{ for i in $(seq 20 60); do echo "INSERT INTO tenant_scope VALUES ($i, 12) ON CONFLICT DO NOTHING;"; echo "DELETE FROM tenant_scope WHERE dim_a_id = $((i + 100)) AND tenant_id = 3;"; done; } | sql fs >/dev/null 2>&1 &
WRITER=$!
dropped=$(sql fs "DROP INDEX CONCURRENTLY old_scope_idx" 2>&1)
wait "$WRITER"
check "DROP INDEX CONCURRENTLY of the old index needs no CASCADE ($dropped)" test -z "$dropped"
check "the journal stays for the new index ($(users))" test "$(users)" == "new_scope_idx"
edit 13 14 17
track_seal fs new_scope_idx
check "the new index reads the pairs written before and after the drop from its summary ($(verdict))" test "$(verdict)" != "no scope read"
check "the read is the join's" same
check "the new index verifies" test -z "$(sql fs "SELECT sift.col_verify('new_scope_idx', true)" 2>&1)"
dropped=$(sql fs "DROP INDEX CONCURRENTLY new_scope_idx" 2>&1)
check "DROP INDEX CONCURRENTLY of the last scope index ($dropped)" test -z "$dropped"
check "the journal goes with the last scope index ($(journals) left)" test "$(journals)" == 0
finish
