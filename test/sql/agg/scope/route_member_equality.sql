-- A scope route prunes the fact granules by the pairs of the bound key only when the join compares the member as the scope keys it: by the default equality of its
-- type under a deterministic collation ('e1' equals 'E1' under a nondeterministic one, the pairs hold 'E1'), and by the member column itself, not by the column of
-- a sub-select or CTE of the pairs at the position the member has in the table. Each case keeps the rows of PostgreSQL.
SET client_min_messages = warning;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET sift.async_maintenance = off;
CREATE COLLATION ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false);

-- the member a text: tenant 51 holds the codes of entities 1..40 in upper case, the facts have them in lower case
CREATE TABLE code_pairs (code text NOT NULL, tenant_id int NOT NULL, PRIMARY KEY (code, tenant_id)) WITH (autovacuum_enabled = false);
INSERT INTO code_pairs SELECT 'e' || e, 1 + e % 50 FROM generate_series(1, 2000) e;
INSERT INTO code_pairs SELECT 'E' || e, 51 FROM generate_series(1, 40) e;
CREATE TABLE code_ent (code text PRIMARY KEY, group_id int NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO code_ent SELECT 'e' || e, e % 7 FROM generate_series(1, 2000) e UNION ALL SELECT 'E' || e, e % 7 FROM generate_series(1, 40) e;
CREATE TABLE code_events (id bigint PRIMARY KEY, code text NOT NULL, val int NOT NULL) WITH (autovacuum_enabled = false);
-- 200000 rows, 100 of each code in key order: about 25 granules, so a route that prunes keeps fewer granules than the index has
INSERT INTO code_events SELECT i, 'e' || (1 + (i - 1) / 100), i % 100 FROM generate_series(1, 200000) i;
CREATE INDEX code_events_col ON code_events USING sift_col (id, code, val) WITH (key_order = 'code', scope = 'tenant_id: code -> code_pairs(code, tenant_id)');

-- the member the first column of the pairs, other_col the first a sub-select returns: entity e of tenant 51 has other_col 2001 - e
CREATE TABLE tenant_entities (entity_id int NOT NULL, tenant_id int NOT NULL, other_col int NOT NULL, PRIMARY KEY (entity_id, tenant_id)) WITH (autovacuum_enabled = false);
INSERT INTO tenant_entities SELECT e, 1 + e % 50, 2001 - e FROM generate_series(1, 2000) e;
INSERT INTO tenant_entities SELECT e, 51, 2001 - e FROM generate_series(1, 40) e;
CREATE TABLE entities (id int PRIMARY KEY, group_id int NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO entities SELECT e, 1 + e % 7 FROM generate_series(1, 2000) e;
CREATE TABLE events (id bigint PRIMARY KEY, entity_id int NOT NULL, val int NOT NULL) WITH (autovacuum_enabled = false);
-- 200000 rows, 100 of each entity in key order: about 25 granules, so a route that prunes keeps fewer granules than the index has
INSERT INTO events SELECT i, 1 + (i - 1) / 100, i % 100 FROM generate_series(1, 200000) i;
CREATE INDEX events_col ON events USING sift_col (id, entity_id, val) WITH (key_order = 'entity_id', scope = 'tenant_id: entity_id -> tenant_entities(entity_id, tenant_id)');
VACUUM (FREEZE, ANALYZE) code_pairs, code_ent, code_events, tenant_entities, entities, events;

-- routed: a scope route prunes the facts; parity: the rows match PostgreSQL's
CREATE FUNCTION pg_temp.check_route(label text, q text) RETURNS TABLE (case_name text, routed bool, parity bool) LANGUAGE plpgsql AS $$
DECLARE
    plan jsonb;
    a jsonb;
    b jsonb;
BEGIN
    case_name := label;
    EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, SUMMARY OFF, FORMAT JSON) ' || q INTO plan;
    routed := jsonb_path_exists(plan, '$.** ? (exists(@."Scope Route"))');
    EXECUTE 'SELECT coalesce(jsonb_agg(to_jsonb(r) ORDER BY to_jsonb(r)::text), ''[]''::jsonb) FROM (' || q || ') r' INTO a;
    SET LOCAL sift.enable_agg = off;
    EXECUTE 'SELECT coalesce(jsonb_agg(to_jsonb(r) ORDER BY to_jsonb(r)::text), ''[]''::jsonb) FROM (' || q || ') r' INTO b;
    RESET sift.enable_agg;
    parity := a IS NOT DISTINCT FROM b;
    RETURN NEXT;
END $$;

-- 1. The pairs chained to the entities of the codes: joined by the text member under its own collation the route prunes; joined to the facts under a nondeterministic one
-- the pairs 'E1'..'E40' of tenant 51 match the facts of 'e1'..'e40', which the scope does not hold under that key
SELECT * FROM pg_temp.check_route('code_default', $q$
    SELECT ent.group_id, count(*) AS n, sum(e.val) AS total
    FROM code_events e JOIN code_pairs p ON p.code = e.code JOIN code_ent ent ON ent.code = p.code WHERE p.tenant_id = 7 GROUP BY ent.group_id
$q$);
SELECT * FROM pg_temp.check_route('code_ci', $q$
    SELECT ent.group_id, count(*) AS n, sum(e.val) AS total
    FROM code_events e JOIN code_ent ent ON ent.code = e.code JOIN code_pairs p ON p.code = e.code COLLATE ci AND p.code = ent.code COLLATE ci
    WHERE p.tenant_id = 51 GROUP BY ent.group_id
$q$);
SELECT * FROM pg_temp.check_route('code_ci_semi', $q$
    SELECT count(*) AS n, sum(e.val) AS total FROM code_events e
    WHERE e.code COLLATE ci IN (SELECT p.code FROM code_pairs p JOIN code_ent ent ON ent.code = p.code WHERE p.tenant_id = 51)
$q$);

-- 2. The pairs as a CTE or a security barrier view that returns other_col first, the position of the member in the table, chained to the entities: joined by the member they
-- route, joined by other_col they keep the rows of the entities 1961..2000
SELECT * FROM pg_temp.check_route('chained_member', $q$
    SELECT ent.group_id, count(*) AS n, sum(e.val) AS total
    FROM events e JOIN entities ent ON ent.id = e.entity_id JOIN tenant_entities t ON t.entity_id = ent.id WHERE t.tenant_id = 51 GROUP BY ent.group_id
$q$);
SELECT * FROM pg_temp.check_route('cte_other_col', $q$
    WITH t AS MATERIALIZED (SELECT other_col, entity_id, tenant_id FROM tenant_entities)
    SELECT ent.group_id, count(*) AS n, sum(e.val) AS total FROM events e JOIN entities ent ON ent.id = e.entity_id JOIN t ON t.other_col = ent.id
    WHERE t.tenant_id = 51 GROUP BY ent.group_id
$q$);
CREATE VIEW te_barrier WITH (security_barrier) AS SELECT other_col, entity_id, tenant_id FROM tenant_entities;
SELECT * FROM pg_temp.check_route('view_other_col', $q$
    SELECT ent.group_id, count(*) AS n, sum(e.val) AS total
    FROM events e JOIN entities ent ON ent.id = e.entity_id JOIN te_barrier t ON t.other_col = ent.id WHERE t.tenant_id = 51 GROUP BY ent.group_id
$q$);
SELECT * FROM pg_temp.check_route('view_other_col_direct', $q$
    SELECT count(*) AS n, sum(e.val) AS total FROM events e JOIN te_barrier t ON t.other_col = e.entity_id WHERE t.tenant_id = 51
$q$);

DROP VIEW te_barrier;
DROP TABLE code_events, code_pairs, code_ent, events, entities, tenant_entities;
DROP COLLATION ci;
