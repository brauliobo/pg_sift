-- Two-level shared cohorts must honor each arm's stored-index veto regardless
-- of arm order, preserve secondary and embedded fallbacks, and release shared
-- handles cleanly on error. Facts fold four to an entity-day so the per-fact
-- rollups keep cells; at one fact an entity-day the rollups are left out and
-- both arms answer from rows with the same result.
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
SET jit = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET work_mem = '32MB';
SET maintenance_work_mem = '96MB';

CREATE SCHEMA two_preagg_arm_veto_order;
SET search_path = two_preagg_arm_veto_order, public;

CREATE TABLE dim_entity (id int PRIMARY KEY, kind text NOT NULL);
CREATE TABLE dim_rules (id int PRIMARY KEY, kind text, code text, slot text, label text, band text);
CREATE UNIQUE INDEX rule_key ON dim_rules (kind, code, slot);

INSERT INTO dim_entity SELECT i, 'k' FROM generate_series(0, 511) i;
INSERT INTO dim_rules SELECT i, 'k', 'c' || i, 's', 'l' || i, 'b' FROM generate_series(0, 7) i;

CREATE INDEX entity_col ON dim_entity USING sift_col (id, kind) WITH (track_changes = id);
CREATE INDEX rules_col ON dim_rules USING sift_col (id, kind, code, slot, label, band) WITH (track_changes = id);

CREATE TABLE facts (id int PRIMARY KEY, entity_id int NOT NULL, event_date date NOT NULL, doc jsonb);
INSERT INTO facts
SELECT i, i / 32, DATE '2020-01-01' + (i % 8),
       jsonb_build_object('items', jsonb_build_array(
           jsonb_build_object('code', 'c' || (i % 8), 'slot', 's', 'tag', 'a', 'extra', 'e' || (i % 4), 'val', (i % 10)::float8),
           jsonb_build_object('code', 'c' || ((i + 1) % 8), 'slot', 's', 'tag', 'b', 'extra', 'e' || ((i + 1) % 4), 'val', (i % 6)::float8)))
FROM generate_series(0, 16383) i;

VACUUM (FREEZE, ANALYZE) dim_entity, dim_rules, facts;

CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, event_date, doc)
WITH (key_order = 'entity_id,event_date', preagg = 'off',
      paths = 'doc.mapped astext,doc.items[]{code astext,slot astext,tag astext,extra astext,val float8}');

CREATE INDEX pa_lookup ON facts USING sift_preagg (entity_id, event_date)
WITH (base = 'facts_col', unnest = 'doc.items', dims = 'label,band',
      measures = 'avg(val),count(val),per_fact', element_enum = 'tag', granularity = part,
      list_lookup = 'entity_id -> dim_entity(id,kind) | dim_rules(kind,code=code,slot=slot) -> (label,band) where label IS NOT NULL bypass doc.mapped');

CREATE INDEX pa_plain ON facts USING sift_preagg (entity_id, event_date)
WITH (base = 'facts_col', unnest = 'doc.items', dims = 'extra,slot',
      measures = 'avg(val),count(val),per_fact', element_enum = 'tag', granularity = granule);

SELECT (sift.maintain('pa_lookup'::regclass)).status AS pa_lookup_status,
       (sift.maintain('pa_plain'::regclass)).status AS pa_plain_status;

CREATE TEMP TABLE checks (
    ord int GENERATED ALWAYS AS IDENTITY,
    stage text PRIMARY KEY,
    n int NOT NULL,
    arms int NOT NULL,
    raw int NOT NULL,
    stored int NOT NULL,
    lookup_blks bigint NOT NULL,
    plain_blks bigint NOT NULL
);

CREATE PROCEDURE pg_temp.probe(stage text, q text, lookup_idx text, plain_idx text) LANGUAGE plpgsql AS $$
DECLARE
    j jsonb;
    p jsonb;
    g jsonb;
    l_oid oid := to_regclass(lookup_idx);
    p_oid oid := to_regclass(plain_idx);
    b_l bigint := 0;
    b_p bigint := 0;
BEGIN
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    EXECUTE 'CREATE TEMP TABLE wanted AS ' || q;

    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    EXECUTE 'PREPARE candidate AS ' || q;
    EXECUTE 'EXPLAIN (FORMAT JSON) EXECUTE candidate' INTO j;
    IF l_oid IS NOT NULL THEN
        b_l := pg_stat_get_xact_blocks_fetched(l_oid);
    END IF;
    IF p_oid IS NOT NULL THEN
        b_p := pg_stat_get_xact_blocks_fetched(p_oid);
    END IF;
    EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) EXECUTE candidate' INTO j;
    IF l_oid IS NOT NULL THEN
        b_l := pg_stat_get_xact_blocks_fetched(l_oid) - b_l;
    END IF;
    IF p_oid IS NOT NULL THEN
        b_p := pg_stat_get_xact_blocks_fetched(p_oid) - b_p;
    END IF;
    EXECUTE 'CREATE TEMP TABLE got AS EXECUTE candidate';
    DEALLOCATE candidate;

    IF EXISTS ((TABLE wanted EXCEPT ALL TABLE got) UNION ALL (TABLE got EXCEPT ALL TABLE wanted))
       OR NOT EXISTS (SELECT FROM wanted) THEN
        RAISE EXCEPTION 'Parity failure at %', stage;
    END IF;

    p := jsonb_path_query_first(j, '$.** ? (@."Custom Plan Provider" == "Sift Two-Level Aggregate")');
    g := p #> '{Sift,Granules}';
    IF p IS NULL OR p ->> 'Input Aggregate Count' IS DISTINCT FROM '2' THEN
        RAISE EXCEPTION 'Expected two-arm two-level aggregate at %, got %', stage, p;
    END IF;

    INSERT INTO checks (stage, n, arms, raw, stored, lookup_blks, plain_blks)
    SELECT stage, (SELECT count(*) FROM got),
           coalesce((p ->> 'Stored Preaggregate Arms')::int, 0),
           (g ->> 'Scanned')::int,
           coalesce((g ->> 'Answered From Stored Aggregates')::int, 0),
           b_l, b_p;

    DROP TABLE wanted, got;
END $$;

SELECT $q$
WITH ref_hint AS (
    SELECT count(*) AS c FROM dim_entity e JOIN dim_rules r ON r.kind = e.kind WHERE e.id = -1
), per_fact AS (
    SELECT 'all'::text AS grp, id, entity_id, avg(val) AS v, count(id) AS n
    FROM %1$I
    CROSS JOIN LATERAL jsonb_to_recordset(doc -> 'items') i(code text, slot text, tag text, extra text, val float8)
    WHERE event_date BETWEEN '2020-01-01' AND '2020-02-01' AND val IS NOT NULL
    GROUP BY id, entity_id
    UNION ALL
    SELECT extra AS grp, id, entity_id, avg(val) AS v, count(id) AS n
    FROM %1$I
    CROSS JOIN LATERAL jsonb_to_recordset(doc -> 'items') i(code text, slot text, tag text, extra text, val float8)
    WHERE event_date BETWEEN '2020-01-01' AND '2020-02-01' AND val IS NOT NULL
    GROUP BY id, entity_id, extra
)
SELECT grp, round(avg(v)::numeric, 6) AS metric, sum(n)::bigint AS n
FROM per_fact
GROUP BY grp
UNION ALL
SELECT 'hint', c::numeric, 0 FROM ref_hint WHERE c > 0
$q$ AS q_ab \gset

SELECT $q$
WITH ref_hint AS (
    SELECT count(*) AS c FROM dim_entity e JOIN dim_rules r ON r.kind = e.kind WHERE e.id = -1
), per_fact AS (
    SELECT extra AS grp, id, entity_id, avg(val) AS v, count(id) AS n
    FROM %1$I
    CROSS JOIN LATERAL jsonb_to_recordset(doc -> 'items') i(code text, slot text, tag text, extra text, val float8)
    WHERE event_date BETWEEN '2020-01-01' AND '2020-02-01' AND val IS NOT NULL
    GROUP BY id, entity_id, extra
    UNION ALL
    SELECT 'all'::text AS grp, id, entity_id, avg(val) AS v, count(id) AS n
    FROM %1$I
    CROSS JOIN LATERAL jsonb_to_recordset(doc -> 'items') i(code text, slot text, tag text, extra text, val float8)
    WHERE event_date BETWEEN '2020-01-01' AND '2020-02-01' AND val IS NOT NULL
    GROUP BY id, entity_id
)
SELECT grp, round(avg(v)::numeric, 6) AS metric, sum(n)::bigint AS n
FROM per_fact
GROUP BY grp
UNION ALL
SELECT 'hint', c::numeric, 0 FROM ref_hint WHERE c > 0
$q$ AS q_ba \gset

-- 1. Both indexes present: Arm A allows pa_lookup, Arm B vetoes pa_lookup and uses pa_plain.
CALL pg_temp.probe('ab_both', format(:'q_ab', 'facts'), 'pa_lookup', 'pa_plain');
CALL pg_temp.probe('ba_both', format(:'q_ba', 'facts'), 'pa_lookup', 'pa_plain');

-- 2. Stale preferred pa_lookup: both orders fall back to secondary pa_plain cleanly.
UPDATE dim_rules SET label = 'l7_updated' WHERE id = 7;
CALL pg_temp.probe('ab_stale_pref', format(:'q_ab', 'facts'), 'pa_lookup', 'pa_plain');
CALL pg_temp.probe('ba_stale_pref', format(:'q_ba', 'facts'), 'pa_lookup', 'pa_plain');

-- 3. Preferred pa_lookup dropped (missing preferred OID): secondary pa_plain still answers both arms.
DROP INDEX pa_lookup;
CALL pg_temp.probe('ab_plain_only', format(:'q_ab', 'facts'), 'pa_lookup', 'pa_plain');
CALL pg_temp.probe('ba_plain_only', format(:'q_ba', 'facts'), 'pa_lookup', 'pa_plain');

-- 4. Embedded preagg on base index + list_lookup stored index (no secondary plain index).
UPDATE dim_rules SET label = 'l7' WHERE id = 7;
CREATE TABLE facts_emb (id int PRIMARY KEY, entity_id int NOT NULL, event_date date NOT NULL, doc jsonb);
INSERT INTO facts_emb SELECT * FROM facts;
VACUUM (FREEZE, ANALYZE) facts_emb;

CREATE INDEX facts_emb_col ON facts_emb USING sift_col (id, entity_id, event_date, doc)
WITH (key_order = 'entity_id,event_date', preagg = 'basic',
      paths = 'doc.mapped astext,doc.items[]{code astext,slot astext,tag astext,extra astext,val float8}');

CREATE INDEX pa_emb_lookup ON facts_emb USING sift_preagg (entity_id, event_date)
WITH (base = 'facts_emb_col', unnest = 'doc.items', dims = 'label,band',
      measures = 'avg(val),count(val),per_fact', element_enum = 'tag', granularity = part,
      list_lookup = 'entity_id -> dim_entity(id,kind) | dim_rules(kind,code=code,slot=slot) -> (label,band) where label IS NOT NULL bypass doc.mapped');

SELECT (sift.maintain('pa_emb_lookup'::regclass)).status AS pa_emb_lookup_status;

CALL pg_temp.probe('ab_embedded', format(:'q_ab', 'facts_emb'), 'pa_emb_lookup', NULL);
CALL pg_temp.probe('ba_embedded', format(:'q_ba', 'facts_emb'), 'pa_emb_lookup', NULL);

-- 5. Runtime error during shared cohort execution cleans up shared handles cleanly.
DO $$
DECLARE
    caught bool := false;
BEGIN
    BEGIN
        PERFORM grp, CASE WHEN grp = 'all' THEN 1 / 0 ELSE 1 END
        FROM (
            WITH ref_hint AS (
                SELECT count(*) AS c FROM dim_entity e JOIN dim_rules r ON r.kind = e.kind WHERE e.id = -1
            ), per_fact AS (
                SELECT extra AS grp, id, entity_id, avg(val) AS v, count(id) AS n
                FROM facts_emb
                CROSS JOIN LATERAL jsonb_to_recordset(doc -> 'items') i(code text, slot text, tag text, extra text, val float8)
                WHERE event_date BETWEEN '2020-01-01' AND '2020-02-01' AND val IS NOT NULL
                GROUP BY id, entity_id, extra
                UNION ALL
                SELECT 'all'::text AS grp, id, entity_id, avg(val) AS v, count(id) AS n
                FROM facts_emb
                CROSS JOIN LATERAL jsonb_to_recordset(doc -> 'items') i(code text, slot text, tag text, extra text, val float8)
                WHERE event_date BETWEEN '2020-01-01' AND '2020-02-01' AND val IS NOT NULL
                GROUP BY id, entity_id
            )
            SELECT grp, avg(v) AS metric, sum(n)::bigint AS n
            FROM per_fact
            GROUP BY grp
            UNION ALL
            SELECT 'hint', c::float8, 0 FROM ref_hint WHERE c > 0
        ) q;
    EXCEPTION WHEN division_by_zero THEN
        caught := true;
    END;
    IF NOT caught THEN
        RAISE EXCEPTION 'Expected division_by_zero';
    END IF;
END $$;

CALL pg_temp.probe('ba_after_error', format(:'q_ba', 'facts_emb'), 'pa_emb_lookup', NULL);

-- 6. One fact an entity-day: the per-fact rollups fold nothing and are left out,
-- so both arm orders read rows and still match stock.
CREATE TABLE facts_fine (id int PRIMARY KEY, entity_id int NOT NULL, event_date date NOT NULL, doc jsonb);
INSERT INTO facts_fine SELECT id, entity_id, DATE '2020-01-01' + (id % 32), doc FROM facts;
VACUUM (FREEZE, ANALYZE) facts_fine;

CREATE INDEX facts_fine_col ON facts_fine USING sift_col (id, entity_id, event_date, doc)
WITH (key_order = 'entity_id,event_date', preagg = 'off',
      paths = 'doc.mapped astext,doc.items[]{code astext,slot astext,tag astext,extra astext,val float8}');

CREATE INDEX pa_fine_lookup ON facts_fine USING sift_preagg (entity_id, event_date)
WITH (base = 'facts_fine_col', unnest = 'doc.items', dims = 'label,band',
      measures = 'avg(val),count(val),per_fact', element_enum = 'tag', granularity = part,
      list_lookup = 'entity_id -> dim_entity(id,kind) | dim_rules(kind,code=code,slot=slot) -> (label,band) where label IS NOT NULL bypass doc.mapped');

CREATE INDEX pa_fine_plain ON facts_fine USING sift_preagg (entity_id, event_date)
WITH (base = 'facts_fine_col', unnest = 'doc.items', dims = 'extra,slot',
      measures = 'avg(val),count(val),per_fact', element_enum = 'tag', granularity = granule);

SELECT (sift.maintain('pa_fine_lookup'::regclass)).status AS pa_fine_lookup_status,
       (sift.maintain('pa_fine_plain'::regclass)).status AS pa_fine_plain_status;

CALL pg_temp.probe('ab_fine', format(:'q_ab', 'facts_fine'), 'pa_fine_lookup', 'pa_fine_plain');
CALL pg_temp.probe('ba_fine', format(:'q_ba', 'facts_fine'), 'pa_fine_lookup', 'pa_fine_plain');

SELECT stage, n, arms,
       raw = 0 AS zero_raw,
       raw = 0 AND stored > 0 AS all_stored,
       lookup_blks > 0 AS used_lookup,
       plain_blks > 0 AS used_plain
FROM checks ORDER BY ord;

DO $$
DECLARE
    ab record;
    ba record;
    emb_ab record;
    emb_ba record;
BEGIN
    SELECT * INTO ab FROM checks WHERE stage = 'ab_both';
    SELECT * INTO ba FROM checks WHERE stage = 'ba_both';
    IF ab.arms <> 2 OR ba.arms <> 2
       OR ab.raw <> 0 OR ba.raw <> 0
       OR ab.stored <= 0 OR ab.stored <> ba.stored
       OR ab.lookup_blks <= 0 OR ba.lookup_blks <= 0
       OR ab.plain_blks <= 0 OR ba.plain_blks <= 0 THEN
        RAISE EXCEPTION 'Arm-order asymmetry with both indexes: ab=%, ba=%', ab, ba;
    END IF;

    SELECT * INTO emb_ab FROM checks WHERE stage = 'ab_embedded';
    SELECT * INTO emb_ba FROM checks WHERE stage = 'ba_embedded';
    IF emb_ab.arms <> emb_ba.arms
       OR emb_ab.stored <= 0 OR emb_ab.stored <> emb_ba.stored
       OR emb_ab.raw <> emb_ba.raw
       OR emb_ab.lookup_blks <= 0 OR emb_ba.lookup_blks <= 0 THEN
        RAISE EXCEPTION 'Arm-order asymmetry with embedded index: ab=%, ba=%', emb_ab, emb_ba;
    END IF;

    SELECT * INTO ab FROM checks WHERE stage = 'ab_fine';
    SELECT * INTO ba FROM checks WHERE stage = 'ba_fine';
    IF ab.arms <> 0 OR ba.arms <> 0 OR ab.stored <> 0 OR ba.stored <> 0 OR ab.raw <= 0 OR ab.raw <> ba.raw THEN
        RAISE EXCEPTION 'Rollups that fold nothing must be left out in both arm orders: ab=%, ba=%', ab, ba;
    END IF;
END $$;

DROP SCHEMA two_preagg_arm_veto_order CASCADE;
