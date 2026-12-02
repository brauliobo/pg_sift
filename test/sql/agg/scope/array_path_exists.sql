-- Scoped and single-table aggregates with jsonb_path_exists('$[*] ? (@.kind == / != ...)') and
-- '@?' over shredded JSONB array-of-objects leaves (items[]{kind text, qty int4}):
-- verifies Sift Scope Scan and Sift Aggregate handle FILTER and WHERE predicates with 0 unexpected
-- refusals, zero JSONB heap rereads on exact shredded granules, conservative PG fallback on
-- non-array/poison rows, and 100% parity vs sift.enable_agg = off.
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_test;
SET client_min_messages = warning;
SET sift.test_limits = 'f2_granule_rows=512';
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET sift.async_maintenance = off;
SET seq_page_cost = 1000;
SET random_page_cost = 1000;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;

CREATE TABLE entity_groups (
	entity_id int NOT NULL,
	group_id int NOT NULL,
	deleted_at timestamptz
) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX entity_groups_live ON entity_groups (entity_id, group_id) WHERE deleted_at IS NULL;

-- group 1: entities 1..20 (clean shredded granules)
-- group 2: entities 11..32 (clean shredded granules, overlaps group 1 on 11..20; 32*64 = 2048 = 4*512 exact granules)
-- group 3: entities 33..40 (includes non-array and non-string poison rows)
-- groups 4..10: entities 41..180 (clean background granules to verify buffer savings)
INSERT INTO entity_groups SELECT e, 1, NULL FROM generate_series(1, 20) e;
INSERT INTO entity_groups SELECT e, 2, NULL FROM generate_series(11, 32) e;
INSERT INTO entity_groups SELECT e, 3, NULL FROM generate_series(33, 40) e;
INSERT INTO entity_groups SELECT e, 4 + (e - 41) / 20, NULL FROM generate_series(41, 180) e;

CREATE TABLE facts (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	bucket int NOT NULL,
	amount int NOT NULL,
	items jsonb,
	pad text NOT NULL
) WITH (autovacuum_enabled = false);

-- Clean rows for entities 1..32 and 41..180: every edge shape of a shredded array of objects
-- ([{}], [{"kind": null}], [], NULL, multi-element match, single-element non-match, single-element match).
INSERT INTO facts
SELECT i,
       e,
       i % 5,
       i % 100,
       CASE i % 10
            WHEN 0 THEN NULL
            WHEN 1 THEN '[]'::jsonb
            WHEN 2 THEN '[{}]'::jsonb
            WHEN 3 THEN '[{"kind": null, "qty": null}]'::jsonb
            WHEN 4 THEN '[{"kind": "usr", "qty": 1}, {"kind": "mgr", "qty": 5}]'::jsonb
            WHEN 5 THEN '[{"kind": "usr", "qty": 2}]'::jsonb
            WHEN 6 THEN '[{"kind": "mgr", "qty": 3}]'::jsonb
            WHEN 7 THEN '[{"kind": "adm", "qty": 5}, {"kind": "ops", "qty": 7}]'::jsonb
            WHEN 8 THEN '[{"kind": null, "qty": 5}, {"kind": "mgr", "qty": 1}]'::jsonb
            ELSE '[{"kind": "usr", "qty": 4}, {"kind": "adm", "qty": 6}]'::jsonb
       END,
       repeat('p', 320)
FROM (
	SELECT row_number() OVER () AS i, e
	FROM (
		SELECT e FROM generate_series(1, 32) e, generate_series(1, 64) r
		UNION ALL
		SELECT e FROM generate_series(41, 180) e, generate_series(1, 60) r
	) s
) t;

-- Group 3 (entities 33..40): mix clean rows with non-array poison rows and non-string kind poison rows.
-- 512 rows = 1 exact granule isolated to group 3.
INSERT INTO facts
SELECT 100000 + i,
       33 + (i % 8),
       i % 5,
       i % 100,
       CASE i % 12
            WHEN 0 THEN '{"kind": "mgr", "qty": 5}'::jsonb
            WHEN 1 THEN '42'::jsonb
            WHEN 2 THEN '"mgr"'::jsonb
            WHEN 3 THEN '[{"kind": 99, "qty": 5}]'::jsonb
            WHEN 4 THEN '[{"kind": "usr", "qty": "5"}, 123]'::jsonb
            WHEN 5 THEN '[{}]'::jsonb
            WHEN 6 THEN '[{"kind": null}]'::jsonb
            WHEN 7 THEN '[]'::jsonb
            WHEN 8 THEN NULL
            WHEN 9 THEN '[{"kind": "usr", "qty": 1}, {"kind": "mgr", "qty": 5}]'::jsonb
            WHEN 10 THEN '[{"kind": "usr", "qty": 2}]'::jsonb
            ELSE '[{"kind": "mgr", "qty": 3}]'::jsonb
       END,
       repeat('q', 320)
FROM generate_series(1, 512) i;

CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, bucket, amount, items)
WITH (
	key_order = 'entity_id, id',
	paths = 'items[]{kind text, qty int4}',
	scope = 'group_id: entity_id -> entity_groups(entity_id, group_id)',
	track_changes = 'ctid'
);
VACUUM (FREEZE, ANALYZE) facts, entity_groups;

CREATE FUNCTION pg_temp.check_case(label text, expected_arm text, q text)
RETURNS TABLE (
	case_name text,
	provider text,
	scope_src text,
	arm_refused text,
	reread bigint,
	vet bigint,
	low_bufs bool,
	parity bool
) LANGUAGE plpgsql AS $$
DECLARE
	plan jsonb;
	node jsonb;
	a jsonb;
	b jsonb;
	sift_bufs bigint;
	pg_bufs bigint;
BEGIN
	case_name := label;
	EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, SUMMARY OFF, FORMAT JSON) ' || q INTO plan;
	SELECT n INTO node FROM jsonb_path_query(plan, '$.** ? (exists(@."Custom Plan Provider"))') n LIMIT 1;
	provider := coalesce(node->>'Custom Plan Provider', 'PG');
	scope_src := coalesce(node->>'Scope Source', '-');
	reread := coalesce((node->>'Rows Reread From Heap')::bigint, 0);
	vet := coalesce((node->>'Rows Checked Against Heap')::bigint, 0);
	sift_bufs := coalesce((plan->0->'Plan'->>'Shared Hit Blocks')::bigint, 0)
	           + coalesce((plan->0->'Plan'->>'Shared Read Blocks')::bigint, 0);
	SELECT coalesce(string_agg(w.arm || ':' || w.slug, ',' ORDER BY w.arm), '0')
	INTO arm_refused
	FROM sift.explain_why(q) w
	WHERE w.arm = expected_arm AND NOT w.used;
	EXECUTE 'SELECT coalesce(jsonb_agg(to_jsonb(r) ORDER BY to_jsonb(r)::text), ''[]''::jsonb) FROM (' || q || ') r' INTO a;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, SUMMARY OFF, FORMAT JSON) ' || q INTO plan;
	pg_bufs := coalesce((plan->0->'Plan'->>'Shared Hit Blocks')::bigint, 0)
	         + coalesce((plan->0->'Plan'->>'Shared Read Blocks')::bigint, 0);
	EXECUTE 'SELECT coalesce(jsonb_agg(to_jsonb(r) ORDER BY to_jsonb(r)::text), ''[]''::jsonb) FROM (' || q || ') r' INTO b;
	RESET sift.enable_agg;
	low_bufs := sift_bufs < pg_bufs;
	parity := a IS NOT DISTINCT FROM b;
	RETURN NEXT;
END $$;

-- 1. Scoped JOIN: FILTER (WHERE jsonb_path_exists(items, '$[*] ? (@.kind == / != "mgr")')) on clean group 1
SELECT * FROM pg_temp.check_case('scope_filter_eq_ne', 'scope', $q$
	SELECT count(*) AS total,
	       count(*) FILTER (WHERE jsonb_path_exists(f.items, '$[*] ? (@.kind == "mgr")')) AS has_mgr,
	       count(*) FILTER (WHERE jsonb_path_exists(f.items, '$[*] ? (@.kind != "mgr")')) AS has_non_mgr,
	       count(*) FILTER (WHERE NOT jsonb_path_exists(f.items, '$[*] ? (@.kind == "mgr")')) AS no_mgr,
	       count(*) FILTER (WHERE jsonb_path_exists(f.items, '$[*] ? (@.kind == "missing")')) AS has_missing,
	       count(*) FILTER (WHERE jsonb_path_exists(f.items, '$[*] ? (@.kind != "missing")')) AS has_ne_missing
	FROM facts f
	JOIN entity_groups g ON g.entity_id = f.entity_id
	WHERE g.group_id = 1 AND g.deleted_at IS NULL
$q$);

-- 2. Scoped JOIN: WHERE jsonb_path_exists == / != "mgr" grouped by bucket on clean group 1
SELECT * FROM pg_temp.check_case('scope_where_eq', 'scope', $q$
	SELECT f.bucket, count(*) AS n, sum(f.amount) AS s
	FROM facts f
	JOIN entity_groups g ON g.entity_id = f.entity_id
	WHERE g.group_id = 1 AND g.deleted_at IS NULL
	  AND jsonb_path_exists(f.items, '$[*] ? (@.kind == "mgr")')
	GROUP BY f.bucket
$q$);

SELECT * FROM pg_temp.check_case('scope_where_ne', 'scope', $q$
	SELECT f.bucket, count(*) AS n, sum(f.amount) AS s
	FROM facts f
	JOIN entity_groups g ON g.entity_id = f.entity_id
	WHERE g.group_id = 1 AND g.deleted_at IS NULL
	  AND jsonb_path_exists(f.items, '$[*] ? (@.kind != "mgr")')
	GROUP BY f.bucket
$q$);

-- 3. Scoped JOIN: integer == / != predicates in FILTER and WHERE on clean group 1
SELECT * FROM pg_temp.check_case('scope_int_filter_eq_ne', 'scope', $q$
	SELECT f.bucket,
	       count(*) FILTER (WHERE jsonb_path_exists(f.items, '$[*] ? (@.qty == 5)')) AS has_q5,
	       count(*) FILTER (WHERE jsonb_path_exists(f.items, '$[*] ? (@.qty != 5)')) AS has_ne_q5
	FROM facts f
	JOIN entity_groups g ON g.entity_id = f.entity_id
	WHERE g.group_id = 1 AND g.deleted_at IS NULL
	GROUP BY f.bucket
$q$);

-- 4. Scoped multi-key overlap (group_id IN (1, 2)): exercises scope_weights with unnest_run (inner join vs semi join)
SELECT * FROM pg_temp.check_case('scope_overlap_join', 'scope', $q$
	SELECT count(*) AS total,
	       count(*) FILTER (WHERE jsonb_path_exists(f.items, '$[*] ? (@.kind == "mgr")')) AS has_mgr,
	       count(*) FILTER (WHERE jsonb_path_exists(f.items, '$[*] ? (@.kind != "mgr")')) AS has_non_mgr
	FROM facts f
	JOIN entity_groups g ON g.entity_id = f.entity_id
	WHERE g.group_id IN (1, 2) AND g.deleted_at IS NULL
$q$);

SELECT * FROM pg_temp.check_case('scope_overlap_semi', 'scope', $q$
	SELECT count(*) AS total,
	       count(*) FILTER (WHERE jsonb_path_exists(f.items, '$[*] ? (@.kind == "mgr")')) AS has_mgr,
	       count(*) FILTER (WHERE jsonb_path_exists(f.items, '$[*] ? (@.kind != "mgr")')) AS has_non_mgr
	FROM facts f
	WHERE f.entity_id IN (SELECT entity_id FROM entity_groups WHERE group_id IN (1, 2) AND deleted_at IS NULL)
$q$);

-- 5. Scoped poison group 3 (non-array '{"kind":"mgr"}', '42', non-string kind, non-object elements):
-- conservative PG fallback on poison rows only, 100% parity
SELECT * FROM pg_temp.check_case('scope_poison_filter', 'scope', $q$
	SELECT count(*) AS total,
	       count(*) FILTER (WHERE jsonb_path_exists(f.items, '$[*] ? (@.kind == "mgr")')) AS has_mgr,
	       count(*) FILTER (WHERE jsonb_path_exists(f.items, '$[*] ? (@.kind != "mgr")')) AS has_non_mgr,
	       count(*) FILTER (WHERE jsonb_path_exists(f.items, '$[*] ? (@.qty == 5)')) AS has_q5
	FROM facts f
	JOIN entity_groups g ON g.entity_id = f.entity_id
	WHERE g.group_id = 3 AND g.deleted_at IS NULL
$q$);

SELECT * FROM pg_temp.check_case('scope_poison_where_eq', 'scope', $q$
	SELECT count(*) AS n, sum(f.amount) AS s
	FROM facts f
	JOIN entity_groups g ON g.entity_id = f.entity_id
	WHERE g.group_id = 3 AND g.deleted_at IS NULL
	  AND jsonb_path_exists(f.items, '$[*] ? (@.kind == "mgr")')
$q$);

SELECT * FROM pg_temp.check_case('scope_poison_where_ne', 'scope', $q$
	SELECT count(*) AS n, sum(f.amount) AS s
	FROM facts f
	JOIN entity_groups g ON g.entity_id = f.entity_id
	WHERE g.group_id = 3 AND g.deleted_at IS NULL
	  AND jsonb_path_exists(f.items, '$[*] ? (@.kind != "mgr")')
$q$);

-- 6. Single-table scan (arm single): clean range + full table with poison rows
SELECT * FROM pg_temp.check_case('single_clean_filter', 'single', $q$
	SELECT f.bucket,
	       count(*) FILTER (WHERE jsonb_path_exists(f.items, '$[*] ? (@.kind == "mgr")')) AS has_mgr,
	       count(*) FILTER (WHERE jsonb_path_exists(f.items, '$[*] ? (@.kind != "mgr")')) AS has_non_mgr,
	       count(*) FILTER (WHERE jsonb_path_exists(f.items, '$[*] ? (@.qty == 5)')) AS has_q5,
	       count(*) FILTER (WHERE jsonb_path_exists(f.items, '$[*] ? (@.qty != 5)')) AS has_ne_q5
	FROM facts f
	WHERE f.entity_id BETWEEN 1 AND 20
	GROUP BY f.bucket
$q$);

SELECT * FROM pg_temp.check_case('single_all_where_ne', 'single', $q$
	SELECT f.bucket, count(*) AS n, sum(f.amount) AS s
	FROM facts f
	WHERE jsonb_path_exists(f.items, '$[*] ? (@.kind != "mgr")')
	GROUP BY f.bucket
$q$);

SELECT * FROM pg_temp.check_case('single_all_filter_eq_ne', 'single', $q$
	SELECT count(*) AS total,
	       count(*) FILTER (WHERE f.items @? '$[*] ? (@.kind == "mgr")') AS has_mgr,
	       count(*) FILTER (WHERE f.items @? '$[*] ? (@.kind != "mgr")') AS has_non_mgr
	FROM facts f
$q$);

DROP TABLE facts, entity_groups;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
