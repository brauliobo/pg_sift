#!/usr/bin/env bash
# tap: pooled
# The second pass of CREATE INDEX CONCURRENTLY of a scope index sorts the rows it replicates through temporary files, so the index keeps only the segments it ends with (the blocks of intermediate runs, and of the
# scope segments of the first pass that the second replaces, stayed in the file until a VACUUM), and no temporary file outlives the statement, whether it ends, fails, is cancelled or its backend is terminated.
. "${SIFT_REPO:?}/test/t/lib/common.bash"
plan 8

node_init ct 57 "autovacuum = off
sift.test_create_format1 = on
sift.async_maintenance = off
temp_file_limit = -1"
node_start ct || bail "start failed"
sql ct "CREATE EXTENSION pg_sift" \
	"CREATE TABLE tenant_scope (dim_a_id int NOT NULL, tenant_id int NOT NULL, PRIMARY KEY (dim_a_id, tenant_id))" \
	"INSERT INTO tenant_scope SELECT m, 1 + (m * 31 + j * 13) % 40 FROM generate_series(1, 1200) m, generate_series(0, 2) j" \
	"CREATE TABLE events (id bigint PRIMARY KEY, dim_a_id int, created_at timestamptz, kind int NOT NULL, value_num int NOT NULL, region text, name text)" \
	"INSERT INTO events SELECT i, 1 + ((i::bigint * 7919) % 1200)::int, timestamptz '2026-01-01' + (i % 100000) * interval '1 minute', i % 7, i % 1000, 'r' || i % 40, 'name-' || i % 5000 FROM generate_series(1, 20000) i" \
	"ANALYZE" >/dev/null || bail "setup failed"

COLS="id, dim_a_id, created_at, kind, value_num, region, name"
SCOPE="scope = 'tenant_id: dim_a_id -> tenant_scope(dim_a_id, tenant_id)'"
MEM="SET maintenance_work_mem = '512kB'"
tmpfiles() { sql ct "SELECT count(*) FROM pg_ls_tmpdir()" | tail -n 1; }
size() { sql ct "SELECT pg_relation_size('$1')" | tail -n 1; }
cic() { sql ct "$MEM" "$@" "CREATE INDEX CONCURRENTLY ev_cc ON events USING sift_col ($COLS) WITH ($SCOPE)"; }
GATE=45119
backend() { sql ct "SELECT pid FROM pg_locks WHERE locktype = 'advisory' AND classid = 0 AND objid = $GATE AND objsubid = 1 AND NOT granted"; }
interrupt_cic() {
	local signal=$1 pid
	sess_open ct gate
	sess_say gate "SELECT pg_advisory_lock($GATE); \echo held"
	wait_for "grep -q '^held$' $(dir ct)/gate.out" 60 || bail "the controller did not hold the gate"
	PGOPTIONS="-c maintenance_work_mem=512kB -c sift.test_phase_gate=$((GATE - 19))" \
		psql -X -q -h "$(node_sock ct)" -p "$(port ct)" -U postgres -d "$(node_db ct)" \
		-c "CREATE INDEX CONCURRENTLY ev_cc ON events USING sift_col ($COLS) WITH ($SCOPE)" >"$(dir ct)/cic.out" 2>&1 &
	pid=$!
	wait_for '[[ -n $(backend) ]]' 60 || bail "the build did not reach the spill gate"
	[[ $(tmpfiles) -gt 0 ]] || bail "the gate was reached without a temporary file"
	sql ct "SELECT pg_${signal}_backend($(backend))" | grep -qx t || bail "the build could not be interrupted"
	if wait "$pid"; then bail "the interrupted build completed"; fi
	sess_close gate
}

cic >/dev/null
live=$(sql ct "SELECT sum(bytes) FROM sift.col_segments('ev_cc')" | tail -n 1)
file=$(size ev_cc)
out="file $file live segments $live"
check "the file of the concurrent build holds the segments it ends with (within 10%)" test "$file" -le $((live * 11 / 10))
check "no temporary file is left after it" test "$(tmpfiles)" == 0
sql ct "DROP INDEX ev_cc" >/dev/null

out=$(cic "SET temp_file_limit = '128kB'" 2>&1)
check "a temporary disk too small for the sort fails the statement" grep -qE 'temporary file size exceeds "?temp_file_limit' <<<"$out"
check "... and no temporary file is left" test "$(tmpfiles)" == 0
sql ct "DROP INDEX IF EXISTS ev_cc" >/dev/null

interrupt_cic cancel
sql ct "DROP INDEX IF EXISTS ev_cc" >/dev/null
check "a cancelled build leaves no temporary file" test "$(tmpfiles)" == 0

interrupt_cic terminate
check "a terminated build leaves no temporary file" test "$(tmpfiles)" == 0
sql ct "DROP INDEX IF EXISTS ev_cc" >/dev/null
cic >/dev/null
check "the next concurrent build is sound" test "$(sql ct "SELECT count(*) FROM sift.col_scope_verify('ev_cc', 100) WHERE problem <> 'unverified'" | tail -n 1)" == 0
check "... and holds every row of the table" sql ct "SELECT sift.col_verify('ev_cc', true)"

finish
