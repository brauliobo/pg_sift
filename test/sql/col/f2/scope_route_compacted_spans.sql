\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
SET TimeZone = 'UTC';
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET maintenance_work_mem = '32MB';
SET sift.async_maintenance = off;
SET sift.test_limits = 'f2_granule_rows=64';

-- Verify that scope routers handle a single compacted part_gen split across
-- multiple non-contiguous summary granule runs (distinct base and phys_first)
-- after metadata-only compaction handoff.
CREATE TABLE scope_pairs (
	member_id int NOT NULL,
	tenant_id int NOT NULL,
	PRIMARY KEY (member_id, tenant_id)
) WITH (autovacuum_enabled = false);
CREATE INDEX scope_pairs_key ON scope_pairs (tenant_id, member_id);

INSERT INTO scope_pairs
SELECT m, ((m - 1) / 40) + 1
FROM generate_series(1, 320) m;

CREATE TABLE scope_facts (
	id int NOT NULL,
	member_id int NOT NULL,
	event_day date NOT NULL,
	kind int NOT NULL,
	metric int NOT NULL,
	active bool NOT NULL
) WITH (autovacuum_enabled = false);

CREATE INDEX scope_facts_base ON scope_facts
	USING sift_col (id, member_id, event_day, kind, metric, active)
	WITH (key_order = 'member_id, event_day', preagg = 'off', track_changes = 'ctid');

SELECT 'split=' || sift._test_f2_split_many('scope_facts_base', 1, NULL, 3, 80);

-- Partition 1 initial part: members 1..40 (2 granules, phys_first = 0).
INSERT INTO scope_facts
SELECT i, 1 + ((i - 1) % 40), date '2025-01-01' + ((i - 1) / 40),
	i % 4, 10 + (i % 50), (i % 2) = 0
FROM generate_series(1, 128) i;

-- Partitions 2..4: members 81..320 (9 granules total).
INSERT INTO scope_facts
SELECT 1000 + i, 81 + ((i - 1) % 240), date '2025-01-01' + ((i - 1) / 240),
	i % 4, 10 + (i % 50), (i % 2) = 0
FROM generate_series(1, 576) i;

SELECT bool_or(sift._test_f2_slab_flush('scope_facts_base', part_id, key_lo)) AS flushed
FROM sift._test_f2_partitions('scope_facts_base') WHERE has_slab \g /dev/null

ANALYZE scope_facts, scope_pairs;

CREATE INDEX scope_facts_idx ON scope_facts USING sift_scope (member_id, event_day)
	WITH (base = 'scope_facts_base',
		  pairs = 'scope_pairs(member_id, tenant_id) using scope_pairs_pkey',
		  dims = 'kind',
		  measures = 'metric',
		  refresh = 'manual');

-- Partition 1 second non-overlapping part: members 41..80 (2 granules appended at tail of summary).
INSERT INTO scope_facts
SELECT 2000 + i, 41 + ((i - 1) % 40), date '2025-02-01' + ((i - 1) / 40),
	i % 4, 20 + (i % 50), (i % 2) = 0
FROM generate_series(1, 128) i;

SELECT bool_or(sift._test_f2_slab_flush('scope_facts_base', part_id, key_lo)) AS flushed
FROM sift._test_f2_partitions('scope_facts_base') WHERE has_slab \g /dev/null

SELECT * FROM sift.maintain('scope_facts_idx') \g /dev/null

-- Compact Partition 1 into one part_gen; maintain performs metadata-only handoff
-- leaving two runs for the same part_gen (phys_first=0 and phys_first=2).
WITH p1 AS (
	SELECT part_id, key_lo
	FROM sift._test_f2_partitions('scope_facts_base')
	ORDER BY key_lo NULLS FIRST LIMIT 1
),
gens AS (
	SELECT p1.part_id, p1.key_lo, array_agg(p.part_gen ORDER BY p.part_gen)::bigint[] AS ids
	FROM p1, sift._test_f2_parts('scope_facts_base', p1.part_id, p1.key_lo) p
	GROUP BY p1.part_id, p1.key_lo
)
SELECT 'compacted=' || sift._test_f2_scope_compact_bridged('scope_facts_base', gens.part_id, gens.key_lo, gens.ids)
FROM gens;

SELECT full_builds FROM sift._test_f2_scope_refresh_stats(true) \g /dev/null
SELECT * FROM sift.maintain('scope_facts_idx') \g /dev/null
SELECT format('handoff full_builds=%s swaps=%s', full_builds, metadata_swaps)
FROM sift._test_f2_scope_refresh_stats(false);

ANALYZE scope_facts, scope_pairs;

CREATE FUNCTION check_parity(case_name text, q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
	diffs bigint;
	plan_line text;
	routed bool;
BEGIN
	PERFORM set_config('sift.agg_force', 'on', true);
	PERFORM set_config('sift.enable_agg', 'on', true);
	PERFORM set_config('sift.enable_col_scan', 'on', true);
	PERFORM set_config('enable_indexscan', 'on', true);
	PERFORM set_config('enable_bitmapscan', 'on', true);

	routed := false;
	FOR plan_line IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF) ' || q LOOP
		IF plan_line LIKE '%Scope Route: scope_facts_idx%' THEN
			routed := true;
		END IF;
	END LOOP;

	EXECUTE 'CREATE TEMP TABLE _got ON COMMIT DROP AS ' || q;

	PERFORM set_config('sift.agg_force', 'off', true);
	PERFORM set_config('sift.enable_agg', 'off', true);
	PERFORM set_config('sift.enable_col_scan', 'off', true);
	PERFORM set_config('enable_indexscan', 'off', true);
	PERFORM set_config('enable_bitmapscan', 'off', true);

	EXECUTE 'CREATE TEMP TABLE _exp ON COMMIT DROP AS ' || q;

	SELECT (SELECT count(*) FROM (SELECT * FROM _got EXCEPT ALL SELECT * FROM _exp) a) +
		   (SELECT count(*) FROM (SELECT * FROM _exp EXCEPT ALL SELECT * FROM _got) b)
	INTO diffs;

	DROP TABLE _got, _exp;
	RETURN format('%s routed=%s diffs=%s', case_name, routed, diffs);
END;
$$;

-- Member route (materialized dim with non-summary filter): first span, second span, both spans.
SELECT check_parity('member_first_span', $q$
	WITH p AS MATERIALIZED (SELECT member_id, tenant_id FROM scope_pairs WHERE tenant_id = 1)
	SELECT p.tenant_id, f.kind, count(*) AS c, sum(f.metric) AS s
	FROM scope_facts f JOIN p USING (member_id)
	WHERE f.active
	GROUP BY p.tenant_id, f.kind
$q$);

SELECT check_parity('member_second_span', $q$
	WITH p AS MATERIALIZED (SELECT member_id, tenant_id FROM scope_pairs WHERE tenant_id = 2)
	SELECT p.tenant_id, f.kind, count(*) AS c, sum(f.metric) AS s
	FROM scope_facts f JOIN p USING (member_id)
	WHERE f.active
	GROUP BY p.tenant_id, f.kind
$q$);

SELECT check_parity('member_both_spans', $q$
	WITH p AS MATERIALIZED (SELECT member_id, tenant_id FROM scope_pairs WHERE tenant_id IN (1, 2))
	SELECT p.tenant_id, f.kind, count(*) AS c, sum(f.metric) AS s
	FROM scope_facts f JOIN p USING (member_id)
	WHERE f.active
	GROUP BY p.tenant_id, f.kind
$q$);

-- Key route (filter on non-summary column active): first span, second span, both spans.
SELECT check_parity('key_first_span', $q$
	SELECT f.kind, count(*) AS c, sum(f.metric) AS s
	FROM scope_facts f
	WHERE f.active AND f.member_id IN (SELECT member_id FROM scope_pairs WHERE tenant_id = 1)
	GROUP BY f.kind
$q$);

SELECT check_parity('key_second_span', $q$
	SELECT f.kind, count(*) AS c, sum(f.metric) AS s
	FROM scope_facts f
	WHERE f.active AND f.member_id IN (SELECT member_id FROM scope_pairs WHERE tenant_id = 2)
	GROUP BY f.kind
$q$);

SELECT check_parity('key_both_spans', $q$
	SELECT f.kind, count(*) AS c, sum(f.metric) AS s
	FROM scope_facts f
	WHERE f.active AND f.member_id IN (SELECT member_id FROM scope_pairs WHERE tenant_id IN (1, 2))
	GROUP BY f.kind
$q$);

-- Sparse / non-aggregate index scan with member IN-list route on second span.
SELECT check_parity('scan_second_span', $q$
	SELECT id, member_id, metric
	FROM scope_facts
	WHERE active AND member_id IN (41, 42, 43, 44)
$q$);

SELECT 'check=' || count(*) FROM sift.check('scope_facts_idx', true);

-- Multi-home entities: members belonging to more than one home key exercise
-- the route overflow pool (SIFT_ENT_ROUTE_MULTI) and home-ordered route comparator.
INSERT INTO scope_pairs VALUES (1, 2), (2, 3), (41, 1);
SELECT * FROM sift.maintain('scope_facts_idx') \g /dev/null
CREATE INDEX scope_facts_mh_idx ON scope_facts USING sift_scope (member_id, event_day)
	WITH (base = 'scope_facts_base',
		  pairs = 'scope_pairs(member_id, tenant_id) using scope_pairs_pkey',
		  dims = 'kind',
		  measures = 'metric',
		  refresh = 'manual');
SELECT check_parity('multi_home_route', $q$
	WITH p AS MATERIALIZED (SELECT member_id, tenant_id FROM scope_pairs WHERE tenant_id IN (1, 2, 3))
	SELECT p.tenant_id, f.kind, count(*) AS c, sum(f.metric) AS s
	FROM scope_facts f JOIN p USING (member_id)
	WHERE f.active
	GROUP BY p.tenant_id, f.kind
$q$);
SELECT 'multi_home_check=' || count(*) FROM sift.check('scope_facts_mh_idx', true);
DROP INDEX scope_facts_mh_idx;

DROP FUNCTION check_parity(text, text);
DROP TABLE scope_facts, scope_pairs;
DROP EXTENSION pg_sift_test, pg_sift CASCADE;
