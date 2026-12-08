-- The stored summary of a scope answers more shapes of statement: GROUP BY GROUPING SETS of one set, dim IN (...) and dim <> ALL (...) of constants and parameters, an IN sub-select
-- of the scope with a small dimension joined, count(DISTINCT pk) and count(col) of a column that is never NULL, a parameter in GROUP BY, the two paths of a LEFT JOIN that drop the NULL
-- member, and an inlined CTE that returns parent.* whose columns no reader names. Each statement returns the rows of sift.enable_agg = off.
\set ON_ERROR_STOP on
\pset format unaligned
SET client_min_messages = warning;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET TimeZone = 'UTC';

CREATE TABLE links (member_id int NOT NULL, group_id int NOT NULL, deleted_at timestamp) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX links_live ON links (group_id, member_id) WHERE deleted_at IS NULL;
CREATE INDEX links_journal ON links USING sift_col (member_id, group_id) WITH (track_changes = 'ctid') WHERE deleted_at IS NULL;
INSERT INTO links SELECT m, 1 + (m - 1) / 30, NULL FROM generate_series(1, 120) m;
INSERT INTO links SELECT m, 3, NULL FROM generate_series(1, 5) m;

CREATE TABLE dims (id int PRIMARY KEY, enabled bool NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO dims SELECT d, d % 2 = 1 FROM generate_series(1, 12) d;

CREATE TABLE facts (
	id int PRIMARY KEY,
	member_id int NOT NULL,
	dim_id int REFERENCES dims (id),
	code text,
	event_date timestamp NOT NULL,
	amount float8
) WITH (autovacuum_enabled = false);
INSERT INTO facts
SELECT i, 1 + (i % 120), CASE WHEN i % 29 = 0 THEN NULL ELSE 1 + (i % 12) END, CASE WHEN i % 23 = 0 THEN NULL ELSE 'c' || (i % 6) END,
	TIMESTAMP '2025-01-01' + ((i - 1) / 4000) * interval '1 month' + (i % 4000) * interval '10 seconds', CASE WHEN i % 19 = 0 THEN NULL ELSE ((i % 41) * 0.5)::float8 END
FROM generate_series(1, 12000) i;
CREATE INDEX facts_scope ON facts USING sift_col (id, member_id, dim_id, code, event_date, amount)
WITH (key_order = 'member_id, event_date', scope = 'group_id: member_id -> links(member_id, group_id)', track_changes = 'ctid');
ANALYZE links, dims, facts;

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

-- the summary answers: the node reads a stored summary and scans no granule
CREATE FUNCTION pg_temp.summary(q text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE p jsonb;
BEGIN
	PERFORM pg_temp.plan_of(q);
	p := pg_temp.plan_of(q);
	RETURN jsonb_path_exists(p, '$.**."Custom Plan Provider" ? (@ == "Sift Scope Summary")')
		AND jsonb_path_exists(p, '$.**."Scope Source" ? (@ == "Stored summary")')
		AND NOT jsonb_path_exists(p, '$.**."Granules" ? (@ like_regex "^[1-9][0-9]* scanned")');
END $$;

CREATE FUNCTION pg_temp.check(q text) RETURNS text LANGUAGE sql AS $$
	SELECT CASE WHEN NOT pg_temp.same(q) THEN 'differs' WHEN pg_temp.summary(q) THEN 'summary' ELSE 'other plan' END
$$;

\set b 'FROM facts f JOIN links l ON l.member_id = f.member_id WHERE l.group_id = 3 AND l.deleted_at IS NULL'

-- 1. GROUP BY GROUPING SETS of one set is that GROUP BY; more sets, the empty set or GROUPING() keep their plan
SELECT pg_temp.check('SELECT f.dim_id, count(*), sum(f.amount) ' || :'b' || ' GROUP BY GROUPING SETS ((f.dim_id)) ORDER BY 1') AS one_set;
SELECT pg_temp.check('SELECT f.dim_id, count(*) ' || :'b' || ' GROUP BY GROUPING SETS ((f.dim_id, f.dim_id)) ORDER BY 1') AS one_set_twice;
SELECT pg_temp.check('SELECT f.dim_id, count(*) ' || :'b' || ' GROUP BY DISTINCT GROUPING SETS ((f.dim_id), (f.dim_id)) ORDER BY 1') AS distinct_sets_alike;
SELECT pg_temp.same('SELECT f.dim_id, count(*) ' || :'b' || ' GROUP BY GROUPING SETS ((f.dim_id), ()) ORDER BY 1 NULLS FIRST, GROUPING(f.dim_id)') AS two_sets;
SELECT pg_temp.same('SELECT count(*), sum(f.amount) ' || :'b' || ' GROUP BY GROUPING SETS (())') AS empty_set;
SELECT pg_temp.same('SELECT count(*) ' || :'b' || ' AND f.id < 0 GROUP BY GROUPING SETS (())') AS empty_set_no_rows;
SELECT pg_temp.same('SELECT f.dim_id, GROUPING(f.dim_id), count(*) ' || :'b' || ' GROUP BY GROUPING SETS ((f.dim_id)) ORDER BY 1') AS grouping_func;
SELECT pg_temp.same('SELECT * FROM (SELECT f.dim_id, count(*) AS n ' || :'b' || ' GROUP BY GROUPING SETS ((f.dim_id))) s WHERE n > 0 ORDER BY 1') AS one_set_subquery;

-- 2. dim IN (...), = ANY and <> ALL on INT and DICT dims: constants, NULL elements, empty arrays, values the dictionary does not hold
SELECT label, pg_temp.check('SELECT count(*), sum(f.amount) ' || :'b' || ' AND ' || cond) AS result FROM (VALUES
	('in ints', 'f.dim_id IN (1, 2, 3)'),
	('in ints with duplicates', 'f.dim_id = ANY (ARRAY[2, 2, 5])'),
	('not in ints', 'f.dim_id <> ALL (ARRAY[4, 5])'),
	('in with a NULL element', 'f.dim_id = ANY (ARRAY[1, NULL])'),
	('not in with a NULL element', 'f.dim_id <> ALL (ARRAY[1, NULL]::int[])'),
	('in an empty array', 'f.dim_id = ANY (''{}''::int[])'),
	('not in an empty array', 'f.dim_id <> ALL (''{}''::int[])'),
	('in bigints', 'f.dim_id = ANY (ARRAY[3, 4]::bigint[])'),
	('in texts', 'f.code IN (''c1'', ''c2'')'),
	('in texts the dictionary lacks', 'f.code = ANY (''{c1,zz}''::text[])'),
	('not in texts', 'f.code <> ALL (''{c1,zz}''::text[])'),
	('not in an empty text array', 'f.code <> ALL (''{}''::text[])')
) c (label, cond) ORDER BY label;

-- ... and parameters, in a generic plan
SET plan_cache_mode = force_generic_plan;
PREPARE in_ints(int[]) AS SELECT count(*), sum(f.amount) FROM facts f JOIN links l ON l.member_id = f.member_id WHERE l.group_id = 3 AND l.deleted_at IS NULL AND f.dim_id = ANY ($1);
PREPARE not_in_texts(text[]) AS SELECT count(*), sum(f.amount) FROM facts f JOIN links l ON l.member_id = f.member_id WHERE l.group_id = 3 AND l.deleted_at IS NULL AND f.code <> ALL ($1);
SELECT jsonb_path_exists(pg_temp.plan_of('EXECUTE in_ints(''{1,2}'')'), '$.**."Scope Source" ? (@ == "Stored summary")') AS in_param_summary;
SELECT jsonb_path_exists(pg_temp.plan_of('EXECUTE not_in_texts(''{c1}'')'), '$.**."Scope Source" ? (@ == "Stored summary")') AS not_in_param_summary;
CREATE FUNCTION pg_temp.param_same(stmt text, arg text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE actual text; expected text;
BEGIN
	EXECUTE format('EXECUTE %s(%L)', stmt, arg) INTO actual;
	SET LOCAL sift.enable_agg = off;
	EXECUTE format('EXECUTE %s(%L)', stmt, arg) INTO expected;
	SET LOCAL sift.enable_agg = on;
	RETURN actual IS NOT DISTINCT FROM expected;
END $$;
SELECT arg, pg_temp.param_same('in_ints', arg) AS in_ints, pg_temp.param_same('not_in_texts', replace(arg, '7', 'c3')) AS not_in_texts
FROM unnest(ARRAY['{1,2}', '{7,NULL}', '{}', '{7,7,2}', NULL]) arg;
DEALLOCATE in_ints;
DEALLOCATE not_in_texts;
RESET plan_cache_mode;

-- 3. the IN sub-select of the scope with a small dimension joined
SELECT pg_temp.check('SELECT count(*), sum(f.amount) FROM facts f JOIN dims d ON d.id = f.dim_id WHERE d.enabled AND f.member_id IN (SELECT member_id FROM links WHERE group_id = 3 AND deleted_at IS NULL)') AS semi_dim;
SELECT pg_temp.same('SELECT count(*) FROM facts f LEFT JOIN dims d ON d.id = f.dim_id WHERE f.member_id IN (SELECT member_id FROM links WHERE group_id = 3 AND deleted_at IS NULL)') AS semi_left_dim;

-- 4. count(DISTINCT pk) and count(col) of a column that is never NULL count the rows; per key, or of one key
SELECT pg_temp.check('SELECT count(DISTINCT f.id), count(f.member_id), count(f.id) FILTER (WHERE f.dim_id = 2) ' || :'b') AS distinct_pk;
SELECT pg_temp.check('SELECT l.group_id, count(DISTINCT f.id) FROM facts f JOIN links l ON l.member_id = f.member_id WHERE l.deleted_at IS NULL GROUP BY l.group_id ORDER BY 1') AS distinct_pk_by_key;
SELECT pg_temp.same('SELECT count(DISTINCT f.id) FROM facts f JOIN links l ON l.member_id = f.member_id WHERE l.group_id IN (1, 3) AND l.deleted_at IS NULL') AS distinct_pk_two_keys;
SELECT pg_temp.same('SELECT count(DISTINCT f.dim_id), count(f.dim_id) ' || :'b') AS distinct_nullable;

-- 5. a parameter in GROUP BY groups nothing
SET plan_cache_mode = force_generic_plan;
PREPARE by_param(text) AS SELECT $1 AS tag, count(*), sum(f.amount) FROM facts f JOIN links l ON l.member_id = f.member_id WHERE l.group_id = 3 AND l.deleted_at IS NULL GROUP BY $1, f.dim_id;
SELECT jsonb_path_exists(pg_temp.plan_of('EXECUTE by_param(''x'')'), '$.**."Scope Source" ? (@ == "Stored summary")') AS group_param_summary;
SELECT pg_temp.param_same('by_param', 'x') AS group_param_same;
DEALLOCATE by_param;
RESET plan_cache_mode;
SELECT pg_temp.same('SELECT upper(''a''), count(*) ' || :'b' || ' AND f.id < 0 GROUP BY 1') AS group_const_no_rows;

-- 6. an inlined CTE that returns parent.* of a parent no reader names: the parent is stripped
CREATE TABLE parents (id int PRIMARY KEY, label text) WITH (autovacuum_enabled = false);
INSERT INTO parents SELECT d, 'p' || d FROM generate_series(1, 12) d;
CREATE TABLE children (id int PRIMARY KEY, parent_id int NOT NULL REFERENCES parents (id), amount int) WITH (autovacuum_enabled = false);
INSERT INTO children SELECT i, 1 + i % 12, i % 7 FROM generate_series(1, 3000) i;
CREATE INDEX children_col ON children USING sift_col (id, parent_id, amount);
ANALYZE parents, children;
\set q_cte 'WITH c AS (SELECT ch.*, p.* FROM children ch JOIN parents p ON p.id = ch.parent_id) SELECT parent_id, count(*), sum(amount) FROM c GROUP BY parent_id ORDER BY 1'
SELECT NOT jsonb_path_exists(pg_temp.plan_of(:'q_cte'), '$.**."Relation Name" ? (@ == "parents")') AS cte_parent_stripped, pg_temp.same(:'q_cte') AS cte_same;
\set q_cte_read 'WITH c AS (SELECT ch.*, p.label FROM children ch JOIN parents p ON p.id = ch.parent_id) SELECT label, count(*) FROM c GROUP BY label ORDER BY 1'
SELECT jsonb_path_exists(pg_temp.plan_of(:'q_cte_read'), '$.**."Relation Name" ? (@ == "parents")') AS cte_read_parent_kept, pg_temp.same(:'q_cte_read') AS cte_read_same;
\set q_cte_shared 'WITH c AS MATERIALIZED (SELECT ch.*, p.label FROM children ch JOIN parents p ON p.id = ch.parent_id) SELECT a.parent_id, count(*) FROM c a GROUP BY 1 ORDER BY 1'
SELECT pg_temp.same(:'q_cte_shared') AS cte_materialized_same;
DROP TABLE children, parents;
-- a CTE PostgreSQL keeps as a CTE Scan evaluates every output: a volatile function anywhere in it, or a row lock at any level, keeps the unread output that raises, beside a scope the summary answers
CREATE FUNCTION pg_temp.raises(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE r text := ''; s text;
BEGIN
	FOREACH s IN ARRAY ARRAY['off', 'on'] LOOP
		PERFORM set_config('sift.enable_agg', s, true);
		BEGIN
			EXECUTE q;
			r := r || s || ': no error ';
		EXCEPTION WHEN division_by_zero THEN
			r := r || s || ': ' || SQLERRM || ' ';
		END;
	END LOOP;
	PERFORM set_config('sift.enable_agg', 'on', true);
	RETURN r;
END $$;
\set cte_raise 'SELECT ff.*, dd.*, 1 / (ff.id * 0) AS boom'
\set cte_from 'FROM facts ff JOIN dims dd ON dd.id = ff.dim_id'
\set cte_read ') SELECT f.dim_id, count(*) FROM facts f JOIN links l ON l.member_id = f.member_id WHERE l.group_id = 3 AND l.deleted_at IS NULL AND f.dim_id IN (SELECT dim_id FROM c) GROUP BY 1'
SELECT pg_temp.raises('WITH c AS (' || :'cte_raise' || ' ' || :'cte_from' || ' WHERE random() >= 0' || :'cte_read') AS volatile_where;
SELECT pg_temp.raises('WITH c AS NOT MATERIALIZED (' || :'cte_raise' || ' ' || :'cte_from' || ' WHERE random() >= 0' || :'cte_read') AS volatile_where_not_materialized;
SELECT pg_temp.raises('WITH c AS (' || :'cte_raise' || ', random() AS r ' || :'cte_from' || :'cte_read') AS volatile_sibling;
SELECT pg_temp.raises('WITH c AS (' || :'cte_raise' || ' ' || :'cte_from' || ' FOR UPDATE' || :'cte_read') AS for_update;
SELECT pg_temp.raises('WITH c AS NOT MATERIALIZED (' || :'cte_raise' || ' ' || :'cte_from' || ' FOR UPDATE' || :'cte_read') AS for_update_not_materialized;
SELECT pg_temp.raises('WITH c AS NOT MATERIALIZED (' || :'cte_raise' || ' FROM (SELECT * FROM facts FOR SHARE) ff JOIN dims dd ON dd.id = ff.dim_id' || :'cte_read') AS nested_for_share;
-- a CTE read twice that reads an outer recursive CTE is a CTE Scan, also through a CTE PostgreSQL inlines into it first (a sibling, one of an outer WITH, a chain of them)
\set sr_raise 'SELECT ff.id, dd.enabled, 1 / (ff.id * 0) AS boom'
\set sr_twice 'SELECT b1.id + 1 FROM b b1 JOIN b b2 ON b1.id = b2.id'
\set sr_read ') SELECT f.dim_id, count(*) FROM facts f JOIN links l ON l.member_id = f.member_id WHERE l.group_id = 3 AND l.deleted_at IS NULL AND f.dim_id IN (SELECT id FROM r) GROUP BY 1'
SELECT pg_temp.raises('WITH RECURSIVE r AS (SELECT 1 AS id UNION ALL (WITH b AS NOT MATERIALIZED (' || :'sr_raise' || ' FROM r JOIN facts ff ON ff.id = r.id JOIN dims dd ON dd.id = ff.dim_id WHERE r.id < 2) ' || :'sr_twice' || ')' || :'sr_read') AS selfref_direct;
SELECT pg_temp.raises('WITH RECURSIVE r AS (SELECT 1 AS id UNION ALL (WITH a AS (SELECT id FROM r WHERE id < 2), b AS NOT MATERIALIZED (' || :'sr_raise' || ' FROM a JOIN facts ff ON ff.id = a.id JOIN dims dd ON dd.id = ff.dim_id) ' || :'sr_twice' || ')' || :'sr_read') AS selfref_through_sibling;
SELECT pg_temp.raises('WITH RECURSIVE r AS (SELECT 1 AS id UNION ALL (WITH a AS (SELECT id FROM r WHERE id < 2) SELECT s.x FROM (WITH b AS NOT MATERIALIZED (' || :'sr_raise' || ' FROM a JOIN facts ff ON ff.id = a.id JOIN dims dd ON dd.id = ff.dim_id) ' || :'sr_twice' || ') s(x))' || :'sr_read') AS selfref_through_outer_with;
SELECT pg_temp.raises('WITH RECURSIVE r AS (SELECT 1 AS id UNION ALL (WITH a0 AS (SELECT id FROM r WHERE id < 2), a AS (SELECT id FROM a0) SELECT s.x FROM (WITH b AS NOT MATERIALIZED (' || :'sr_raise' || ' FROM a JOIN facts ff ON ff.id = a.id JOIN dims dd ON dd.id = ff.dim_id) ' || :'sr_twice' || ') s(x))' || :'sr_read') AS selfref_through_chain;
SELECT pg_temp.raises('WITH RECURSIVE r AS (SELECT 1 AS id UNION ALL (WITH a AS MATERIALIZED (SELECT id FROM r WHERE id < 2), b AS NOT MATERIALIZED (' || :'sr_raise' || ' FROM a JOIN facts ff ON ff.id = a.id JOIN dims dd ON dd.id = ff.dim_id) ' || :'sr_twice' || ')' || :'sr_read') AS selfref_sibling_materialized;
SELECT pg_temp.raises('WITH RECURSIVE r AS (SELECT 1 AS id UNION (WITH a0 AS (SELECT id FROM r WHERE id < 2), a AS (SELECT ff.id, (SELECT max(id) FROM a0) AS unread FROM facts ff WHERE ff.id < 2), b AS NOT MATERIALIZED (' || :'sr_raise' || ' FROM a JOIN facts ff ON ff.id = a.id JOIN dims dd ON dd.id = ff.dim_id) ' || :'sr_twice' || ')' || :'sr_read') AS selfref_through_unread_sublink;

-- 7. the two paths of a LEFT JOIN (a member granted directly, or through its group) with COALESCE(...) IS NOT NULL
CREATE TABLE groups (id int PRIMARY KEY, tenant_id int NOT NULL, member_id int, group_id int, deleted_at timestamptz, CHECK (member_id IS NULL OR group_id IS NULL)) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX groups_direct ON groups (member_id, tenant_id) WHERE deleted_at IS NULL;
CREATE UNIQUE INDEX groups_group ON groups (group_id, tenant_id) WHERE deleted_at IS NULL;
CREATE TABLE members (id serial PRIMARY KEY, group_id int NOT NULL, member_id int NOT NULL, deleted_at timestamptz) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX members_active ON members (group_id, member_id) WHERE deleted_at IS NULL;
CREATE INDEX groups_by_member ON groups USING sift_col (member_id, tenant_id) WITH (track_changes = 'ctid');
CREATE INDEX groups_by_group ON groups USING sift_col (group_id, tenant_id) WITH (track_changes = 'ctid');
CREATE INDEX members_by_member ON members USING sift_col (member_id, group_id) WITH (track_changes = 'ctid');
INSERT INTO members (group_id, member_id) SELECT 1 + m % 6, m FROM generate_series(1, 380) m;
INSERT INTO groups (id, tenant_id, member_id, group_id) SELECT i, 1 + i % 5, CASE WHEN i % 3 = 0 THEN 1 + (i * 13) % 380 END, CASE WHEN i % 3 <> 0 THEN 1 + i % 6 END
	FROM generate_series(1, 90) i ON CONFLICT DO NOTHING;
CREATE TABLE events (id int PRIMARY KEY, member_id int, amount int) WITH (autovacuum_enabled = false);
INSERT INTO events SELECT i, 1 + (i * 29) % 400, i % 70 FROM generate_series(1, 5000) i;
CREATE INDEX events_col ON events USING sift_col (id, member_id, amount)
	WITH (scope = 'tenant_id: member_id -> groups(member_id, tenant_id) | groups(group_id, tenant_id) via members(group_id, member_id)', track_changes = 'ctid');
ANALYZE groups, members, events;
\set q_left 'WITH allowed AS (SELECT DISTINCT COALESCE(g.member_id, m.member_id) AS member FROM groups g LEFT JOIN members m ON m.group_id = g.group_id AND m.deleted_at IS NULL WHERE g.tenant_id = 2 AND g.deleted_at IS NULL AND COALESCE(g.member_id, m.member_id) IS NOT NULL) SELECT count(*), sum(e.amount) FROM events e JOIN allowed a ON a.member = e.member_id'
SELECT jsonb_path_exists(pg_temp.plan_of(:'q_left'), '$.**."Custom Plan Provider" ? (@ == "Sift Scope Summary")') AS left_not_null_scope, pg_temp.same(:'q_left') AS left_not_null_same;
DROP TABLE events, members, groups;

DROP TABLE facts, dims, links;
