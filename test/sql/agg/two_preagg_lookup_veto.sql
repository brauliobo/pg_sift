-- Two-level executor must respect planner-declined (derived_shape) list_lookup
-- sift_preagg indexes while preserving valid matched list_lookup and plain
-- non-lookup stored preaggs. Facts fold 32 to an entity-day so the per-fact
-- rollups keep cells; at one fact an entity-day the rollups are left out and
-- the matched and plain arms answer from rows with the same result.
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
SET jit = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET work_mem = '32MB';
SET maintenance_work_mem = '96MB';

CREATE SCHEMA two_preagg_lookup_veto;
SET search_path = two_preagg_lookup_veto, public;

CREATE TABLE dim_entity (id int PRIMARY KEY, kind text NOT NULL);
CREATE TABLE dim_group_members (entity_id int PRIMARY KEY);
CREATE TABLE dim_rules (id int PRIMARY KEY, kind text, code text, slot text, label text, band text);
CREATE UNIQUE INDEX rule_key ON dim_rules (kind, code, slot);

INSERT INTO dim_entity SELECT i, 'k' FROM generate_series(0, 1023) i;
INSERT INTO dim_group_members SELECT i FROM generate_series(0, 1023, 17) i;
INSERT INTO dim_rules SELECT i, 'k', 'c' || i, 's', 'l' || i, 'b' FROM generate_series(0, 15) i;

CREATE INDEX entity_col ON dim_entity USING sift_col (id, kind) WITH (track_changes = id);
CREATE INDEX rules_col ON dim_rules USING sift_col (id, kind, code, slot, label, band) WITH (track_changes = id);

CREATE FUNCTION pg_temp.fact_rows(days int, per_entity int, OUT id int, OUT entity_id int, OUT event_date date, OUT region text, OUT doc jsonb)
RETURNS SETOF record LANGUAGE sql AS $$
SELECT i, i / per_entity, DATE '2010-01-01' + (i % days) * (64 / days) + (i / per_entity) % 2, 'r' || (i % 3),
       jsonb_build_object('items', jsonb_build_array(
           jsonb_build_object('code', 'c' || (CASE WHEN i % 4096 = 4095 AND i > 4096 THEN 15 ELSE i % 15 END),
                              'slot', 's', 'tag', 'a', 'val', i % 10),
           jsonb_build_object('code', 'c' || ((i + 1) % 15),
                              'slot', 's', 'tag', 'b', 'val', i % 6)))
FROM generate_series(0, 32767) i
$$;

CREATE TABLE facts (id int PRIMARY KEY, entity_id int NOT NULL, event_date date NOT NULL, region text, doc jsonb);
INSERT INTO facts SELECT * FROM pg_temp.fact_rows(4, 128);

VACUUM (FREEZE, ANALYZE) dim_entity, dim_rules, dim_group_members, facts;

\set facts_col 'CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, event_date, region, doc) WITH (key_order = \'entity_id,event_date\', preagg = \'off\', paths = \'doc.mapped astext,doc.items[]{code astext,slot astext,tag astext,val float8}\')'
:facts_col;

CREATE TEMP TABLE checks (
    ord int GENERATED ALWAYS AS IDENTITY,
    stage text PRIMARY KEY,
    n int,
    declined bool,
    arms int,
    considered int,
    raw int NOT NULL,
    stored int NOT NULL,
    touches int NOT NULL,
    derived bigint,
    entity_heap bigint NOT NULL,
    entity_pk bigint NOT NULL
);

CREATE PROCEDURE pg_temp.probe(stage text, q text) LANGUAGE plpgsql AS $$
DECLARE
    j jsonb;
    p jsonb;
    g jsonb;
    refused bool;
    idx oid := to_regclass('by_day');
    d bigint;
    h bigint;
    k bigint;
    t bigint;
BEGIN
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE wanted AS ' || q INTO j;
    IF jsonb_path_exists(j, 'strict $.** ? (exists(@."Custom Plan Provider") || @."Index Name"=="facts_col" || @."Index Name"=="by_day" || @."Index Name"=="by_item" || @."Index Name"=="entity_col" || @."Index Name"=="rules_col")') THEN
        RAISE EXCEPTION 'Reference accelerated at %', stage;
    END IF;
    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    EXECUTE 'PREPARE candidate AS ' || q;
    IF current_setting('server_version_num')::int >= 180000 THEN
        EXECUTE 'EXPLAIN (SIFT, FORMAT JSON) EXECUTE candidate' INTO j;
        refused := jsonb_path_exists(j, '$[*]."Sift Refusals"[*] ? (@."Slug"=="derived_shape" && @."Candidate Index"=="by_day")');
    ELSE
        EXECUTE 'EXPLAIN (FORMAT JSON) EXECUTE candidate' INTO j;
    END IF;
    d := pg_stat_get_xact_blocks_fetched(idx);
    h := pg_stat_get_xact_blocks_fetched('dim_entity'::regclass);
    k := pg_stat_get_xact_blocks_fetched('dim_entity_pkey'::regclass);
    SELECT coalesce(sum(pg_stat_get_xact_blocks_fetched(oid)), 0) INTO t
    FROM pg_class WHERE relnamespace = 'two_preagg_lookup_veto'::regnamespace;
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON' ||
            CASE WHEN current_setting('server_version_num')::int >= 180000 THEN ', SIFT' ELSE '' END ||
            ') EXECUTE candidate' INTO j;
    d := pg_stat_get_xact_blocks_fetched(idx) - d;
    h := pg_stat_get_xact_blocks_fetched('dim_entity'::regclass) - h;
    k := pg_stat_get_xact_blocks_fetched('dim_entity_pkey'::regclass) - k;
    SELECT coalesce(sum(pg_stat_get_xact_blocks_fetched(oid)), 0) - t INTO t
    FROM pg_class WHERE relnamespace = 'two_preagg_lookup_veto'::regnamespace;
    EXECUTE 'CREATE TEMP TABLE got AS EXECUTE candidate';
    DEALLOCATE candidate;
    IF EXISTS ((TABLE wanted EXCEPT ALL TABLE got) UNION ALL (TABLE got EXCEPT ALL TABLE wanted))
       OR NOT EXISTS (SELECT FROM wanted) OR EXISTS (SELECT FROM wanted WHERE ids = 0) THEN
        RAISE EXCEPTION 'Missing data or parity failure at %', stage;
    END IF;
    p := j #> '{0,Plan}';
    g := p #> '{Sift,Granules}';
    IF p ->> 'Custom Plan Provider' IS DISTINCT FROM 'Sift Two-Level Aggregate'
       OR p ->> 'Input Aggregate Count' IS DISTINCT FROM '1' THEN
        RAISE EXCEPTION 'Expected one two-level arm at %, got %', stage, p;
    END IF;
    INSERT INTO checks (stage, n, declined, arms, considered, raw, stored, touches, derived, entity_heap, entity_pk)
    SELECT stage, (SELECT count(*) FROM got), refused, coalesce((p ->> 'Stored Preaggregate Arms')::int, 0),
           (g ->> 'Considered')::int, (g ->> 'Scanned')::int, (g ->> 'Answered From Stored Aggregates')::int,
           t::int, d, h, k;
    DROP TABLE wanted, got;
END $$;

SELECT $q$
WITH active AS NOT MATERIALIZED (
    SELECT 1 win, id, entity_id, doc, region FROM facts
    WHERE event_date BETWEEN '2010-01-02' AND '2010-02-01'
      AND entity_id IN (SELECT entity_id FROM dim_group_members)
    UNION ALL
    SELECT 2 win, id, entity_id, doc, region FROM facts
    WHERE event_date BETWEEN '2010-02-02' AND '2010-03-04'
      AND entity_id IN (SELECT entity_id FROM dim_group_members)
), per_fact AS (
    SELECT win, id, entity_id%1$s, avg(val) v, count(id) FILTER (WHERE tag = 'a') na, count(id) n
    FROM active CROSS JOIN LATERAL jsonb_to_recordset(doc -> 'items') i(code text, slot text, tag text, val float8)
    WHERE val IS NOT NULL
    GROUP BY win, id, entity_id%1$s
)
SELECT w.win%1$s, avg(v), sum(na) a, sum(n) n, count(DISTINCT id) ids, count(DISTINCT entity_id) entities
FROM (VALUES (1), (2)) w(win) LEFT JOIN per_fact USING (win)
GROUP BY w.win%1$s
$q$ AS windows \gset

CALL pg_temp.probe('base', format(:'windows', ''));

\set by_day 'CREATE INDEX by_day ON facts USING sift_preagg (entity_id, event_date) WITH (base = \'facts_col\', unnest = \'doc.items\', dims = \'label,band\', measures = \'avg(val),count(val),buckets(val,6,8),per_fact\', element_enum = \'tag\', granularity = granule, list_lookup = \'entity_id -> dim_entity(id,kind) | dim_rules(kind,code=code,slot=slot) -> (label,band) where label IS NOT NULL bypass doc.mapped\')'
:by_day;

CALL pg_temp.probe('clean', format(:'windows', ''));

SELECT $q$
WITH per_fact AS (
    SELECT f.id, f.entity_id, CASE WHEN f.doc ? 'mapped' THEN i.code ELSE m.label END AS label,
           avg(val) v, count(f.id) FILTER (WHERE tag = 'a') na, count(f.id) n
    FROM facts f JOIN dim_entity e ON e.id = f.entity_id
    CROSS JOIN LATERAL jsonb_to_recordset(f.doc -> 'items') i(code text, slot text, tag text, val float8)
    LEFT JOIN LATERAL (
        SELECT r.label, r.band FROM dim_rules r
        WHERE r.kind = e.kind AND r.code = i.code AND r.slot = i.slot
          AND r.label IS NOT NULL AND NOT (f.doc ? 'mapped')
        LIMIT 1
    ) m ON true
    WHERE f.entity_id < 64 AND val IS NOT NULL AND f.event_date BETWEEN '2010-01-02' AND '2010-03-04'
    GROUP BY 1, 2, 3
)
SELECT label, avg(v), sum(na) a, sum(n) n, count(DISTINCT id) ids, count(DISTINCT entity_id) entities
FROM per_fact GROUP BY label
$q$ AS matched \gset

CALL pg_temp.probe('matched', :'matched');

UPDATE dim_rules SET label = 'other' WHERE id = 15;
CALL pg_temp.probe('stale', format(:'windows', ''));
CALL pg_temp.probe('grouped', format(:'windows', ',region'));

DROP INDEX by_day;
\set by_item 'CREATE INDEX by_item ON facts USING sift_preagg (entity_id, event_date) WITH (base = \'facts_col\', unnest = \'doc.items\', dims = \'code,slot\', measures = \'avg(val),count(val),buckets(val,6,8),per_fact\', element_enum = \'tag\', granularity = granule)'
:by_item;
CALL pg_temp.probe('plain', format(:'windows', ''));

-- One fact an entity-day: the per-fact rollups fold nothing and are left out,
-- so the matched and plain arms read rows and still match stock.
DROP TABLE facts;
CREATE TABLE facts (id int PRIMARY KEY, entity_id int NOT NULL, event_date date NOT NULL, region text, doc jsonb);
INSERT INTO facts SELECT * FROM pg_temp.fact_rows(32, 32);
VACUUM (FREEZE, ANALYZE) facts;
:facts_col;
:by_day;
CALL pg_temp.probe('matched_fine', :'matched');
DROP INDEX by_day;
:by_item;
CALL pg_temp.probe('plain_fine', format(:'windows', ''));

SELECT stage, n, arms,
       raw > 0 AS used_raw,
       stored > 0 AS used_stored,
       coalesce(derived, 0) = 0 AS zero_derived,
       entity_heap = 0 AND entity_pk = 0 AS zero_entity,
       stage NOT IN ('base', 'clean', 'stale', 'grouped')
           OR touches <= (SELECT touches FROM checks WHERE stage = 'base') + 32 AS touches_bounded
FROM checks ORDER BY ord;

DO $$
DECLARE
    b record;
    c record;
    s record;
    g record;
    m record;
    p record;
    mf record;
    pf record;
BEGIN
    SELECT * INTO b FROM checks WHERE stage = 'base';
    SELECT * INTO c FROM checks WHERE stage = 'clean';
    SELECT * INTO s FROM checks WHERE stage = 'stale';
    SELECT * INTO g FROM checks WHERE stage = 'grouped';
    SELECT * INTO m FROM checks WHERE stage = 'matched';
    SELECT * INTO p FROM checks WHERE stage = 'plain';
    SELECT * INTO mf FROM checks WHERE stage = 'matched_fine';
    SELECT * INTO pf FROM checks WHERE stage = 'plain_fine';
    IF m.arms <> 1 OR m.stored < 1 OR m.raw <> 0 THEN
        RAISE EXCEPTION 'matched must retain stored preagg: %', m;
    END IF;
    IF p.arms <> 1 OR p.stored < 1 OR p.raw <> 0 THEN
        RAISE EXCEPTION 'plain must retain stored preagg: %', p;
    END IF;
    IF mf.arms <> 0 OR mf.stored <> 0 OR mf.raw < 1 OR pf.arms <> 0 OR pf.stored <> 0 OR pf.raw < 1 THEN
        RAISE EXCEPTION 'rollups that fold nothing must be left out: matched=%, plain=%', mf, pf;
    END IF;
    IF s.arms <> 0 OR coalesce(s.derived, 0) <> 0 OR s.entity_heap <> 0 OR s.entity_pk <> 0 OR s.touches > b.touches + 32 THEN
        RAISE EXCEPTION 'stale reopened planner-declined list_lookup preagg (base touches=%): %', b.touches, s;
    END IF;
    IF c.arms <> 0 OR coalesce(c.derived, 0) <> 0 OR c.touches > b.touches + 32 THEN
        RAISE EXCEPTION 'clean reopened planner-declined list_lookup preagg (base touches=%): %', b.touches, c;
    END IF;
    IF g.arms <> 0 OR coalesce(g.derived, 0) <> 0 THEN
        RAISE EXCEPTION 'grouped opened planner-declined list_lookup preagg: %', g;
    END IF;
    IF current_setting('server_version_num')::int >= 180000 THEN
        IF b.declined OR NOT c.declined OR m.declined OR NOT s.declined OR NOT g.declined OR p.declined THEN
            RAISE EXCEPTION 'unexpected EXPLAIN (SIFT) refusal state';
        END IF;
        IF b.raw <> b.considered OR c.raw <> c.considered OR s.raw <> s.considered OR g.raw <> g.considered
           OR m.raw = m.considered OR p.raw = p.considered THEN
            RAISE EXCEPTION 'unexpected EXPLAIN (SIFT) considered granule count';
        END IF;
    END IF;
END $$;

DROP SCHEMA two_preagg_lookup_veto CASCADE;
