-- Scope route through a lookup that is a join: the pairs relation of the scope joined to a table of the entities it names, or to a VALUES list of no key, as one dimension of the
-- join. The route prunes the fact granules by the pairs alone while the join keeps its exact rows (an entity of two tenants counts twice, an entity the lookup filters out is dropped,
-- a LEFT JOIN keeps every row); the plan keeps the large fact table as its fact, priced by the keys of the dimension.
SET client_min_messages = warning;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET sift.async_maintenance = off;

CREATE TABLE tenant_entities (tenant_id int NOT NULL, entity_id int NOT NULL, deleted_at timestamptz) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX tenant_entities_active_pairs ON tenant_entities (tenant_id, entity_id) WHERE deleted_at IS NULL;
-- tenants 1..50 split entities 1..2000; tenant 51 also holds entities 1..40; tenant 52 only soft-deleted pairs
INSERT INTO tenant_entities SELECT 1 + e % 50, e, NULL FROM generate_series(1, 2000) e;
INSERT INTO tenant_entities SELECT 51, e, NULL FROM generate_series(1, 40) e;
INSERT INTO tenant_entities SELECT 52, e, TIMESTAMPTZ '2025-01-01 00:00:00+00' FROM generate_series(1, 400) e;

CREATE TABLE entities (id int PRIMARY KEY, group_id int NOT NULL, active bool NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO entities SELECT e, 1 + e % 7, e % 5 <> 0 FROM generate_series(1, 2000) e;
CREATE INDEX entities_col ON entities USING sift_col (id, group_id, active);

CREATE TABLE events (id bigint PRIMARY KEY, entity_id int NOT NULL, event_date date NOT NULL, val numeric(12,2) NOT NULL) WITH (autovacuum_enabled = false);
-- 400000 rows: the keys of three tenants then touch most granules, where the plan priced every row as read and took the entities' own index as its fact (chained_tenant_overlap)
INSERT INTO events SELECT i, 1 + (i::bigint * 7919) % 2000, DATE '2024-01-01' + (i % 365), (i % 100) * 0.5 FROM generate_series(1, 400000) i;
CREATE INDEX events_col ON events USING sift_col (id, entity_id, event_date, val)
WITH (key_order = 'entity_id, event_date', scope = 'tenant_id: entity_id -> tenant_entities(entity_id, tenant_id)');
VACUUM (FREEZE, ANALYZE) events, entities, tenant_entities;

-- fact: the index the plan aggregates; routed: a scope route prunes it; pruned: the router keeps fewer granules than the index has; parity: the rows match PostgreSQL's
CREATE FUNCTION pg_temp.check_route(label text, q text)
RETURNS TABLE (case_name text, fact text, routed bool, pruned bool, summary bool, parity bool)
LANGUAGE plpgsql AS $$
DECLARE
    plan jsonb;
    node jsonb;
    a jsonb;
    b jsonb;
BEGIN
    case_name := label;
    EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, SUMMARY OFF, FORMAT JSON) ' || q INTO plan;
    SELECT n INTO node FROM jsonb_path_query(plan, '$.** ? (exists(@."Custom Plan Provider"))') n LIMIT 1;
    fact := coalesce(node->>'Index', 'PG');
    SELECT n INTO node FROM jsonb_path_query(plan, '$.** ? (exists(@."Scope Route"))') n LIMIT 1;
    routed := node IS NOT NULL;
    pruned := coalesce((node->>'Scope Granules Kept')::int < (node->>'Scope Granules Total')::int, false);
    summary := jsonb_path_exists(plan, '$.** ? (@."Custom Plan Provider" == "Sift Scope Aggregate")');
    EXECUTE 'SELECT coalesce(jsonb_agg(to_jsonb(r) ORDER BY to_jsonb(r)::text), ''[]''::jsonb) FROM (' || q || ') r' INTO a;
    SET LOCAL sift.enable_agg = off;
    EXECUTE 'SELECT coalesce(jsonb_agg(to_jsonb(r) ORDER BY to_jsonb(r)::text), ''[]''::jsonb) FROM (' || q || ') r' INTO b;
    RESET sift.enable_agg;
    parity := a IS NOT DISTINCT FROM b;
    RETURN NEXT;
END $$;

-- a VALUES list joined by no key of the fact folds into the pairs lookup: the route still prunes by the pairs
SELECT * FROM pg_temp.check_route('values_cross', $q$
    SELECT v.x, count(*) AS n, sum(e.val) AS total
    FROM events e JOIN tenant_entities t ON t.entity_id = e.entity_id CROSS JOIN (VALUES (1), (2)) v(x)
    WHERE t.tenant_id = 51 AND t.deleted_at IS NULL
    GROUP BY v.x
$q$);

SELECT * FROM pg_temp.check_route('values_on_fact', $q$
    SELECT v.x, count(*) AS n, sum(e.val) AS total
    FROM events e JOIN tenant_entities t ON t.entity_id = e.entity_id JOIN (VALUES (1), (2)) v(x) ON e.id % 2 = v.x - 1
    WHERE t.tenant_id = 51 AND t.deleted_at IS NULL
    GROUP BY v.x
$q$);

-- the pairs chained to the entities they name, filtered by them
SELECT * FROM pg_temp.check_route('chained_pairs_keyed', $q$
    SELECT ent.group_id, count(*) AS n, sum(e.val) AS total
    FROM events e JOIN tenant_entities t ON t.entity_id = e.entity_id JOIN entities ent ON ent.id = t.entity_id
    WHERE t.tenant_id = 51 AND t.deleted_at IS NULL AND ent.active
    GROUP BY ent.group_id
$q$);

SELECT * FROM pg_temp.check_route('chained_entities_keyed', $q$
    SELECT ent.group_id, count(*) AS n, sum(e.val) AS total
    FROM events e JOIN entities ent ON ent.id = e.entity_id JOIN tenant_entities t ON t.entity_id = ent.id
    WHERE t.tenant_id = 51 AND t.deleted_at IS NULL AND ent.active
    GROUP BY ent.group_id
$q$);

-- entities 1..40 are in tenant 51 and in one of 1..50: each counts once per tenant
SELECT * FROM pg_temp.check_route('chained_tenant_overlap', $q$
    SELECT t.tenant_id, ent.group_id, count(*) AS n, sum(e.val) AS total
    FROM events e JOIN tenant_entities t ON t.entity_id = e.entity_id JOIN entities ent ON ent.id = t.entity_id
    WHERE t.tenant_id IN (1, 2, 51) AND t.deleted_at IS NULL AND ent.group_id <> 3
    GROUP BY t.tenant_id, ent.group_id
$q$);

-- a LEFT JOIN of the entities keeps every pair, the inactive ones grouped under NULL
SELECT * FROM pg_temp.check_route('left_entities', $q$
    SELECT ent.group_id, count(*) AS n, sum(e.val) AS total
    FROM events e JOIN tenant_entities t ON t.entity_id = e.entity_id LEFT JOIN entities ent ON ent.id = t.entity_id AND ent.active
    WHERE t.tenant_id = 51 AND t.deleted_at IS NULL
    GROUP BY ent.group_id
$q$);

-- the pairs and the entities as the list of an IN: each fact counts once
SELECT * FROM pg_temp.check_route('semi_chained', $q$
    SELECT date_trunc('month', e.event_date)::date AS month, count(*) AS n, sum(e.val) AS total
    FROM events e
    WHERE e.entity_id IN (SELECT t.entity_id FROM tenant_entities t JOIN entities ent ON ent.id = t.entity_id
                          WHERE t.tenant_id = 51 AND t.deleted_at IS NULL AND ent.active)
    GROUP BY 1
$q$);

-- a tenant with no active pair keeps no row
SELECT * FROM pg_temp.check_route('chained_no_pairs', $q$
    SELECT ent.group_id, count(*) AS n
    FROM events e JOIN tenant_entities t ON t.entity_id = e.entity_id JOIN entities ent ON ent.id = t.entity_id
    WHERE t.tenant_id = 52 AND t.deleted_at IS NULL
    GROUP BY ent.group_id
$q$);

-- a key the outer query sets on every rescan does not route: each row of it reads every granule
SELECT * FROM pg_temp.check_route('chained_rescan', $q$
    SELECT k.tenant, (SELECT sum(e.val) FROM events e JOIN tenant_entities t ON t.entity_id = e.entity_id JOIN entities ent ON ent.id = t.entity_id
                      WHERE t.tenant_id = k.tenant AND t.deleted_at IS NULL AND ent.active) AS total
    FROM (VALUES (50), (51)) k(tenant)
$q$);

-- the key of a generic plan is bound once per execution
PREPARE chained_param(int) AS
    SELECT ent.group_id, count(*) AS n, sum(e.val) AS total
    FROM events e JOIN tenant_entities t ON t.entity_id = e.entity_id JOIN entities ent ON ent.id = t.entity_id
    WHERE t.tenant_id = $1 AND t.deleted_at IS NULL AND ent.active
    GROUP BY ent.group_id;
SET plan_cache_mode = force_generic_plan;
CREATE FUNCTION pg_temp.plan_of(q text) RETURNS jsonb LANGUAGE plpgsql AS $$
DECLARE plan jsonb;
BEGIN
    EXECUTE 'EXPLAIN (FORMAT JSON) ' || q INTO plan;
    RETURN plan;
END $$;
SELECT jsonb_path_exists(p, '$.** ? (exists(@."Scope Route"))') AS routed, jsonb_path_query_first(p, '$.** ? (exists(@."Custom Plan Provider")).Index') #>> '{}' AS fact
FROM pg_temp.plan_of('EXECUTE chained_param(51)') p;
CREATE TEMP TABLE param_sift AS EXECUTE chained_param(51);
SET sift.enable_agg = off;
CREATE TEMP TABLE param_pg AS EXECUTE chained_param(51);
RESET sift.enable_agg;
SELECT count(*) AS groups, (SELECT count(*) FROM (TABLE param_sift EXCEPT ALL TABLE param_pg) d) + (SELECT count(*) FROM (TABLE param_pg EXCEPT ALL TABLE param_sift) d) AS differ
FROM param_sift;
RESET plan_cache_mode;
DEALLOCATE chained_param;
DROP TABLE events, entities, tenant_entities;
