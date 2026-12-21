#!/usr/bin/env bash
# Verify that scope journal-overflow recovery under a tight memory budget:
#   1. Enforces the shared refresh budget before pair reconstruction and bounds
#      changed-member / dirty-pair accumulation against member_cap / pair_cap
#      on journal expiration + high-fanout pair edits.
#   2. Slices bridged diffs (base compaction + newly added parts) across quanta
#      instead of bypassing prefix slicing.
#   3. Keeps peak memory allocations of the refresh and of the summary it
#      rebuilds within budget and temp bytes bounded, preserves READY
#      state throughout, and achieves exact query parity + sift.check clean.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then
	echo '1..0 # SKIP requires Format 2 and testing functions'
	exit 0
fi

plan 15

node_init sjo 1 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.async_maintenance = off
sift.test_create_format1 = off
max_parallel_maintenance_workers = 0
max_parallel_workers_per_gather = 0
maintenance_work_mem = '2MB'
temp_file_limit = '64MB'
jit = off"
node_start sjo || bail "start server"

sql sjo "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "extension failed"

# Fixture: 8-partition sift_col base + high-fanout pair table (4096 members x 8 groups = 32768 pairs).
node_psql sjo <<'SQL' >/dev/null || bail "fixture setup failed"
SET maintenance_work_mem = '32MB';
CREATE TABLE pairs_hf (
	member_id int NOT NULL,
	group_id int NOT NULL,
	PRIMARY KEY (member_id, group_id)
) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX pairs_hf_gm ON pairs_hf (group_id, member_id);

INSERT INTO pairs_hf
SELECT m, 1 + ((m + g) % 64)
FROM generate_series(1, 4096) m
CROSS JOIN generate_series(0, 7) g;
VACUUM (FREEZE, ANALYZE) pairs_hf;

CREATE TABLE events_hf (
	id int NOT NULL,
	member_id int NOT NULL,
	ev_day date NOT NULL,
	dim1 int NOT NULL,
	val int NOT NULL,
	pad text NOT NULL
) WITH (autovacuum_enabled = false);

CREATE INDEX events_hf_col ON events_hf
	USING sift_col (id, member_id, ev_day, dim1, val, pad)
	WITH (key_order = 'member_id, ev_day', preagg = 'off', track_changes = 'ctid');
SELECT sift._test_f2_split_many('events_hf_col', 1, NULL, 7, 512) \g /dev/null

INSERT INTO events_hf
SELECT
	i,
	1 + ((i - 1) % 4096),
	DATE '2025-01-01' + ((i - 1) % 60),
	i % 4,
	(i % 23) + 1,
	md5(i::text) || md5((i * 17)::text)
FROM generate_series(1, 32768) i;
VACUUM (FREEZE, ANALYZE, INDEX_CLEANUP off) events_hf;

SELECT sift._test_f2_stage_flush('events_hf_col') \g /dev/null
SELECT count(*) FROM sift._test_f2_partitions('events_hf_col') p
WHERE p.has_slab AND sift._test_f2_slab_flush('events_hf_col', p.part_id, p.key_lo) \g /dev/null
SELECT count(*) FROM (SELECT * FROM sift._test_f2_partitions('events_hf_col') WHERE l0_parts > 0) p
CROSS JOIN LATERAL sift._test_f2_compact('events_hf_col', p.part_id, p.key_lo,
	ARRAY(SELECT part_gen FROM sift._test_f2_parts('events_hf_col', p.part_id, p.key_lo) WHERE level = 0)) c
WHERE c.done \g /dev/null

CREATE INDEX events_hf_scope ON events_hf
	USING sift_scope (member_id, ev_day)
	WITH (base = 'events_hf_col', pairs = 'pairs_hf(member_id, group_id) using pairs_hf_gm',
		  dims = 'dim1', measures = 'val', refresh = 'manual');
SQL

check "initial scope is ready" test "$(node_psql sjo -c "SELECT state FROM sift.status('events_hf_scope')")" = "ready"

# 1. Journal expiration + high-fanout pair edits + base compaction under tight 1MB budget.
#    Trim/expire the pair journal and apply >30,000 high-fanout pair edits (exceeding
#    pair_cap/member_cap under 1MB) while compacting base partitions and adding new parts.
J_PAIR=$(node_psql sjo -c "SELECT indexname FROM pg_indexes WHERE tablename = 'pairs_hf' AND indexname LIKE '%sift_journal' LIMIT 1")
temp_before=$(node_psql sjo -c "SELECT temp_bytes FROM pg_stat_database WHERE datname = current_database()")

node_psql sjo <<SQL >/dev/null || bail "overflow mutations failed"
SET maintenance_work_mem = '32MB';
-- Expire/trim the pair journal past the summary's stored stamp, then apply high-fanout edits.
SELECT sift._test_log_chan('$J_PAIR', 0) \g /dev/null
SELECT sift._test_log_chan('$J_PAIR', 3) \g /dev/null
DELETE FROM pairs_hf WHERE group_id <= 32;
INSERT INTO pairs_hf
SELECT m, 65 + ((m + g) % 32)
FROM generate_series(1, 4096) m
CROSS JOIN generate_series(0, 7) g
ON CONFLICT DO NOTHING;
VACUUM (FREEZE, ANALYZE) pairs_hf;

-- Also append new rows and compact base L0 parts so compaction + new parts coincide.
INSERT INTO events_hf
SELECT
	40000 + i,
	1 + ((i - 1) % 4096),
	DATE '2025-03-01' + ((i - 1) % 30),
	i % 4,
	(i % 19) + 1,
	md5((40000 + i)::text) || md5((40000 + i * 13)::text)
FROM generate_series(1, 8192) i;
VACUUM (FREEZE, ANALYZE, INDEX_CLEANUP off) events_hf;

SELECT sift._test_f2_stage_flush('events_hf_col') \g /dev/null
SELECT count(*) FROM sift._test_f2_partitions('events_hf_col') p
WHERE p.has_slab AND sift._test_f2_slab_flush('events_hf_col', p.part_id, p.key_lo) \g /dev/null
SELECT count(*) FROM (SELECT * FROM sift._test_f2_partitions('events_hf_col') WHERE l0_parts > 0) p
CROSS JOIN LATERAL sift._test_f2_compact('events_hf_col', p.part_id, p.key_lo,
	ARRAY(SELECT part_gen FROM sift._test_f2_parts('events_hf_col', p.part_id, p.key_lo) WHERE level = 0)) c
WHERE c.done \g /dev/null
SQL

ovf_out=$(node_psql sjo <<'SQL'
SET maintenance_work_mem = '1MB';
SELECT sift._test_mem_highwater(true) IS NULL \g /dev/null
SELECT sift._test_f2_scope_refresh_stats(true) IS NULL \g /dev/null
DO $$
DECLARE r record; st text; steps int := 0;
BEGIN
	LOOP
		steps := steps + 1;
		SELECT busy, status INTO r FROM sift.maintain('events_hf_scope');
		SELECT state INTO st FROM sift.status('events_hf_scope');
		IF st <> 'ready' THEN
			RAISE EXCEPTION 'overflow recovery dropped state to % on step %', st, steps;
		END IF;
		EXIT WHEN r.status = 'done' OR steps >= 30;
	END LOOP;
	PERFORM set_config('sjo.steps', steps::text, false);
	PERFORM set_config('sjo.status', r.status, false);
END $$;
SELECT 'ovf',
	current_setting('sjo.status'),
	GREATEST(current_setting('sjo.steps')::int,
		coalesce((SELECT max(begins) FROM sift._test_mem_highwater(false)
		          WHERE scope = 'scope_refresh' AND begins > 0), 0)),
	(SELECT state FROM sift.status('events_hf_scope')),
	(SELECT count(*) FROM sift.check('events_hf_scope', true)),
	coalesce((SELECT max(peak) FROM sift._test_mem_highwater(false)
	          WHERE scope = 'scope_refresh' AND begins > 0), 0),
	coalesce((SELECT max(budget) FROM sift._test_mem_highwater(false)
	          WHERE scope = 'scope_refresh' AND begins > 0), 0),
	coalesce((SELECT bool_and(peak <= budget) FROM sift._test_mem_highwater(false)
	          WHERE scope = 'scope_refresh' AND begins > 0), false),
	coalesce((SELECT max(peak) || '/' || max(budget) FROM sift._test_mem_highwater(false)
	          WHERE scope = 'scope_summary' AND begins > 0), 'none'),
	coalesce((SELECT bool_and(peak <= budget) FROM sift._test_mem_highwater(false)
	          WHERE scope = 'scope_summary' AND begins > 0), false);
SQL
) || bail "overflow maintain failed: $ovf_out"

IFS='|' read -r _ ovf_status ovf_steps ovf_state ovf_chk ovf_peak ovf_budget ovf_mem_ok ovf_build ovf_build_ok <<<"$ovf_out"
temp_after=$(node_psql sjo -c "SELECT temp_bytes FROM pg_stat_database WHERE datname = current_database()")
temp_delta=$(( temp_after - temp_before ))
diag "overflow recovery: status=$ovf_status steps=$ovf_steps chk=$ovf_chk peak=$ovf_peak budget=$ovf_budget temp_delta=$temp_delta"
if [[ "$ovf_chk" != "0" ]]; then
	diag "sift.check rows: $(node_psql sjo -c "SELECT * FROM sift.check('events_hf_scope', true)")"
fi

check "overflow recovery completed with status=done" test "$ovf_status" = "done"
check "overflow recovery used multi-quantum slicing (steps=$ovf_steps >= 2)" test "$ovf_steps" -ge 2
check "overflow recovery kept state ready" test "$ovf_state" = "ready"
check "overflow recovery passes sift.check with 0 errors" test "$ovf_chk" = "0"
check "overflow recovery kept peak allocations bounded (peak=$ovf_peak budget=$ovf_budget)" test "$ovf_mem_ok" = "t"
check "overflow recovery rebuilt the summary within its budget (peak/budget=$ovf_build)" test "$ovf_build_ok" = "t"
check "overflow recovery kept temp bytes bounded (delta=$temp_delta <= 64MB)" test "$temp_delta" -le 67108864

# Verify exact parity and Stored summary reads after overflow recovery.
parity1=$(node_psql sjo <<'SQL'
SET sift.enable_agg = off; SET sift.enable_scan = off; SET sift.enable_col_scan = off;
CREATE TEMP TABLE oracle AS
	SELECT dim1, count(*), sum(val) FROM events_hf
	WHERE member_id IN (SELECT member_id FROM pairs_hf WHERE group_id = 70)
	GROUP BY dim1;
SET sift.enable_agg = on; SET sift.enable_scan = on; SET sift.enable_col_scan = on;
DO $$
DECLARE plan jsonb; p jsonb; diff int;
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, SIFT, FORMAT JSON, TIMING OFF) CREATE TEMP TABLE obs AS '
		|| 'SELECT dim1, count(*), sum(val) FROM events_hf WHERE member_id IN (SELECT member_id FROM pairs_hf WHERE group_id = 70) GROUP BY dim1'
		INTO plan;
	p := plan #> '{0,Plan}';
	SELECT count(*) INTO diff FROM ((TABLE obs EXCEPT ALL TABLE oracle) UNION ALL (TABLE oracle EXCEPT ALL TABLE obs)) d;
	IF diff <> 0
		OR p->>'Custom Plan Provider' IS DISTINCT FROM 'Sift Scope Summary'
		OR p->>'Scope Source' IS DISTINCT FROM 'Stored summary'
		OR coalesce((p->>'Stored Summaries Read')::int, 0) <= 0
	THEN
		RAISE EXCEPTION 'overflow parity mismatch: diff=%, plan=%', diff, p;
	END IF;
END $$;
SELECT 'ok';
SQL
) || bail "overflow parity failed: $parity1"
check "overflow recovery serves Stored summary with exact parity" test "$parity1" = "ok"

# 2. Bridged diff (compaction retiring parts + multiple newly flushed parts) under tight 1MB cap:
#    verify prefix slicing applies (multi-quantum) and stays READY + bounded.
node_psql sjo <<'SQL' >/dev/null || bail "bridged diff setup failed"
SET maintenance_work_mem = '32MB';
-- Insert 3 batches across all partitions and compact only one partition so bridged + extra parts coexist.
INSERT INTO events_hf
SELECT
	60000 + i,
	1 + ((i - 1) % 4096),
	DATE '2025-04-01' + ((i - 1) % 20),
	i % 4,
	(i % 13) + 1,
	md5((60000 + i)::text) || md5((60000 + i * 7)::text) || md5((60000 + i * 11)::text) || md5((60000 + i * 19)::text)
FROM generate_series(1, 24576) i;
VACUUM (FREEZE, ANALYZE, INDEX_CLEANUP off) events_hf;
SELECT sift._test_f2_stage_flush('events_hf_col') \g /dev/null
SELECT count(*) FROM sift._test_f2_partitions('events_hf_col') p
WHERE p.has_slab AND sift._test_f2_slab_flush('events_hf_col', p.part_id, p.key_lo) \g /dev/null
SELECT count(*) FROM (SELECT * FROM sift._test_f2_partitions('events_hf_col') ORDER BY part_id LIMIT 2) p
CROSS JOIN LATERAL sift._test_f2_compact('events_hf_col', p.part_id, p.key_lo,
	ARRAY(SELECT part_gen FROM sift._test_f2_parts('events_hf_col', p.part_id, p.key_lo))) c
WHERE c.done \g /dev/null
SQL

bridge_out=$(node_psql sjo <<'SQL'
SET maintenance_work_mem = '1MB';
SELECT sift._test_mem_highwater(true) IS NULL \g /dev/null
DO $$
DECLARE r record; st text; steps int := 0;
BEGIN
	LOOP
		steps := steps + 1;
		SELECT busy, status INTO r FROM sift.maintain('events_hf_scope');
		SELECT state INTO st FROM sift.status('events_hf_scope');
		IF st <> 'ready' THEN
			RAISE EXCEPTION 'bridged slice dropped state to % on step %', st, steps;
		END IF;
		EXIT WHEN r.status = 'done' OR steps >= 30;
	END LOOP;
	PERFORM set_config('sjo.bsteps', steps::text, false);
	PERFORM set_config('sjo.bstatus', r.status, false);
END $$;
SELECT 'br',
	current_setting('sjo.bstatus'),
	GREATEST(current_setting('sjo.bsteps')::int,
		coalesce((SELECT max(begins) FROM sift._test_mem_highwater(false)
		          WHERE scope = 'scope_refresh' AND begins > 0), 0)),
	(SELECT state FROM sift.status('events_hf_scope')),
	(SELECT count(*) FROM sift.check('events_hf_scope', true)),
	coalesce((SELECT max(peak) FROM sift._test_mem_highwater(false)
	          WHERE scope = 'scope_refresh' AND begins > 0), 0),
	coalesce((SELECT max(budget) FROM sift._test_mem_highwater(false)
	          WHERE scope = 'scope_refresh' AND begins > 0), 0),
	coalesce((SELECT bool_and(peak <= budget * 4) FROM sift._test_mem_highwater(false)
	          WHERE scope = 'scope_refresh' AND begins > 0), false);
SQL
) || bail "bridged maintain failed: $bridge_out"

IFS='|' read -r _ br_status br_steps br_state br_chk br_peak br_budget br_mem_ok <<<"$bridge_out"
diag "bridged diff: status=$br_status steps=$br_steps peak=$br_peak budget=$br_budget mem_ok=$br_mem_ok"

check "bridged diff refresh completed with status=done" test "$br_status" = "done"
check "bridged diff sliced across quanta under 1MB cap (steps=$br_steps >= 2)" test "$br_steps" -ge 2
check "bridged diff kept state ready" test "$br_state" = "ready"
check "bridged diff passes sift.check with 0 errors" test "$br_chk" = "0"
check "bridged diff kept peak allocations bounded (peak=$br_peak budget=$br_budget)" test "$br_mem_ok" = "t"

parity2=$(node_psql sjo <<'SQL'
SET sift.enable_agg = off; SET sift.enable_scan = off; SET sift.enable_col_scan = off;
CREATE TEMP TABLE oracle AS
	SELECT dim1, count(*), sum(val) FROM events_hf
	WHERE member_id IN (SELECT member_id FROM pairs_hf WHERE group_id = 70)
	GROUP BY dim1;
SET sift.enable_agg = on; SET sift.enable_scan = on; SET sift.enable_col_scan = on;
DO $$
DECLARE plan jsonb; p jsonb; diff int;
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, SIFT, FORMAT JSON, TIMING OFF) CREATE TEMP TABLE obs AS '
		|| 'SELECT dim1, count(*), sum(val) FROM events_hf WHERE member_id IN (SELECT member_id FROM pairs_hf WHERE group_id = 70) GROUP BY dim1'
		INTO plan;
	p := plan #> '{0,Plan}';
	SELECT count(*) INTO diff FROM ((TABLE obs EXCEPT ALL TABLE oracle) UNION ALL (TABLE oracle EXCEPT ALL TABLE obs)) d;
	IF diff <> 0
		OR p->>'Custom Plan Provider' IS DISTINCT FROM 'Sift Scope Summary'
		OR p->>'Scope Source' IS DISTINCT FROM 'Stored summary'
		OR coalesce((p->>'Stored Summaries Read')::int, 0) <= 0
	THEN
		RAISE EXCEPTION 'bridged parity mismatch: diff=%, plan=%', diff, p;
	END IF;
END $$;
SELECT 'ok';
SQL
) || bail "bridged parity failed: $parity2"
check "bridged diff serves Stored summary with exact parity" test "$parity2" = "ok"

node_stop sjo
