#!/usr/bin/env bash
# Format 2.0 parallel full scope refresh + non-parallel bgworker compute-pool test (< 8s):
#   1. Multi-part scoped sift_col index undergoing full scope rebuild via both
#      sift._test_f2_scope_refresh() and VACUUM with max_parallel_maintenance_workers = 2:
#      asserts parallel >= 1 and workers >= 1 via sift._test_f2_scope_info(), exact 0
#      EXCEPT ALL diffs vs PG SeqScan, sift.check(..., true) = 0, and
#      sift.col_scope_verify(..., 12) = 0.
#   2. Async background maintenance worker (sift.async_maintenance = on) executing a
#      multi-part full scope refresh (unlocking both build_par.c and core/par/pool.c in
#      non-parallel B_BG_WORKER) followed by clean pg_ctl -m fast stop (zero hanging
#      pthreads, zero leaks, zero log errors/warnings/crashes).
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP Format 2 only'; exit 0; fi
[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }

plan 15
node_init srp 1 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.async_maintenance = off
sift.maintenance_naptime = 100
sift.test_create_format1 = off
max_worker_processes = 12
max_parallel_workers = 8
max_parallel_maintenance_workers = 2
max_parallel_workers_per_gather = 2
maintenance_work_mem = '64MB'"
node_start srp || bail "start failed"
D=$(dir srp)

psql_fresh() {
	PGOPTIONS="-c client_min_messages=warning" psql -X -At -q -v ON_ERROR_STOP=1 \
		-h "$(node_sock srp)" -p "$(port srp)" -U postgres -d "$(node_db srp)" "$@"
}

sql srp "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "extension failed"

# Seed multi-month, multi-group scoped fixture (64 groups, 256 entities, 36 months,
# DUAL_EXCL deleted_at, multi-dim kind_id + metric so packed summary exceeds 2 x 64 KiB
# sub-chunks and exercises core/par/pool.c in pack_par.c as well as build_par.c).
psql_fresh <<'SQL' >/dev/null || bail "fixture setup failed"
SET TimeZone = 'UTC';
SET jit = off;
SET maintenance_work_mem = '32MB';
SET max_parallel_maintenance_workers = 0;
SET sift.test_limits = 'f2_granule_rows=512';

CREATE TABLE entity_groups (
	entity_id int NOT NULL,
	group_id int NOT NULL,
	PRIMARY KEY (entity_id, group_id)
) WITH (autovacuum_enabled = false);

INSERT INTO entity_groups
SELECT e, 1 + ((e - 1) * 64) / 256 FROM generate_series(1, 256) e;

CREATE TABLE facts (
	id int NOT NULL,
	entity_id int NOT NULL,
	event_date timestamptz NOT NULL,
	deleted_at timestamptz,
	kind_id int2 NOT NULL,
	metric float8 NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO facts
SELECT
	i,
	1 + ((i * 131) % 256),
	timestamptz '2023-01-01 00:00:00+00' + ((i % 1080) * interval '1 day') + ((i % 86400) * interval '1 second'),
	CASE WHEN i % 23 = 0 THEN timestamptz '2026-01-01 00:00:00+00' ELSE NULL END,
	(i % 4)::int2,
	((i % 32) + 1) * 0.5
FROM generate_series(1, 4000) i;

CREATE INDEX facts_idx ON facts
	USING sift_col (id, entity_id, event_date, deleted_at, kind_id, metric)
	WITH (
		key_order = 'entity_id, event_date',
		track_changes = 'ctid',
		scope = 'group_id: entity_id -> entity_groups(entity_id, group_id)'
	);

VACUUM (FREEZE, ANALYZE) facts, entity_groups;
SQL

verify_parity() {
	local label=$1 diff_cnt plan_ok
	# Exact EXCEPT ALL differential parity: Sift Scope Summary vs PG SeqScan
	diff_cnt=$(psql_fresh <<'SQL'
SET TimeZone = 'UTC';
SET jit = off;
SET max_parallel_workers_per_gather = 0;

SET sift.enable_agg = on;
CREATE TEMP TABLE got_all AS
SELECT g.group_id, count(*) AS c, round(sum(f.metric)::numeric, 2) AS s
FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id
WHERE g.group_id IN (1, 7, 19, 33, 48, 64)
GROUP BY g.group_id;

CREATE TEMP TABLE got_live AS
SELECT g.group_id, date_trunc('month', f.event_date) AS mo, count(*) AS c, round(sum(f.metric)::numeric, 2) AS s
FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id
WHERE g.group_id IN (1, 15, 42) AND f.deleted_at IS NULL
GROUP BY g.group_id, 2;

SET sift.enable_agg = off;
SET sift.enable_col_scan = off;
SET enable_indexscan = off;
SET enable_bitmapscan = off;
SET enable_indexonlyscan = off;

CREATE TEMP TABLE want_all AS
SELECT g.group_id, count(*) AS c, round(sum(f.metric)::numeric, 2) AS s
FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id
WHERE g.group_id IN (1, 7, 19, 33, 48, 64)
GROUP BY g.group_id;

CREATE TEMP TABLE want_live AS
SELECT g.group_id, date_trunc('month', f.event_date) AS mo, count(*) AS c, round(sum(f.metric)::numeric, 2) AS s
FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id
WHERE g.group_id IN (1, 15, 42) AND f.deleted_at IS NULL
GROUP BY g.group_id, 2;

SELECT
	(SELECT count(*) FROM (TABLE got_all EXCEPT ALL TABLE want_all) x) +
	(SELECT count(*) FROM (TABLE want_all EXCEPT ALL TABLE got_all) y) +
	(SELECT count(*) FROM (TABLE got_live EXCEPT ALL TABLE want_live) z) +
	(SELECT count(*) FROM (TABLE want_live EXCEPT ALL TABLE got_live) w);
SQL
)
	plan_ok=$(psql_fresh <<'SQL'
SET TimeZone = 'UTC';
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET sift.enable_agg = on;
DO $$
DECLARE j jsonb;
BEGIN
	EXECUTE $q$EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, FORMAT JSON)
		SELECT g.group_id, count(*), sum(f.metric)
		FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id
		WHERE g.group_id = 1 AND f.deleted_at IS NULL
		GROUP BY g.group_id$q$ INTO j;
	IF NOT (jsonb_path_exists(j, '$.**."Custom Plan Provider" ? (@ == "Sift Scope Summary")')
		AND NOT jsonb_path_exists(j, '$.**."Scope Fallback"')) THEN
		RAISE EXCEPTION 'expected Sift Scope Summary without fallback: %', j;
	END IF;
END $$;
SELECT 'ok';
SQL
)
	check "$label: 0 EXCEPT ALL diffs vs PG SeqScan and Sift Scope Summary active (diff=${diff_cnt:-err} plan=${plan_ok:-err})" \
		test "${diff_cnt:-1}" = "0" -a "${plan_ok:-}" = "ok"
}

insert_batch() {
	local base=$1 count=$2
	psql_fresh <<SQL >/dev/null || bail "insert_batch $base failed"
SET sift.test_limits = 'f2_granule_rows=512';
INSERT INTO facts
SELECT
	$base + i,
	1 + ((($base + i) * 131) % 256),
	timestamptz '2023-01-01 00:00:00+00' + ((($base + i) % 1080) * interval '1 day') + ((($base + i) % 86400) * interval '1 second'),
	CASE WHEN ($base + i) % 23 = 0 THEN timestamptz '2026-01-01 00:00:00+00' ELSE NULL END,
	(($base + i) % 4)::int2,
	((($base + i) % 32) + 1) * 0.5
FROM generate_series(1, $count) i;
SELECT sift.promote('facts_idx');
SQL
}

# ============================================================================
# Part 1a: Full scope rebuild via sift._test_f2_scope_refresh() in parallel
# ============================================================================
# Add 3 promoted batches (9,000 rows > 4,000 kept) + 1 pair edit (so sift_f2s_due
# is DUE instead of overlay-skipped) -> >= 4 parts & rebuild_smaller() = true.
insert_batch 10000 3000
insert_batch 20000 3000
insert_batch 30000 3000
sql srp "INSERT INTO entity_groups VALUES (258, 1) ON CONFLICT DO NOTHING" >/dev/null || bail "part 1a pair edit failed"

info_refresh=$(psql_fresh <<'SQL'
SET max_parallel_maintenance_workers = 2;
SET max_parallel_workers = 8;
SET maintenance_work_mem = '64MB';
SET sift.test_limits = 'f2_granule_rows=512';
SELECT 'REFRESHED:' || sift._test_f2_scope_refresh('facts_idx');
SELECT 'INFO:' || sift._test_f2_scope_info('facts_idx', 0);
SQL
)
ref_n=$(sed -n 's/^REFRESHED://p' <<<"$info_refresh" | tail -n 1)
info_line=$(sed -n 's/^INFO://p' <<<"$info_refresh" | tail -n 1)
rf_full=$(sed -n 's/.*refreshes=\([0-9]*\)\/.*/\1/p' <<<"$info_line")
rf_parts=$(sed -n 's/.*parts=\([0-9]*\).*/\1/p' <<<"$info_line")
rf_par=$(sed -n 's/.*parallel=\([0-9]*\).*/\1/p' <<<"$info_line")
rf_workers=$(sed -n 's/.*workers=\([0-9]*\).*/\1/p' <<<"$info_line")
diag "Part 1a (_test_f2_scope_refresh): refreshed=$ref_n parts=$rf_parts full=$rf_full parallel=$rf_par workers=$rf_workers"

check "Part 1a: _test_f2_scope_refresh did full parallel rebuild (full=${rf_full:-0} parts=${rf_parts:-0} parallel=${rf_par:-0} workers=${rf_workers:-0})" \
	test "${ref_n:-0}" -ge 1 -a "${rf_full:-0}" -ge 1 -a "${rf_parts:-0}" -ge 2 -a "${rf_par:-0}" -ge 1 -a "${rf_workers:-0}" -ge 1
verify_parity "Part 1a"
check "Part 1a: sift.check('facts_idx', true) = 0" \
	test "$(sql srp "SELECT count(*) FROM sift.check('facts_idx', true)")" = "0"
check "Part 1a: sift.col_scope_verify('facts_idx', 12) = 0" \
	test "$(sql srp "SELECT count(*) FROM sift.col_scope_verify('facts_idx', 12)")" = "0"

# ============================================================================
# Part 1b: Full scope rebuild via VACUUM in parallel
# ============================================================================
# Insert 20,000 rows (> 13,000 kept) without calling sift.promote() so the rows
# stay in the L0 slab until VACUUM flushes them and runs rebuild_full() itself
# across the resulting multi-part index.
psql_fresh <<'SQL' >/dev/null || bail "part 1b insert failed"
SET sift.test_limits = 'f2_granule_rows=512';
INSERT INTO facts
SELECT
	40000 + i,
	1 + (((40000 + i) * 131) % 256),
	timestamptz '2023-01-01 00:00:00+00' + (((40000 + i) % 1080) * interval '1 day') + (((40000 + i) % 86400) * interval '1 second'),
	CASE WHEN (40000 + i) % 23 = 0 THEN timestamptz '2026-01-01 00:00:00+00' ELSE NULL END,
	((40000 + i) % 4)::int2,
	(((40000 + i) % 32) + 1) * 0.5
FROM generate_series(1, 20000) i;
INSERT INTO entity_groups VALUES (259, 2) ON CONFLICT DO NOTHING;
SQL

info_vac=$(psql_fresh <<'SQL'
SET max_parallel_maintenance_workers = 2;
SET max_parallel_workers = 8;
SET maintenance_work_mem = '64MB';
SET sift.test_limits = 'f2_granule_rows=512';
VACUUM facts;
SELECT 'INFO:' || sift._test_f2_scope_info('facts_idx', 0);
SQL
)
vac_line=$(sed -n 's/^INFO://p' <<<"$info_vac" | tail -n 1)
vac_full=$(sed -n 's/.*refreshes=\([0-9]*\)\/.*/\1/p' <<<"$vac_line")
vac_parts=$(sed -n 's/.*parts=\([0-9]*\).*/\1/p' <<<"$vac_line")
vac_par=$(sed -n 's/.*parallel=\([0-9]*\).*/\1/p' <<<"$vac_line")
vac_workers=$(sed -n 's/.*workers=\([0-9]*\).*/\1/p' <<<"$vac_line")
diag "Part 1b (VACUUM): parts=$vac_parts full=$vac_full parallel=$vac_par workers=$vac_workers"

check "Part 1b: VACUUM did full parallel rebuild (full=${vac_full:-0} parts=${vac_parts:-0} parallel=${vac_par:-0} workers=${vac_workers:-0})" \
	test "${vac_full:-0}" -ge 1 -a "${vac_parts:-0}" -ge 2 -a "${vac_par:-0}" -ge 1 -a "${vac_workers:-0}" -ge 1
verify_parity "Part 1b"
check "Part 1b: sift.check('facts_idx', true) = 0" \
	test "$(sql srp "SELECT count(*) FROM sift.check('facts_idx', true)")" = "0"
check "Part 1b: sift.col_scope_verify('facts_idx', 12) = 0" \
	test "$(sql srp "SELECT count(*) FROM sift.col_scope_verify('facts_idx', 12)")" = "0"

# ============================================================================
# Part 2: Async bgworker (sift.async_maintenance = on) scope refresh + shutdown
# ============================================================================
sql srp "ALTER SYSTEM SET sift.async_maintenance = on" "SELECT pg_reload_conf()" >/dev/null || bail "enable async_maintenance failed"
wait_for "[[ \$(sql srp 'SHOW sift.async_maintenance') == on ]]" 15 || bail "async_maintenance reload timed out"

# Add 2 promoted batches (32,000 rows > 29,000 kept) + pair edit so bgworker executes a full
# multi-part scope refresh (using both build_par.c and core/par/pool.c in B_BG_WORKER).
insert_batch 100000 16000
insert_batch 120000 16000
sql srp "INSERT INTO entity_groups VALUES (257, 1) ON CONFLICT DO NOTHING" \
	"DELETE FROM entity_groups WHERE entity_id = 256 AND group_id = 64" >/dev/null || bail "pair edit failed"

# Trigger SIFT_MK_SCOPE_REFRESH via a scope-reading query (cur.c:refresh_for_edits).
sql srp "SET sift.enable_agg = on; SELECT count(*) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 1" >/dev/null || bail "trigger query failed"

wait_for "[[ \$(sql srp \"SELECT sift._test_f2_scope_current('facts_idx', 0)\") == t ]]" 30
bg_cur=$(sql srp "SELECT sift._test_f2_scope_current('facts_idx', 0)")
bg_info=$(sql srp "SELECT sift._test_f2_scope_info('facts_idx', 0)")
diag "Part 2 (bgworker): current=$bg_cur info=$bg_info"

check "Part 2: async maintenance bgworker refreshed scope to current" test "$bg_cur" = "t"
verify_parity "Part 2"
check "Part 2: sift.check('facts_idx', true) = 0 after bgworker refresh" \
	test "$(sql srp "SELECT count(*) FROM sift.check('facts_idx', true)")" = "0"
check "Part 2: sift.col_scope_verify('facts_idx', 12) = 0 after bgworker refresh" \
	test "$(sql srp "SELECT count(*) FROM sift.col_scope_verify('facts_idx', 12)")" = "0"

# Clean cluster shutdown while bgworker pool threads may still be warm (< 45s idle TTL).
t_stop=$SECONDS
node_stop srp
stop_rc=$?
stop_s=$((SECONDS - t_stop))
diag "Part 2: pg_ctl -m fast stop rc=$stop_rc elapsed=${stop_s}s"
check "Part 2: clean pg_ctl -m fast stop with zero hanging threads (rc=$stop_rc, ${stop_s}s)" \
	test "$stop_rc" -eq 0 -a "$stop_s" -lt 30

err_lines=$(grep -cE '^(ERROR|FATAL|PANIC|TRAP|WARNING):|ERROR:.*parallel|failed to join|AddressSanitizer|LeakSanitizer' "$D/postgres.log" || true)
check "Part 2: zero error/warning/crash lines in postgres.log (got $err_lines)" \
	test "$err_lines" -eq 0

# Ensure async_maintenance bgworker actually ran (sanity check against no-op).
bg_parts=$(sed -n 's/.*parts=\([0-9]*\).*/\1/p' <<<"$bg_info")
check "Part 2: refreshed summary covers multi-part index (parts=${bg_parts:-0} >= 2)" \
	test "${bg_parts:-0}" -ge 2

finish
