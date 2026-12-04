\set ON_ERROR_STOP on
\pset format unaligned
SET client_min_messages = warning;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET TimeZone = 'UTC';

CREATE TABLE entity_groups (
	entity_id int NOT NULL,
	group_id int NOT NULL,
	deleted_at timestamp
) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX entity_groups_live ON entity_groups (group_id, entity_id) WHERE deleted_at IS NULL;
CREATE INDEX entity_groups_journal ON entity_groups USING sift_col (entity_id, group_id)
	WITH (track_changes = 'ctid') WHERE deleted_at IS NULL;

INSERT INTO entity_groups SELECT e, 1 + (e - 1) / 30, NULL FROM generate_series(1, 120) e;
-- Give group 3 entities 61..90 (30 entities) plus overlap with 1..5
INSERT INTO entity_groups SELECT e, 3, NULL FROM generate_series(1, 5) e;

CREATE TABLE dims (
	id int PRIMARY KEY,
	enabled bool NOT NULL,
	label text NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO dims
SELECT d, (d % 2 = 1), 'dim_' || d
FROM generate_series(1, 12) d;

CREATE TABLE facts (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	dim1_id int,
	high_card_id int NOT NULL,
	code text,
	event_date timestamp NOT NULL,
	deleted_at timestamp,
	amount float8,
	analysis jsonb,
	items jsonb
) WITH (autovacuum_enabled = false);

INSERT INTO facts
SELECT i,
       1 + (i % 120),
       CASE WHEN i % 29 = 0 THEN NULL ELSE 1 + (i % 12) END,
       i % 500,
       CASE WHEN i % 23 = 0 THEN NULL ELSE 'c' || (i % 6) END,
       TIMESTAMP '2025-01-01' + ((i - 1) / 4000) * interval '1 month' + (i % 4000) * interval '10 seconds',
       CASE WHEN i % 100 = 0 THEN TIMESTAMP '2025-04-01' ELSE NULL END,
       CASE WHEN i % 19 = 0 THEN NULL ELSE ((i % 41) * 0.5)::float8 END,
       CASE WHEN i % 31 = 0 THEN NULL
            ELSE jsonb_build_object('lang', (ARRAY['en','es','fr','de'])[1 + (i % 4)])
                 || CASE WHEN i % 5 < 2 THEN jsonb_build_object('mapped', 'yes') ELSE '{}'::jsonb END
       END,
       CASE i % 8
            WHEN 0 THEN NULL
            WHEN 1 THEN '[]'::jsonb
            WHEN 2 THEN '[{"kind":"mgr"}]'::jsonb
            WHEN 3 THEN '[{"kind":"ops"}]'::jsonb
            WHEN 4 THEN '[{"kind":"mgr"},{"kind":"ops"}]'::jsonb
            WHEN 5 THEN '[{"kind":"sys"}]'::jsonb
            WHEN 6 THEN '[{"kind":"mgr"},{"kind":"sys"}]'::jsonb
            ELSE '[{"kind":"ops"},{"kind":"sys"}]'::jsonb
       END
FROM generate_series(1, 12000) i;

CREATE INDEX facts_scope ON facts USING sift_col
	(id, entity_id, dim1_id, high_card_id, code, event_date, deleted_at, amount, analysis, items)
WITH (
	key_order = 'entity_id, event_date',
	paths = 'analysis.lang text, analysis.mapped text, items[]{kind text}',
	scope = 'group_id: entity_id -> entity_groups(entity_id, group_id)',
	track_changes = 'ctid'
);
ANALYZE entity_groups, dims, facts;

CREATE FUNCTION pg_temp.plan_of(q text) RETURNS jsonb LANGUAGE plpgsql AS $$
DECLARE result jsonb;
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, COSTS OFF, TIMING OFF, SUMMARY OFF, FORMAT JSON) ' || q INTO result;
	RETURN result->0->'Plan';
END $$;

CREATE FUNCTION pg_temp.buffers(plan jsonb) RETURNS int LANGUAGE sql AS $$
	SELECT coalesce((plan->>'Shared Hit Blocks')::int, 0) + coalesce((plan->>'Shared Read Blocks')::int, 0)
$$;

CREATE FUNCTION pg_temp.same(q text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE actual jsonb; expected jsonb;
BEGIN
	EXECUTE 'SELECT jsonb_agg(r) FROM (' || q || ') r' INTO actual;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'SELECT jsonb_agg(r) FROM (' || q || ') r' INTO expected;
	SET LOCAL sift.enable_agg = on;
	RETURN actual IS NOT DISTINCT FROM expected;
END $$;

CREATE FUNCTION pg_temp.check_summary(q text, max_buf int DEFAULT 30) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE warm jsonb; p jsonb;
BEGIN
	warm := pg_temp.plan_of(q);
	p := pg_temp.plan_of(q);
	RETURN jsonb_path_exists(p, '$.**."Custom Plan Provider" ? (@ == "Sift Scope Summary")')
		AND jsonb_path_exists(p, '$.**."Scope Source" ? (@ == "Stored summary")')
		AND jsonb_path_exists(p, '$.**."Stored Summaries Read" ? (@ >= 1)')
		AND NOT jsonb_path_exists(p, '$.**."Granules" ? (@ like_regex "^[1-9][0-9]* scanned")')
		AND pg_temp.buffers(p) < max_buf
		AND pg_temp.same(q);
END $$;

-- 1. Small-dim composition: facts JOIN entity_groups (group_id = 3) JOIN dims (enabled = true)
\set q_dims 'SELECT count(*), count(f.amount), sum(f.amount) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id JOIN dims d ON d.id = f.dim1_id WHERE g.group_id = 3 AND g.deleted_at IS NULL AND d.enabled = true'
SELECT pg_temp.check_summary(:'q_dims') AS join_dims_summary;

\set q_dims_excl 'SELECT count(*), sum(f.amount) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id JOIN dims d ON d.id = f.dim1_id WHERE g.group_id = 3 AND g.deleted_at IS NULL AND f.deleted_at IS NULL AND d.enabled = true'
SELECT pg_temp.check_summary(:'q_dims_excl') AS join_dims_excl_summary;

\set q_dims_month 'SELECT date_trunc(''month'', f.event_date) AS m, count(*), sum(f.amount) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id JOIN dims d ON d.id = f.dim1_id WHERE g.group_id = 3 AND g.deleted_at IS NULL AND d.enabled = true GROUP BY 1 ORDER BY 1'
SELECT pg_temp.check_summary(:'q_dims_month') AS join_dims_month_summary;

\set q_dims_empty 'SELECT count(*), sum(f.amount) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id JOIN dims d ON d.id = f.dim1_id WHERE g.group_id = 3 AND g.deleted_at IS NULL AND d.enabled = true AND d.id < 0'
SELECT pg_temp.check_summary(:'q_dims_empty') AS join_dims_empty_summary;

-- 2. Non-BOOL SiftScopeDim queries: INT, DICT (plain + JSONB scalar), KEY_EXISTS, ARR_FLAGS
\set q_grp_dim1 'SELECT f.dim1_id, count(*), sum(f.amount) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 3 AND g.deleted_at IS NULL GROUP BY f.dim1_id ORDER BY f.dim1_id NULLS LAST'
SELECT pg_temp.check_summary(:'q_grp_dim1') AS group_by_dim1_summary;

\set q_where_code 'SELECT count(*), sum(f.amount) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 3 AND g.deleted_at IS NULL AND f.code = ''c2'''
SELECT pg_temp.check_summary(:'q_where_code') AS where_code_summary;

\set q_where_lang 'SELECT count(*), sum(f.amount) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 3 AND g.deleted_at IS NULL AND f.analysis->>''lang'' = ''en'''
SELECT pg_temp.check_summary(:'q_where_lang') AS where_lang_summary;

\set q_where_mapped 'SELECT count(*), sum(f.amount) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 3 AND g.deleted_at IS NULL AND f.analysis ? ''mapped'''
SELECT pg_temp.check_summary(:'q_where_mapped') AS where_key_exists_summary;

\set q_arr_flags 'SELECT count(*), count(*) FILTER (WHERE jsonb_path_exists(f.items, ''$[*] ? (@.kind == "mgr")'')) AS n_mgr, count(*) FILTER (WHERE jsonb_path_exists(f.items, ''$[*] ? (@.kind == "ops")'')) AS n_ops FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 3 AND g.deleted_at IS NULL'
SELECT pg_temp.check_summary(:'q_arr_flags') AS arr_flags_filter_summary;

-- 3. Multi-column rollup: JOIN dims + FILTER(arr_flags) and JOIN dims + WHERE code
\set q_rollup_dims_flags 'SELECT count(*), count(*) FILTER (WHERE jsonb_path_exists(f.items, ''$[*] ? (@.kind == "mgr")'')) AS n_mgr FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id JOIN dims d ON d.id = f.dim1_id WHERE g.group_id = 3 AND g.deleted_at IS NULL AND d.enabled = true'
SELECT pg_temp.check_summary(:'q_rollup_dims_flags') AS rollup_dims_flags_summary;

\set q_rollup_dims_code 'SELECT count(*), sum(f.amount) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id JOIN dims d ON d.id = f.dim1_id WHERE g.group_id = 3 AND g.deleted_at IS NULL AND d.enabled = true AND f.code = ''c2'''
SELECT pg_temp.check_summary(:'q_rollup_dims_code') AS rollup_dims_code_summary;

-- 4. Live DML parity: UPDATE dims, DELETE facts, INSERT facts (MVCC + live overlay)
UPDATE dims SET enabled = NOT enabled WHERE id IN (2, 3, 5);
SELECT pg_temp.check_summary(:'q_dims') AS after_update_dims;
SELECT pg_temp.check_summary(:'q_rollup_dims_flags') AS after_update_dims_rollup;

DELETE FROM facts WHERE id IN (61, 62, 63, 181, 182);
INSERT INTO facts VALUES
	(90001, 61, 2, 1, 'c2', TIMESTAMP '2025-02-15 12:00:00', NULL, 100.5, '{"lang":"en","mapped":"yes"}'::jsonb, '[{"kind":"mgr"}]'::jsonb),
	(90002, 62, 3, 2, 'c1', TIMESTAMP '2025-02-16 12:00:00', NULL, 25.0, '{"lang":"fr"}'::jsonb, '[{"kind":"ops"}]'::jsonb),
	(90003, 63, NULL, 3, 'c2', TIMESTAMP '2025-03-05 12:00:00', NULL, 50.0, '{"lang":"en"}'::jsonb, '[{"kind":"mgr"},{"kind":"ops"}]'::jsonb);

SELECT pg_temp.check_summary(:'q_dims', 60) AS after_dml_join_dims;
SELECT pg_temp.check_summary(:'q_grp_dim1', 60) AS after_dml_grp_dim1;
SELECT pg_temp.check_summary(:'q_where_code', 60) AS after_dml_where_code;
SELECT pg_temp.check_summary(:'q_where_lang', 60) AS after_dml_where_lang;
SELECT pg_temp.check_summary(:'q_where_mapped', 60) AS after_dml_where_mapped;
SELECT pg_temp.check_summary(:'q_arr_flags', 60) AS after_dml_arr_flags;
SELECT pg_temp.check_summary(:'q_rollup_dims_flags', 60) AS after_dml_rollup_flags;

-- MVCC inside a rolled-back transaction
BEGIN;
UPDATE dims SET enabled = false WHERE id = 2;
DELETE FROM facts WHERE id = 90001;
SELECT pg_temp.same(:'q_dims') AS tx_mvcc_dims_parity;
SELECT pg_temp.same(:'q_where_code') AS tx_mvcc_code_parity;
ROLLBACK;
SELECT pg_temp.same(:'q_dims') AS post_rollback_dims_parity;

-- 5. Graceful fallback when dimension overflows cardinality cap or is unsliced
\set q_high_card 'SELECT f.high_card_id, count(*) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 3 AND g.deleted_at IS NULL GROUP BY f.high_card_id ORDER BY f.high_card_id LIMIT 10'
SELECT pg_temp.same(:'q_high_card') AS high_card_fallback_parity;

\set q_unsliced 'SELECT count(*) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 3 AND g.deleted_at IS NULL AND f.analysis->>''other'' = ''x'''
SELECT pg_temp.same(:'q_unsliced') AS unsliced_fallback_parity;


-- 6. The scan of the scope (not its stored summary) composes the small dimension: a window of days (not of months) and the label of the dimension in the output, so each group of the
-- scan takes the keys of the joined dimension and its label; the answers are the heap's
CREATE FUNCTION pg_temp.scope_summary(q text) RETURNS boolean LANGUAGE plpgsql AS $$
BEGIN
	RETURN jsonb_path_exists(pg_temp.plan_of(q), '$.**."Custom Plan Provider" ? (@ == "Sift Scope Summary")') AND pg_temp.same(q);
END $$;
\set q_scan_label 'SELECT d.label, count(*), sum(f.amount) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id JOIN dims d ON d.id = f.dim1_id WHERE g.group_id = 3 AND g.deleted_at IS NULL AND d.enabled AND f.event_date >= ''2025-01-15'' AND f.event_date < ''2025-02-10'' GROUP BY d.label ORDER BY d.label'
SELECT pg_temp.scope_summary(:'q_scan_label') AS scan_dim_label;
\set q_scan_days 'SELECT count(*), sum(f.amount) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id JOIN dims d ON d.id = f.dim1_id WHERE g.group_id = 3 AND g.deleted_at IS NULL AND d.enabled AND f.event_date >= ''2025-01-15'' AND f.event_date < ''2025-02-10'''
SELECT pg_temp.scope_summary(:'q_scan_days') AS scan_dim_days;

DROP TABLE facts, dims, entity_groups;
