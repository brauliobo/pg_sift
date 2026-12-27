#!/usr/bin/env bash
# Wave 15: post-base-REINDEX derived rebuild prioritization and parallel aux_workers:
#   1. After REINDEX INDEX CONCURRENTLY on a multi-part base sift_col index,
#      sift_preagg indexes in state=building are prioritized ahead of sift_scope
#      even when sift_scope was created earlier (lower OID) and sift.max_derived_workers = 1.
#   2. Both sift_preagg and sift_scope engage parallel aux_workers during state=building
#      async derived rebuilds when max_parallel_maintenance_workers > 0.
#   3. Setting max_parallel_maintenance_workers = 0 falls back cleanly to serial rebuilds
#      with zero parallel launches while preserving prioritization and exact SQL parity.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then
	echo '1..0 # SKIP needs Format 2 and pg_sift_test'
	exit 0
fi

plan 14

node_init w15 1 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.test_create_format1 = off
sift.async_maintenance = on
sift.max_maint_workers = 2
sift.max_derived_workers = 1
sift.maintenance_naptime = 100
sift.derived_refresh_delay = '300ms'
max_worker_processes = 12
max_parallel_workers = 6
max_parallel_maintenance_workers = 2
max_parallel_workers_per_gather = 0
maintenance_work_mem = '32MB'
log_min_messages = debug1"
node_start w15 || bail "start failed"
D=$(dir w15)
LOG="$D/postgres.log"

sql w15 "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "extension setup failed"

# Create base table, multi-part sift_col index, and derived indexes.
# Create facts_scope FIRST (lower OID) so FIFO/OID order would otherwise run it before preaggs.
node_psql w15 <<'SQL' >/dev/null || bail "fixture setup failed"
SET TimeZone = 'UTC';
SET jit = off;
SET sift.async_maintenance = off;
SET maintenance_work_mem = '16MB';
SET sift.test_limits = 'f2_granule_rows=64';

CREATE TABLE members (
	member_id int NOT NULL,
	grp_id int NOT NULL,
	PRIMARY KEY (member_id, grp_id)
) WITH (autovacuum_enabled = false);
INSERT INTO members SELECT m, 1 + ((m - 1) % 16) FROM generate_series(1, 128) m;

CREATE TABLE facts (
	id int NOT NULL,
	member_id int NOT NULL,
	day date NOT NULL,
	cat int NOT NULL,
	val int NOT NULL
) WITH (autovacuum_enabled = false);

CREATE INDEX facts_base ON facts USING sift_col (id, member_id, day, cat, val)
	WITH (key_order = 'member_id, day', preagg = 'off', track_changes = 'ctid');
SELECT sift._test_f2_split_many('facts_base', 1, NULL, 7, 16);

INSERT INTO facts
SELECT i, 1 + ((i * 19) % 128), date '2025-01-01' + (i % 60), i % 12, (i % 50) + 1
FROM generate_series(1, 16384) i;
VACUUM (FREEZE, ANALYZE) facts, members;

CREATE INDEX facts_scope ON facts USING sift_scope (member_id, day)
	WITH (base = 'facts_base', pairs = 'members(member_id, grp_id)', dims = 'cat', measures = 'val', refresh = 'async');
CREATE INDEX facts_preagg_part ON facts USING sift_preagg (cat) INCLUDE (val)
	WITH (base = 'facts_base', granularity = 'part', refresh = 'async');
CREATE INDEX facts_preagg_gran ON facts USING sift_preagg (day, cat) INCLUDE (val)
	WITH (base = 'facts_base', granularity = 'granule', refresh = 'async');
SQL

nparts=$(sql w15 "SELECT count(*) FROM sift.parts('facts_base')")
check "base sift_col has multiple parts (got $nparts)" test "${nparts:-0}" -ge 6

scope_oid=$(sql w15 "SELECT 'facts_scope'::regclass::oid")
pa_part_oid=$(sql w15 "SELECT 'facts_preagg_part'::regclass::oid")
pa_gran_oid=$(sql w15 "SELECT 'facts_preagg_gran'::regclass::oid")

drained() {
	[[ $(sql w15 "SELECT NOT EXISTS (SELECT FROM sift_internal.maint_queue())
		AND (SELECT count(*) FROM (VALUES ('facts_scope'), ('facts_preagg_part'), ('facts_preagg_gran')) v(n)
		     CROSS JOIN LATERAL sift.status(v.n) s WHERE s.state = 'ready' AND s.maint_failures = 0) = 3") == t ]]
}

# Run REINDEX INDEX CONCURRENTLY with async maintenance enabled (prod flow).
# derived_refresh_delay = 300ms ensures all 3 derived rebuilds are queued together
# before the single derived worker claims its first job.
run_base_reindex_round() {
	local label=$1
	ROUND_OFFSET=$(wc -l <"$LOG")
	sql w15 "REINDEX INDEX CONCURRENTLY facts_base" >/dev/null || bail "$label reindex failed"
	check "$label all 3 derived indexes rebuild to ready with 0 failures" wait_for drained 60
}

# Check that both preagg indexes were claimed before scope_oid in log lines after ROUND_OFFSET.
preagg_before_scope() {
	tail -n "+$((ROUND_OFFSET + 1))" "$LOG" | awk -v sc="$scope_oid" -v p1="$pa_part_oid" -v p2="$pa_gran_oid" '
		/sift derived claim=/ {
			if (!match($0, /sift derived claim=[0-9]+/)) next
			cid = substr($0, RSTART + 19, RLENGTH - 19)
			n++
			if (cid == p1 && first_p1 == 0) first_p1 = n
			if (cid == p2 && first_p2 == 0) first_p2 = n
			if (cid == sc && first_sc == 0) first_sc = n
		}
		END {
			exit !(first_p1 > 0 && first_p2 > 0 && first_sc > 0 && first_p1 < first_sc && first_p2 < first_sc)
		}'
}

verify_parity() {
	local label=$1 diff_pa diff_sc
	diff_pa=$(node_psql w15 <<'SQL'
SET jit = off;
SET sift.enable_agg = off; SET sift.enable_scan = off; SET sift.enable_col_scan = off;
CREATE TEMP TABLE exp AS SELECT cat, count(*), sum(val) FROM facts GROUP BY cat;
SET sift.enable_agg = on; SET sift.enable_scan = on; SET sift.enable_col_scan = on; SET sift.agg_force = on;
SELECT count(*) FROM ((SELECT cat, count(*), sum(val) FROM facts GROUP BY cat) EXCEPT ALL TABLE exp) d;
SQL
	) || bail "$label preagg parity query failed"
	diff_sc=$(node_psql w15 <<'SQL'
SET jit = off;
SET sift.enable_agg = off; SET sift.enable_scan = off; SET sift.enable_col_scan = off;
CREATE TEMP TABLE exp AS SELECT cat, count(*), sum(val) FROM facts WHERE member_id IN (SELECT member_id FROM members WHERE grp_id = 3) GROUP BY cat;
SET sift.enable_agg = on; SET sift.enable_scan = on; SET sift.enable_col_scan = on;
SELECT count(*) FROM ((SELECT cat, count(*), sum(val) FROM facts WHERE member_id IN (SELECT member_id FROM members WHERE grp_id = 3) GROUP BY cat) EXCEPT ALL TABLE exp) d;
SQL
	) || bail "$label scope parity query failed"
	check "$label preagg and scope answers match stock PostgreSQL" test "$diff_pa|$diff_sc" = "0|0"
}

# Round 1: Parallel (max_parallel_maintenance_workers = 2)
run_base_reindex_round "parallel"
check "parallel: preagg indexes are prioritized ahead of sift_scope" preagg_before_scope
check "parallel: sift_preagg_part used parallel aux_workers" grep -qE 'building sift_preagg index "facts_preagg_part" with [1-9][0-9]* parallel workers' <(tail -n "+$((ROUND_OFFSET + 1))" "$LOG")
check "parallel: sift_preagg_gran used parallel aux_workers" grep -qE 'building sift_preagg index "facts_preagg_gran" with [1-9][0-9]* parallel workers' <(tail -n "+$((ROUND_OFFSET + 1))" "$LOG")
check "parallel: sift_scope used parallel aux_workers" grep -qE 'building sift_scope index "facts_scope" with [1-9][0-9]* parallel workers' <(tail -n "+$((ROUND_OFFSET + 1))" "$LOG")
check "parallel: all derived indexes pass sift.check" test "$(sql w15 "SELECT (SELECT count(*) FROM sift.check('facts_scope', true)) + (SELECT count(*) FROM sift.check('facts_preagg_part', true)) + (SELECT count(*) FROM sift.check('facts_preagg_gran', true))")" = "0"
verify_parity "parallel"

# Round 2: Serial fallback (max_parallel_maintenance_workers = 0)
sql w15 "ALTER SYSTEM SET max_parallel_maintenance_workers = 0" "SELECT pg_reload_conf()" >/dev/null || bail "disable parallel failed"
wait_for "[[ \$(sql w15 'SHOW max_parallel_maintenance_workers') == 0 ]]" 15 || bail "parallel=0 reload timed out"

run_base_reindex_round "serial"
check "serial: preagg indexes are still prioritized ahead of sift_scope" preagg_before_scope
par_launches=$(tail -n "+$((ROUND_OFFSET + 1))" "$LOG" | grep -cE 'sift test: launched [1-9][0-9]* PG parallel helpers' || true)
check "serial: zero parallel helpers launched when max_parallel_maintenance_workers = 0 (got $par_launches)" test "$par_launches" = "0"
check "serial: all derived indexes pass sift.check" test "$(sql w15 "SELECT (SELECT count(*) FROM sift.check('facts_scope', true)) + (SELECT count(*) FROM sift.check('facts_preagg_part', true)) + (SELECT count(*) FROM sift.check('facts_preagg_gran', true))")" = "0"
verify_parity "serial"

check "no errors or invariant failures in server log" test "$(grep -Ec 'ERROR:|SIFT_INVARIANT|invariant failed' "$LOG" || true)" = "0"
node_stop w15
finish
