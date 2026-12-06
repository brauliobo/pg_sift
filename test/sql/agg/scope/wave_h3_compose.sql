-- Wave H3: multi-column & expression dim GROUP BY, PK functional dependency, LEFT JOIN dim
-- composition, UNION ALL dims (valid + duplicate PK fallback), active-FK overflow retry,
-- MIN/MAX over dim & rollup cells, key_rels non-key grouping, and scope_topk overlap + dim enrich.
\set ON_ERROR_STOP on
\pset format unaligned
SET client_min_messages = warning;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET TimeZone = 'UTC';

CREATE TABLE groups (id int PRIMARY KEY, tier text NOT NULL, region text NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO groups VALUES (1, 'pro', 'us'), (2, 'pro', 'eu'), (3, 'ent', 'us'), (4, 'free', 'apac');

CREATE TABLE members (entity_id int NOT NULL, group_id int NOT NULL, deleted_at timestamp) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX members_live ON members (group_id, entity_id) WHERE deleted_at IS NULL;
CREATE INDEX members_journal ON members USING sift_col (entity_id, group_id) WITH (track_changes = 'ctid') WHERE deleted_at IS NULL;
INSERT INTO members SELECT e, 1 + (e - 1) / 30, NULL FROM generate_series(1, 120) e;
-- Entities 1..5 belong to both group 1 and group 3 for scope_topk overlap tests
INSERT INTO members SELECT e, 3, NULL FROM generate_series(1, 5) e ON CONFLICT DO NOTHING;

CREATE TABLE dims (id int PRIMARY KEY, tier text NOT NULL, region text NOT NULL, label text NOT NULL, enabled bool NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO dims SELECT d, CASE WHEN d % 3 = 0 THEN 'gold' WHEN d % 3 = 1 THEN 'silver' ELSE 'bronze' END,
	CASE WHEN d % 2 = 0 THEN 'west' ELSE 'east' END, 'dim_' || d, (d % 2 = 1) FROM generate_series(1, 12) d;

-- 4500 rows (> 4096 SIFT_SCOPE_DIM_JOIN_MAX_KEYS) to exercise overflow active-FK retry
CREATE TABLE dims_big (id int PRIMARY KEY, tier text NOT NULL, enabled bool NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO dims_big SELECT d, 'tier_' || (d % 4), (d % 3 = 0) FROM generate_series(1, 4500) d;
CREATE TABLE dims_hi (id int PRIMARY KEY, tier text NOT NULL, enabled bool NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO dims_hi SELECT d, 'hi_' || (d % 4), (d % 2 = 0) FROM generate_series(5001, 5500) d;

CREATE TABLE dims_a (id int PRIMARY KEY, kind text NOT NULL, enabled bool NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO dims_a SELECT d, 'k' || (d % 3), (d % 2 = 1) FROM generate_series(1, 6) d;
CREATE TABLE dims_b (id int PRIMARY KEY, kind text NOT NULL, enabled bool NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO dims_b SELECT d, 'k' || (d % 3), (d % 2 = 0) FROM generate_series(7, 12) d;
CREATE TABLE dims_dup (id int NOT NULL, kind text NOT NULL, enabled bool NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO dims_dup VALUES (1, 'dup', true), (2, 'ok', true);

CREATE TABLE fk_dims (id int PRIMARY KEY, label text NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO fk_dims SELECT d, 'fk_' || d FROM generate_series(1, 12) d;
CREATE TABLE dims_empty (id int PRIMARY KEY, tier text NOT NULL) WITH (autovacuum_enabled = false);

CREATE TABLE facts (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	dim1_id int,
	fk_dim_id int NOT NULL REFERENCES fk_dims(id),
	code text,
	event_date timestamp NOT NULL,
	amount float8,
	note text NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO facts
SELECT i,
	1 + (i % 120),
	CASE WHEN i % 29 = 0 THEN NULL WHEN i % 47 = 0 THEN 99 ELSE 1 + (i % 12) END,
	1 + (i % 12),
	CASE WHEN i % 23 = 0 THEN NULL ELSE 'c' || (i % 6) END,
	TIMESTAMP '2025-01-01' + ((i - 1) / 3000) * interval '1 month' + (i % 3000) * interval '20 seconds',
	CASE WHEN i % 19 = 0 THEN NULL ELSE ((i % 41) * 0.5)::float8 END,
	'n_' || i
FROM generate_series(1, 9000) i;

CREATE INDEX facts_scope ON facts USING sift_col
	(id, entity_id, dim1_id, fk_dim_id, code, event_date, amount)
WITH (
	key_order = 'entity_id, event_date',
	scope = 'group_id: entity_id -> members(entity_id, group_id)',
	track_changes = 'ctid'
);
ANALYZE groups, members, dims, dims_big, dims_hi, dims_a, dims_b, dims_dup, dims_empty, fk_dims, facts;

-- Native sift_table with key_order + scope + UNIQUE(id) for summary & Top-K parity
CREATE TABLE facts_tbl (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	dim1_id int,
	fk_dim_id int NOT NULL,
	event_date timestamp NOT NULL,
	amount float8,
	note text NOT NULL
) USING sift_table WITH (autovacuum_enabled = false);
SELECT sift.table_set_option('facts_tbl', 'key_order', 'entity_id, event_date') IS NOT NULL AS tbl_key_set;
SELECT sift.table_set_option('facts_tbl', 'scope', 'group_id: entity_id -> members(entity_id, group_id)') IS NOT NULL AS tbl_scope_set;
INSERT INTO facts_tbl SELECT id, entity_id, dim1_id, fk_dim_id, event_date, amount, note FROM facts WHERE id <= 3000;
VACUUM (FREEZE, ANALYZE) facts_tbl;

CREATE FUNCTION pg_temp.plan_of(q text) RETURNS jsonb LANGUAGE plpgsql AS $$
DECLARE result jsonb;
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, FORMAT JSON) ' || q INTO result;
	RETURN result->0->'Plan';
END $$;

CREATE FUNCTION pg_temp.same(q text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE actual jsonb; expected jsonb;
BEGIN
	EXECUTE 'SELECT jsonb_agg(r) FROM (' || q || ') r' INTO actual;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'SELECT jsonb_agg(r) FROM (' || q || ') r' INTO expected;
	SET LOCAL sift.enable_agg = on;
	RETURN actual IS NOT DISTINCT FROM expected;
END $$;

CREATE FUNCTION pg_temp.check_summary(q text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE p jsonb;
BEGIN
	PERFORM pg_temp.plan_of(q);
	p := pg_temp.plan_of(q);
	RETURN jsonb_path_exists(p, '$.**."Custom Plan Provider" ? (@ == "Sift Scope Summary")')
		AND jsonb_path_exists(p, '$.**."Scope Source" ? (@ == "Stored summary")')
		AND jsonb_path_exists(p, '$.**."Stored Summaries Read" ? (@ >= 1)')
		AND NOT jsonb_path_exists(p, '$.**."Granules" ? (@ like_regex "^[1-9][0-9]* scanned")')
		AND pg_temp.same(q);
END $$;

CREATE FUNCTION pg_temp.check_topk(q text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE p jsonb;
BEGIN
	p := pg_temp.plan_of(q);
	RETURN jsonb_path_exists(p, '$.**."Custom Plan Provider" ? (@ == "Sift Scope Summary")')
		AND jsonb_path_exists(p, '$.**."Scope Source" ? (@ == "Stored Top-N")')
		AND pg_temp.same(q);
END $$;

-- 1. Multi-column and expression GROUP BY + PK functional dependency on small dims
SELECT label, pg_temp.check_summary(q) AS ok FROM (VALUES
	('dim_multi_cols', 'SELECT d.tier, d.region, count(*), sum(f.amount) FROM facts f JOIN members m ON m.entity_id = f.entity_id JOIN dims d ON d.id = f.dim1_id WHERE m.group_id = 3 AND m.deleted_at IS NULL GROUP BY d.tier, d.region ORDER BY 1, 2'),
	('dim_expr_group', 'SELECT lower(d.tier || ''_'' || d.region), count(*) FROM facts f JOIN members m ON m.entity_id = f.entity_id JOIN dims d ON d.id = f.dim1_id WHERE m.group_id = 3 AND m.deleted_at IS NULL GROUP BY 1 ORDER BY 1'),
	('dim_pk_fd_expr', 'SELECT d.id, upper(d.label), count(*) FROM facts f JOIN members m ON m.entity_id = f.entity_id JOIN dims d ON d.id = f.dim1_id WHERE m.group_id = 3 AND m.deleted_at IS NULL GROUP BY d.id ORDER BY 1'),
	('dim_month_multi', 'SELECT date_trunc(''month'', f.event_date), d.tier, count(*), sum(f.amount) FROM facts f JOIN members m ON m.entity_id = f.entity_id JOIN dims d ON d.id = f.dim1_id WHERE m.group_id = 3 AND m.deleted_at IS NULL GROUP BY 1, 2 ORDER BY 1, 2')
) c(label, q) ORDER BY label;

-- 2. LEFT JOIN dim composition: NULL FKs, missing dim PK, COALESCE outputs, and FILTER
SELECT label, pg_temp.check_summary(q) AS ok FROM (VALUES
	('left_dim_group', 'SELECT d.tier, count(*), sum(f.amount) FROM facts f JOIN members m ON m.entity_id = f.entity_id LEFT JOIN dims d ON d.id = f.dim1_id WHERE m.group_id = 3 AND m.deleted_at IS NULL GROUP BY d.tier ORDER BY 1 NULLS LAST'),
	('left_dim_coalesce', 'SELECT coalesce(d.tier, ''missing''), count(*) FROM facts f JOIN members m ON m.entity_id = f.entity_id LEFT JOIN dims d ON d.id = f.dim1_id WHERE m.group_id = 3 AND m.deleted_at IS NULL GROUP BY 1 ORDER BY 1'),
	('left_dim_filter', 'SELECT count(*) FILTER (WHERE d.enabled), count(*) FILTER (WHERE coalesce(d.enabled, false)) FROM facts f JOIN members m ON m.entity_id = f.entity_id LEFT JOIN dims d ON d.id = f.dim1_id WHERE m.group_id = 3 AND m.deleted_at IS NULL')
) c(label, q) ORDER BY label;

-- 3. UNION ALL subquery and CTE small dims (unique PKs use summary; duplicate PKs fall back to join)
SELECT pg_temp.check_summary('SELECT u.kind, count(*), sum(f.amount) FROM facts f JOIN members m ON m.entity_id = f.entity_id JOIN (SELECT id, kind, enabled FROM dims_a UNION ALL SELECT id, kind, enabled FROM dims_b) u ON u.id = f.dim1_id WHERE m.group_id = 3 AND m.deleted_at IS NULL GROUP BY u.kind ORDER BY 1') AS union_subquery_summary;
SELECT pg_temp.check_summary('WITH u AS MATERIALIZED (SELECT id, kind, enabled FROM dims_a UNION ALL SELECT id, kind, enabled FROM dims_b) SELECT u.kind, count(*) FROM facts f JOIN members m ON m.entity_id = f.entity_id JOIN u ON u.id = f.dim1_id WHERE m.group_id = 3 AND m.deleted_at IS NULL AND u.enabled GROUP BY u.kind ORDER BY 1') AS union_cte_summary;
SELECT pg_temp.same('SELECT u.kind, count(*) FROM facts f JOIN members m ON m.entity_id = f.entity_id JOIN (SELECT id, kind, enabled FROM dims_a UNION ALL SELECT id, kind, enabled FROM dims_dup) u ON u.id = f.dim1_id WHERE m.group_id = 3 AND m.deleted_at IS NULL GROUP BY u.kind ORDER BY 1') AS union_dup_pk_fallback_same;

-- 4. Active-FK overflow retry (> 4096 rows in dims_big, <= 12 active FKs in cubes)
SELECT pg_temp.check_summary('SELECT b.tier, count(*), sum(f.amount) FROM facts f JOIN members m ON m.entity_id = f.entity_id JOIN dims_big b ON b.id = f.dim1_id WHERE m.group_id = 3 AND m.deleted_at IS NULL GROUP BY b.tier ORDER BY 1') AS overflow_retry_summary;
SELECT pg_temp.check_summary('SELECT count(*) FILTER (WHERE b.enabled), count(*) FROM facts f JOIN members m ON m.entity_id = f.entity_id JOIN dims_big b ON b.id = f.dim1_id WHERE m.group_id = 3 AND m.deleted_at IS NULL') AS overflow_retry_filter_summary;
SELECT pg_temp.check_summary('SELECT count(*), sum(f.amount) FROM facts f JOIN members m ON m.entity_id = f.entity_id LEFT JOIN (SELECT id, tier FROM dims_big UNION ALL SELECT id, tier FROM dims_hi) u ON u.id = f.dim1_id WHERE m.group_id = 3 AND m.deleted_at IS NULL') AS overflow_left_union_uniq_summary;
SELECT pg_temp.same('SELECT count(*), sum(f.amount) FROM facts f JOIN members m ON m.entity_id = f.entity_id LEFT JOIN (SELECT id, tier FROM dims_big UNION ALL SELECT id, kind FROM dims_a) u ON u.id = f.dim1_id WHERE m.group_id = 3 AND m.deleted_at IS NULL') AS overflow_left_union_dup_same;

-- 5. MIN / MAX over dim and rollup cells
SELECT label, pg_temp.check_summary(q) AS ok FROM (VALUES
	('minmax_dim_group', 'SELECT d.tier, min(f.amount), max(f.amount), count(*) FROM facts f JOIN members m ON m.entity_id = f.entity_id JOIN dims d ON d.id = f.dim1_id WHERE m.group_id = 3 AND m.deleted_at IS NULL GROUP BY d.tier ORDER BY 1'),
	('minmax_rollup', 'SELECT d.tier, min(f.amount), max(f.amount) FROM facts f JOIN members m ON m.entity_id = f.entity_id JOIN dims d ON d.id = f.dim1_id WHERE m.group_id = 3 AND m.deleted_at IS NULL AND f.code = ''c2'' GROUP BY d.tier ORDER BY 1')
) c(label, q) ORDER BY label;

-- 6. key_rels non-key grouping (tier, region, month + key_rel, DISTINCT keys)
SET sift.agg_force = on;
SELECT pg_temp.check_summary('SELECT g.tier, g.region, count(*), count(DISTINCT m.group_id), sum(f.amount) FROM facts f JOIN members m ON m.entity_id = f.entity_id JOIN groups g ON g.id = m.group_id WHERE m.deleted_at IS NULL GROUP BY g.tier, g.region ORDER BY 1, 2') AS kr_multi_group_summary;
SELECT pg_temp.check_summary('SELECT date_trunc(''month'', f.event_date), g.tier, count(*), sum(f.amount) FROM facts f JOIN members m ON m.entity_id = f.entity_id JOIN groups g ON g.id = m.group_id WHERE m.deleted_at IS NULL GROUP BY 1, 2 ORDER BY 1, 2') AS kr_month_group_summary;
RESET sift.agg_force;

-- 7. scope_topk multi-key overlap deduplication (groups 1 and 3 overlap on entities 1..5) + dim enrichment
SELECT label, pg_temp.check_topk(q) AS ok FROM (VALUES
	('topk_multi_once', 'SELECT f.id, f.entity_id, f.event_date FROM facts f WHERE f.entity_id IN (SELECT m.entity_id FROM members m WHERE m.group_id IN (1, 3) AND m.deleted_at IS NULL) ORDER BY f.event_date DESC, f.id DESC LIMIT 8'),
	('topk_dim_stored', 'SELECT f.id, f.event_date, fk.label FROM facts f JOIN members m ON m.entity_id = f.entity_id JOIN fk_dims fk ON fk.id = f.fk_dim_id WHERE m.group_id = 1 AND m.deleted_at IS NULL ORDER BY f.event_date DESC, f.id DESC LIMIT 6'),
	('topk_dim_left_expr_fetch', 'SELECT f.id, f.event_date, upper(d.label), f.note FROM facts f JOIN members m ON m.entity_id = f.entity_id LEFT JOIN dims d ON d.id = f.dim1_id WHERE m.group_id = 3 AND m.deleted_at IS NULL ORDER BY f.event_date DESC, f.id DESC LIMIT 6')
) c(label, q) ORDER BY label;

-- 8. Live DML parity for MIN/MAX, dim updates, and MVCC rollback
DELETE FROM facts WHERE id IN (61, 62, 63, 181);
INSERT INTO facts VALUES (99001, 61, 2, 3, 'c2', TIMESTAMP '2025-02-15 12:00:00', 999.5, 'new1');
SELECT pg_temp.same('SELECT d.tier, min(f.amount), max(f.amount), count(*) FROM facts f JOIN members m ON m.entity_id = f.entity_id JOIN dims d ON d.id = f.dim1_id WHERE m.group_id = 3 AND m.deleted_at IS NULL GROUP BY d.tier ORDER BY 1') AS post_dml_minmax_same;
BEGIN;
UPDATE dims SET tier = 'vip' WHERE id = 2;
SELECT pg_temp.same('SELECT d.tier, count(*), sum(f.amount) FROM facts f JOIN members m ON m.entity_id = f.entity_id LEFT JOIN dims d ON d.id = f.dim1_id WHERE m.group_id = 3 AND m.deleted_at IS NULL GROUP BY d.tier ORDER BY 1 NULLS LAST') AS tx_left_same;
ROLLBACK;

-- 9. Edge cases: empty lookup, empty scope, raising predicate refusal, and duplicate dim PK refusal
SELECT pg_temp.check_summary('SELECT de.tier, count(*), sum(f.amount) FROM facts f JOIN members m ON m.entity_id = f.entity_id LEFT JOIN dims_empty de ON de.id = f.dim1_id WHERE m.group_id = 3 AND m.deleted_at IS NULL GROUP BY de.tier ORDER BY 1 NULLS LAST') AS empty_left_summary;
SELECT pg_temp.check_summary('SELECT de.tier, count(*) FROM facts f JOIN members m ON m.entity_id = f.entity_id JOIN dims_empty de ON de.id = f.dim1_id WHERE m.group_id = 3 AND m.deleted_at IS NULL GROUP BY de.tier') AS empty_inner_summary;
SELECT pg_temp.check_summary('SELECT d.tier, count(*), sum(f.amount) FROM facts f JOIN members m ON m.entity_id = f.entity_id LEFT JOIN dims d ON d.id = f.dim1_id WHERE m.group_id = 999 AND m.deleted_at IS NULL GROUP BY d.tier') AS empty_scope_summary;
INSERT INTO dims_dup VALUES (2, 'dup2', true);
SELECT pg_temp.same('SELECT dd.kind, count(*) FROM facts f JOIN members m ON m.entity_id = f.entity_id LEFT JOIN dims_dup dd ON dd.id = f.dim1_id WHERE m.group_id = 3 AND m.deleted_at IS NULL GROUP BY dd.kind ORDER BY 1 NULLS LAST') AS dup_pk_left_same;
SELECT pg_temp.same('SELECT count(*) FROM facts f JOIN members m ON m.entity_id = f.entity_id LEFT JOIN dims d ON d.id = f.dim1_id AND 100 / (d.id - 99) > 0 WHERE m.group_id = 3 AND m.deleted_at IS NULL AND coalesce(d.id, 0) >= 0') AS raising_dim_join_same;

-- 10. Native sift_table parity for LEFT JOIN dim_compose, key_rels grouping, and Top-K dim enrichment
SELECT pg_temp.same('SELECT d.tier, count(*), sum(f.amount) FROM facts_tbl f JOIN members m ON m.entity_id = f.entity_id LEFT JOIN dims d ON d.id = f.dim1_id WHERE m.group_id = 3 AND m.deleted_at IS NULL GROUP BY d.tier ORDER BY 1 NULLS LAST') AS tbl_left_dim_same;
SELECT pg_temp.same('SELECT g.tier, count(*), count(DISTINCT m.group_id) FROM facts_tbl f JOIN members m ON m.entity_id = f.entity_id JOIN groups g ON g.id = m.group_id WHERE m.deleted_at IS NULL GROUP BY g.tier ORDER BY 1') AS tbl_key_rels_same;
SELECT pg_temp.same('SELECT f.id, f.event_date, upper(d.label), f.note FROM facts_tbl f JOIN members m ON m.entity_id = f.entity_id LEFT JOIN dims d ON d.id = f.dim1_id WHERE m.group_id = 3 AND m.deleted_at IS NULL ORDER BY f.event_date DESC, f.id DESC LIMIT 5') AS tbl_topk_same;

-- 11. Representative EXPLAIN (COSTS OFF) plan shapes
\pset format aligned
EXPLAIN (COSTS OFF)
SELECT d.tier, d.region, count(*), sum(f.amount)
FROM facts f JOIN members m ON m.entity_id = f.entity_id LEFT JOIN dims d ON d.id = f.dim1_id
WHERE m.group_id = 3 AND m.deleted_at IS NULL
GROUP BY d.tier, d.region;

SET sift.agg_force = on;
EXPLAIN (COSTS OFF)
SELECT date_trunc('month', f.event_date), g.tier, count(*), sum(f.amount)
FROM facts f JOIN members m ON m.entity_id = f.entity_id JOIN groups g ON g.id = m.group_id
WHERE m.deleted_at IS NULL
GROUP BY 1, 2;
RESET sift.agg_force;

EXPLAIN (COSTS OFF)
SELECT f.id, f.event_date, fk.label
FROM facts f JOIN members m ON m.entity_id = f.entity_id JOIN fk_dims fk ON fk.id = f.fk_dim_id
WHERE m.group_id = 1 AND m.deleted_at IS NULL
ORDER BY f.event_date DESC, f.id DESC LIMIT 6;

-- 12. numeric(12, 2) NaN aside-value parity (settled, live overlay, and post-VACUUM)
\pset format unaligned
CREATE TABLE num_facts (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	dim1_id int,
	event_date timestamp NOT NULL,
	v numeric(12, 2)
) WITH (autovacuum_enabled = false);

INSERT INTO num_facts
SELECT i,
	1 + (i % 60),
	1 + (i % 12),
	TIMESTAMP '2025-01-01' + (i % 60) * interval '1 hour',
	CASE
		WHEN (1 + (i % 60)) BETWEEN 31 AND 60 AND i % 17 = 0 THEN 'NaN'::numeric(12, 2)
		WHEN i % 13 = 0 THEN NULL
		ELSE ((i % 41) * 1.25)::numeric(12, 2)
	END
FROM generate_series(1, 600) i;

CREATE INDEX num_facts_scope ON num_facts USING sift_col
	(id, entity_id, dim1_id, event_date, v)
WITH (
	key_order = 'entity_id, event_date',
	scope = 'group_id: entity_id -> members(entity_id, group_id)',
	track_changes = 'ctid'
);
ANALYZE num_facts;

SELECT pg_temp.check_summary('SELECT count(nf.v), sum(nf.v), avg(nf.v), min(nf.v), max(nf.v) FROM num_facts nf JOIN members m ON m.entity_id = nf.entity_id WHERE m.group_id = 1 AND m.deleted_at IS NULL') AS num_clean_group1_summary;
SELECT pg_temp.check_summary('SELECT d.tier, count(nf.v), sum(nf.v), avg(nf.v), min(nf.v), max(nf.v) FROM num_facts nf JOIN members m ON m.entity_id = nf.entity_id LEFT JOIN dims d ON d.id = nf.dim1_id WHERE m.group_id = 1 AND m.deleted_at IS NULL GROUP BY d.tier ORDER BY 1 NULLS LAST') AS num_clean_dim_summary;
SELECT pg_temp.same('SELECT count(nf.v), sum(nf.v), avg(nf.v), min(nf.v), max(nf.v) FROM num_facts nf JOIN members m ON m.entity_id = nf.entity_id WHERE m.group_id = 2 AND m.deleted_at IS NULL') AS num_settled_nan_same;
SELECT pg_temp.same('SELECT d.tier, count(nf.v), sum(nf.v), avg(nf.v), min(nf.v), max(nf.v) FROM num_facts nf JOIN members m ON m.entity_id = nf.entity_id LEFT JOIN dims d ON d.id = nf.dim1_id WHERE m.group_id = 2 AND m.deleted_at IS NULL GROUP BY d.tier ORDER BY 1 NULLS LAST') AS num_settled_nan_dim_same;
SELECT pg_temp.same('SELECT count(*) FILTER (WHERE nf.v > 10) FROM num_facts nf JOIN members m ON m.entity_id = nf.entity_id WHERE m.group_id = 2 AND m.deleted_at IS NULL') AS num_settled_nan_bin_same;

-- Live-overlay NaN inserted into group 1 before VACUUM
INSERT INTO num_facts VALUES (10001, 6, 1, TIMESTAMP '2025-01-05 00:00:00', 'NaN'::numeric(12, 2));
SELECT pg_temp.same('SELECT count(nf.v), sum(nf.v), avg(nf.v), min(nf.v), max(nf.v) FROM num_facts nf JOIN members m ON m.entity_id = nf.entity_id WHERE m.group_id = 1 AND m.deleted_at IS NULL') AS num_live_nan_same;
SELECT pg_temp.same('SELECT d.tier, count(nf.v), sum(nf.v), avg(nf.v), min(nf.v), max(nf.v) FROM num_facts nf JOIN members m ON m.entity_id = nf.entity_id LEFT JOIN dims d ON d.id = nf.dim1_id WHERE m.group_id = 1 AND m.deleted_at IS NULL GROUP BY d.tier ORDER BY 1 NULLS LAST') AS num_live_nan_dim_same;

-- Settled NaN after VACUUM (FREEZE, ANALYZE)
VACUUM (FREEZE, ANALYZE) num_facts;
SELECT pg_temp.same('SELECT count(nf.v), sum(nf.v), avg(nf.v), min(nf.v), max(nf.v) FROM num_facts nf JOIN members m ON m.entity_id = nf.entity_id WHERE m.group_id = 1 AND m.deleted_at IS NULL') AS num_vacuum_nan_same;
SELECT pg_temp.same('SELECT d.tier, count(nf.v), sum(nf.v), avg(nf.v), min(nf.v), max(nf.v) FROM num_facts nf JOIN members m ON m.entity_id = nf.entity_id LEFT JOIN dims d ON d.id = nf.dim1_id WHERE m.group_id = 1 AND m.deleted_at IS NULL GROUP BY d.tier ORDER BY 1 NULLS LAST') AS num_vacuum_nan_dim_same;

-- Native sift_table numeric(12, 2) live-overlay NaN before VACUUM and settled NaN after VACUUM
CREATE TABLE num_members (entity_id int NOT NULL, group_id int NOT NULL, PRIMARY KEY (entity_id, group_id)) WITH (autovacuum_enabled = false);
INSERT INTO num_members SELECT e, 1 + (e - 1) / 30 FROM generate_series(1, 60) e;
CREATE TABLE num_members_src (entity_id int);
CREATE INDEX num_members_journal ON num_members_src USING sift_col (entity_id)
	WITH (scope = 'group_id: entity_id -> num_members(entity_id, group_id)', track_changes = 'ctid');
ANALYZE num_members;

CREATE TABLE num_tbl (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	dim1_id int,
	event_date timestamp NOT NULL,
	v numeric(12, 2)
) USING sift_table WITH (autovacuum_enabled = false);
SELECT sift.table_set_option('num_tbl', 'key_order', 'entity_id, event_date') IS NOT NULL AS num_tbl_key_set;
SELECT sift.table_set_option('num_tbl', 'scope', 'group_id: entity_id -> num_members(entity_id, group_id)') IS NOT NULL AS num_tbl_scope_set;
INSERT INTO num_tbl SELECT id, entity_id, dim1_id, event_date, v FROM num_facts WHERE id <= 600 AND entity_id <= 30;
VACUUM (FREEZE, ANALYZE) num_tbl;
SET sift.agg_force = on;
SELECT pg_temp.check_summary('SELECT count(nt.v), sum(nt.v), avg(nt.v), min(nt.v), max(nt.v) FROM num_tbl nt JOIN num_members m ON m.entity_id = nt.entity_id WHERE m.group_id = 1') AS num_tbl_clean_summary;
INSERT INTO num_tbl VALUES (10001, 6, 1, TIMESTAMP '2025-01-05 00:00:00', 'NaN'::numeric(12, 2));
SELECT pg_temp.same('SELECT count(nt.v), sum(nt.v), avg(nt.v), min(nt.v), max(nt.v) FROM num_tbl nt JOIN num_members m ON m.entity_id = nt.entity_id WHERE m.group_id = 1') AS num_tbl_live_nan_same;
VACUUM (FREEZE, ANALYZE) num_tbl;
SELECT pg_temp.same('SELECT count(nt.v), sum(nt.v), avg(nt.v), min(nt.v), max(nt.v) FROM num_tbl nt JOIN num_members m ON m.entity_id = nt.entity_id WHERE m.group_id = 1') AS num_tbl_vacuum_nan_same;
RESET sift.agg_force;

DROP TABLE num_tbl, num_members_src, num_members, num_facts, facts_tbl, facts, fk_dims, dims_empty, dims_dup, dims_b, dims_a, dims_hi, dims_big, dims, members, groups;
