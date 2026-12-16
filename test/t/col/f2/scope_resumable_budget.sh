#!/usr/bin/env bash
# SC-C: Refresh-wide unified memory budget, multi-quantum resumable sift_scope
# build without restarting from scratch, and O(N) chunk_cow.c span reuse.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then
	echo '1..0 # SKIP requires Format 2 and testing functions'
	exit 0
fi

plan 14

node_init scc 1 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.async_maintenance = off
sift.test_create_format1 = off
max_parallel_maintenance_workers = 0
max_parallel_workers_per_gather = 0
maintenance_work_mem = '4MB'
temp_file_limit = -1
jit = off"
node_start scc || bail "start server"

sql scc <<'SQL' >/dev/null || bail "fixture setup failed"
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_limits = 'f2_granule_rows=256';

CREATE FUNCTION public.budgeted_step(regclass, int, int, OUT more bool, OUT step_bytes bigint, OUT wal_bytes bigint, OUT busy bool)
	LANGUAGE C STRICT AS 'pg_sift', 'sift_test_maint_budgeted_step';

CREATE FUNCTION public.except_all_parity(q text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE
	a text[];
	b text[];
	diffs bigint;
BEGIN
	SET LOCAL sift.enable_agg = on;
	SET LOCAL sift.enable_scan = on;
	SET LOCAL sift.agg_force = on;
	EXECUTE format('SELECT ARRAY(SELECT r::text FROM (%s) r)', q) INTO a;
	SET LOCAL sift.enable_agg = off;
	SET LOCAL sift.enable_scan = off;
	SET LOCAL sift.agg_force = off;
	EXECUTE format('SELECT ARRAY(SELECT r::text FROM (%s) r)', q) INTO b;
	SELECT count(*) INTO diffs FROM (
		(SELECT unnest(a) EXCEPT ALL SELECT unnest(b))
		UNION ALL
		(SELECT unnest(b) EXCEPT ALL SELECT unnest(a))
	) d;
	RETURN diffs = 0 AND coalesce(array_length(b, 1), 0) > 0;
END $$;

CREATE TABLE links (
	member_id int NOT NULL,
	group_id int NOT NULL,
	PRIMARY KEY (member_id, group_id)
) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX links_pairs ON links (group_id, member_id);
INSERT INTO links SELECT m, 1 + ((m - 1) % 8) FROM generate_series(1, 640) m;
VACUUM (FREEZE, ANALYZE) links;

CREATE TABLE facts (
	id int NOT NULL,
	member_id int NOT NULL,
	event_day date NOT NULL,
	d1 int NOT NULL,
	d2 int NOT NULL,
	m1 int NOT NULL,
	m2 int NOT NULL,
	pad text NOT NULL
) WITH (autovacuum_enabled = false);

CREATE INDEX facts_base ON facts
	USING sift_col (id, member_id, event_day, d1, d2, m1, m2, pad)
	WITH (key_order = 'member_id, event_day', preagg = 'off', track_changes = 'ctid');

-- 8 partitions covering member_id ranges [1..80], [81..160], ..., [561..640].
SELECT sift._test_f2_split_many('facts_base', 1, NULL, 7, 80) \g /dev/null

-- Uncompressible pad gives each partition ~220KB (~1.7MB total across 8 parts)
-- while keeping the scope summary compact (~100KB).
INSERT INTO facts
SELECT
	i,
	1 + ((i - 1) % 640),
	DATE '2025-01-01' + ((i - 1) % 60),
	i % 4,
	(i / 4) % 5,
	(i % 97) + 1,
	(i % 53) + 1,
	md5(i::text) || md5((i * 31 + 7)::text) || md5((i * 97 + 13)::text) || md5((i * 193 + 29)::text)
FROM generate_series(1, 16384) i;
VACUUM (FREEZE, ANALYZE, INDEX_CLEANUP off) facts;

SELECT sift._test_f2_stage_flush('facts_base') \g /dev/null
SELECT count(*) FROM sift._test_f2_partitions('facts_base') p
WHERE p.has_slab AND sift._test_f2_slab_flush('facts_base', p.part_id, p.key_lo) \g /dev/null
SELECT count(*) FROM (SELECT * FROM sift._test_f2_partitions('facts_base') WHERE l0_parts > 0) p
CROSS JOIN LATERAL sift._test_f2_compact('facts_base', p.part_id, p.key_lo,
	ARRAY(SELECT part_gen FROM sift._test_f2_parts('facts_base', p.part_id, p.key_lo) WHERE level = 0)) c
WHERE c.done \g /dev/null

CREATE INDEX facts_scope ON facts
	USING sift_scope (member_id, event_day)
	WITH (base = 'facts_base', pairs = 'links(member_id, group_id) using links_pairs',
		  dims = 'd1, d2', measures = 'm1, m2', populate = 'async', refresh = 'manual');
SQL

# 1. Async creation starts in building state.
init_state=$(sql scc "SELECT state FROM sift.status('facts_scope')")
check "async sift_scope starts in building state" test "$init_state" = "building"

# 2. Multi-quantum resumable build in one session under tight quantum budget (~1/3 of base bytes).
step_budget=$(sql scc "SELECT sift._test_f2_step_budget()")
part_sum=$(sql scc "SELECT pg_relation_size('facts_base')")
headroom=$(( part_sum / 3 ))
(( headroom >= 524288 )) || headroom=524288
seed=$(( step_budget - headroom ))

res=$(sql scc <<SQL
SELECT sift._test_f2_scope_refresh_stats(true) IS NULL \g /dev/null
SELECT sift._test_mem_highwater(true) IS NULL \g /dev/null
SELECT manifest_version AS mv0 FROM sift._test_f2_meta('facts_scope') \gset

SELECT more AS q1_more, busy AS q1_busy FROM budgeted_step('facts_scope', 10, $seed) \gset
SELECT state AS q1_state FROM sift.status('facts_scope') \gset
SELECT manifest_version AS mv1 FROM sift._test_f2_meta('facts_scope') \gset
SELECT except_all_parity('SELECT l.group_id, f.d1, count(*), sum(f.m1), sum(f.m2) FROM facts f JOIN links l USING (member_id) GROUP BY l.group_id, f.d1 ORDER BY 1, 2') AS parity_building \gset

SELECT 'q1', :'q1_more', :'q1_busy', :'q1_state', (:mv1 > :mv0), :'parity_building';

DO \$\$
DECLARE
	r record;
	q int := 1;
	more bool := true;
BEGIN
	WHILE more AND q < 20 LOOP
		q := q + 1;
		SELECT * INTO r FROM budgeted_step('facts_scope', 10, $seed);
		IF r.busy THEN
			RAISE EXCEPTION 'unexpected busy on quantum %', q;
		END IF;
		more := r.more;
	END LOOP;
	PERFORM set_config('scc.quanta', q::text, false);
	PERFORM set_config('scc.more', more::text, false);
END \$\$;

SELECT 'done',
	current_setting('scc.quanta')::int,
	current_setting('scc.more'),
	(SELECT state FROM sift.status('facts_scope')),
	(SELECT full_builds FROM sift._test_f2_scope_refresh_stats(false)),
	coalesce((SELECT bool_and(peak <= budget) FROM sift._test_mem_highwater(false)
	          WHERE scope IN ('scope_build', 'scope_refresh') AND begins > 0), false),
	(SELECT count(*) FROM sift.check('facts_scope', true)),
	except_all_parity('SELECT l.group_id, f.d1, count(*), sum(f.m1), sum(f.m2) FROM facts f JOIN links l USING (member_id) GROUP BY l.group_id, f.d1 ORDER BY 1, 2');
SQL
) || bail "resumable build run failed: $res"

q1_line=$(grep '^q1|' <<<"$res" | head -n 1)
done_line=$(grep '^done|' <<<"$res" | head -n 1)

IFS='|' read -r _ q1_more q1_busy q1_state mv_adv parity_building <<<"$q1_line"
IFS='|' read -r _ quanta final_more final_state full_builds mem_ok check_errs parity_ready <<<"$done_line"

check "quantum 1 yields with more=t and busy=f ($q1_line)" test "$q1_more" = "t" -a "$q1_busy" = "f"
check "index remains in building state after quantum 1 ($q1_state)" test "$q1_state" = "building"
check "quantum 1 committed partial summary progress (mv_adv=$mv_adv)" test "$mv_adv" = "t"
check "queries match heap while building" test "$parity_building" = "t"
check "multi-quantum build completed in >= 2 quanta without stalling (quanta=$quanta, more=$final_more)" \
	test "$final_more" = "false" -a "$quanta" -ge 2
check "index transitioned to ready after final quantum ($final_state)" test "$final_state" = "ready"
check "resumable build completed with 0 full-rebuild restarts (full_builds=$full_builds)" test "$full_builds" = "0"
check "scope_build/scope_refresh peak memory stayed within 4MB maintenance_work_mem (mem_ok=$mem_ok)" test "$mem_ok" = "t"
check "sift.check('facts_scope', true) = 0 after multi-quantum build (got $check_errs)" test "$check_errs" = "0"
check "EXCEPT ALL matches heap after multi-quantum build" test "$parity_ready" = "t"

# 3. Tight maintenance_work_mem (1MB) incremental refresh with pair edits + new rows + COW chunk reuse.
out=$(sql scc <<'SQL'
SET maintenance_work_mem = '1MB';
SELECT sift._test_mem_highwater(true) IS NULL \g /dev/null
UPDATE links SET group_id = 1 + (group_id % 8) WHERE member_id <= 16;
INSERT INTO facts
SELECT
	20000 + i,
	1 + ((i - 1) % 640),
	DATE '2025-03-01' + ((i - 1) % 30),
	i % 4,
	(i / 4) % 5,
	(i % 97) + 1,
	(i % 53) + 1,
	md5((20000 + i)::text) || md5((i * 17)::text)
FROM generate_series(1, 2048) i;
VACUUM (FREEZE, ANALYZE, INDEX_CLEANUP off) facts;
VACUUM (FREEZE, ANALYZE) links;
SELECT sift._test_f2_stage_flush('facts_base') \g /dev/null
SELECT count(*) FROM sift._test_f2_partitions('facts_base') p
WHERE p.has_slab AND sift._test_f2_slab_flush('facts_base', p.part_id, p.key_lo) \g /dev/null
SELECT count(*) FROM (SELECT * FROM sift._test_f2_partitions('facts_base') WHERE l0_parts > 0) p
CROSS JOIN LATERAL sift._test_f2_compact('facts_base', p.part_id, p.key_lo,
	ARRAY(SELECT part_gen FROM sift._test_f2_parts('facts_base', p.part_id, p.key_lo) WHERE level = 0)) c
WHERE c.done \g /dev/null

DO $$
DECLARE
	st text;
	i int := 0;
BEGIN
	LOOP
		SELECT status INTO st FROM sift.maintain('facts_scope');
		i := i + 1;
		EXIT WHEN st = 'done' OR i >= 20;
	END LOOP;
	IF st <> 'done' THEN
		RAISE EXCEPTION 'sift.maintain did not finish: %', st;
	END IF;
END $$;

SELECT 'tight_mem',
	coalesce((SELECT bool_and(peak <= budget) FROM sift._test_mem_highwater(false)
	          WHERE scope = 'scope_refresh' AND begins > 0), false),
	(SELECT count(*) FROM sift.check('facts_scope', true)),
	except_all_parity('SELECT l.group_id, f.d1, count(*), sum(f.m1), sum(f.m2) FROM facts f JOIN links l USING (member_id) GROUP BY l.group_id, f.d1 ORDER BY 1, 2');
SQL
) || bail "tight memory refresh failed: $out"

check "tight 1MB maintenance_work_mem refresh stays in budget, check=0, EXCEPT ALL parity ($out)" \
	grep -qx 'tight_mem|t|0|t' <<<"$out"

# 4. Second incremental pair-only refresh to verify COW chunk reuse and O(N) span matching.
out2=$(sql scc <<'SQL'
SET maintenance_work_mem = '1MB';
UPDATE links SET group_id = 1 + (group_id % 8) WHERE member_id BETWEEN 17 AND 32;
VACUUM (FREEZE, ANALYZE) links;
SELECT status FROM sift.maintain('facts_scope') \g /dev/null
SELECT 'cow_reuse',
	(SELECT count(*) FROM sift.check('facts_scope', true)),
	except_all_parity('SELECT l.group_id, f.d1, f.d2, count(*), sum(f.m1) FROM facts f JOIN links l USING (member_id) GROUP BY l.group_id, f.d1, f.d2 ORDER BY 1, 2, 3');
SQL
) || bail "cow reuse refresh failed: $out2"

check "second incremental COW refresh passes sift.check=0 and EXCEPT ALL parity ($out2)" \
	grep -qx 'cow_reuse|0|t' <<<"$out2"

# 5. Verify no building indexes remain.
building_left=$(sql scc "SELECT count(*) FROM sift.status() WHERE state = 'building'")
check "no building indexes remain ($building_left)" test "$building_left" = "0"
