-- Unfused 3-arm Two-Level Aggregate with two-hop list_lookup, bypass, and NULL second label:
-- must stream all 3 arms in one scan with shared lookup probes, and keep streaming the selective star once
-- summaries cover every arm, because the stream reads less than the summaries decode.
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
SET jit = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET work_mem = '64MB';
SET maintenance_work_mem = '96MB';
CREATE EXTENSION IF NOT EXISTS pg_sift_test;

CREATE TEMP TABLE stations(id int PRIMARY KEY, kind text NOT NULL);
INSERT INTO stations SELECT i, 'k' || (i % 4) FROM generate_series(0, 63) i;

CREATE TEMP TABLE station_groups(gid int, station_id int, PRIMARY KEY(gid, station_id));
INSERT INTO station_groups SELECT i / 4 % 4, i FROM generate_series(0, 63) i;

CREATE TEMP TABLE catalog_rules(id int PRIMARY KEY, kind text, tag text, code text, cat_a text, cat_b text, scope_ids int[]);
INSERT INTO catalog_rules
SELECT i, 'k' || (i % 4), 't' || (i / 4 % 16), 'c' || (i / 64),
       'a' || (i / 4 % 4), CASE WHEN i / 4 % 11 <> 0 THEN 'b' || (i / 64 % 5) END, NULL
FROM generate_series(0, 8191) i;
CREATE UNIQUE INDEX catalog_rule_key ON catalog_rules(kind, tag, code);

CREATE TEMP TABLE readings(id int PRIMARY KEY, station_id int NOT NULL, day date NOT NULL,
    zone int, payload jsonb, retired timestamp);
CREATE FUNCTION pg_temp.reading_rows(repeat int) RETURNS SETOF readings LANGUAGE sql AS $f$
SELECT i, i / 128,
       date '2012-01-01' + CASE WHEN k < 6 THEN 14 + k / 2 * 10 + k % 2 * 31 ELSE 100 + k END,
       i % 3,
       jsonb_build_object('items', jsonb_build_array(
           jsonb_build_object('tag', 't' || (j % 16), 'code', 'c' || (j % 17), 'flag', 'x', 'val', j % 9),
           jsonb_build_object('tag', 't' || (j % 16), 'code', 'c' || (j % 17 + 1), 'flag', 'y', 'val', j % 9 + 1),
           jsonb_build_object('tag', 't' || (j % 16), 'code', 'c' || (j % 17 + 2), 'flag', 'z', 'val', j % 9 + 2)))
       || CASE WHEN j % 13 = 0 THEN '{"direct":true}' ELSE '{}' END::jsonb,
       NULL::timestamp
FROM generate_series(0, 8191) i
CROSS JOIN LATERAL (SELECT i / repeat AS j, i % 128 / repeat AS k) r
$f$;
INSERT INTO readings SELECT * FROM pg_temp.reading_rows(1);
CREATE INDEX readings_by_day ON readings(day, station_id);
VACUUM (FREEZE, ANALYZE) stations, station_groups, catalog_rules, readings;

CREATE INDEX stations_log ON stations USING sift_col(id) WITH (track_changes = 'id');
CREATE INDEX catalog_rules_log ON catalog_rules USING sift_col(id) WITH (track_changes = 'id');
CREATE INDEX readings_col ON readings USING sift_col(id, station_id, day, zone, payload, retired)
    WITH (key_order = 'station_id,day', time_slice = '1 year',
          paths = 'payload.direct astext, payload.items[]{tag astext, code astext, flag astext, val float8}',
          preagg = 'off');

CREATE TEMP TABLE metrics(stage text PRIMARY KEY, provider text, n int, arms int, streamed int, stored_arms int,
    raw int, stored int, probes bigint, rule_rows bigint, touches bigint);

CREATE PROCEDURE pg_temp.run_check(stage text, days int, expect_sift bool) LANGUAGE plpgsql AS $$
DECLARE
    q text := format($q$
WITH chosen AS MATERIALIZED (
    SELECT * FROM stations WHERE id IN (SELECT station_id FROM station_groups WHERE gid = 1)
), slots(slot) AS (VALUES ('p'), ('q')), active AS NOT MATERIALIZED (
    SELECT r.id, r.station_id, s.kind, r.payload, 'p'::text AS slot
    FROM readings r JOIN chosen s ON s.id = r.station_id
    WHERE retired IS NULL AND day BETWEEN '2012-01-15' AND %1$L
    UNION ALL
    SELECT r.id, r.station_id, s.kind, r.payload, 'q'::text AS slot
    FROM readings r JOIN chosen s ON s.id = r.station_id
    WHERE retired IS NULL AND day BETWEEN '2012-02-15' AND %2$L
), expanded AS NOT MATERIALIZED (
    SELECT r.id, station_id, slot,
           CASE WHEN jsonb_exists(payload, 'direct') THEN i.tag ELSE m.cat_a END AS a,
           CASE WHEN jsonb_exists(payload, 'direct') THEN i.code ELSE m.cat_b END AS b,
           i.flag, i.val
    FROM active r CROSS JOIN LATERAL jsonb_to_recordset(payload['items']) i(tag text, code text, flag text, val float8)
    LEFT JOIN LATERAL (
        SELECT cat_a, cat_b FROM catalog_rules c
        WHERE coalesce(scope_ids, '{}'::int[]) = '{}'::int[] AND cat_a IS NOT NULL
          AND c.kind = r.kind AND c.tag = i.tag AND c.code = i.code
          AND NOT jsonb_exists(payload, 'direct')
        LIMIT 1
    ) m ON true
    WHERE i.val IS NOT NULL
), cells AS (
    SELECT id, station_id, slot, a, b, avg(val) AS v,
           count(id) FILTER (WHERE flag = 'x') AS x,
           count(id) FILTER (WHERE flag = 'y') AS y,
           count(id) FILTER (WHERE flag = 'z') AS z,
           count(id) AS n
    FROM expanded WHERE a IS NOT NULL GROUP BY 1, 2, 3, 4, 5
    UNION ALL
    SELECT id, station_id, slot, a, NULL::text, avg(val),
           count(id) FILTER (WHERE flag = 'x'),
           count(id) FILTER (WHERE flag = 'y'),
           count(id) FILTER (WHERE flag = 'z'),
           count(id)
    FROM expanded WHERE a IS NOT NULL GROUP BY 1, 2, 3, 4
    UNION ALL
    SELECT id, station_id, slot, NULL::text, NULL::text, avg(val),
           count(id) FILTER (WHERE flag = 'x'),
           count(id) FILTER (WHERE flag = 'y'),
           count(id) FILTER (WHERE flag = 'z'),
           count(id)
    FROM expanded GROUP BY 1, 2, 3
)
SELECT slot, a, b, round(avg(v)::numeric, 6) AS avg_v, sum(x) AS sx, sum(y) AS sy, sum(z) AS sz, sum(n) AS sn,
       count(DISTINCT id) AS nf, count(DISTINCT station_id) AS ns,
       count(DISTINCT id) FILTER (WHERE v >= 8) AS hi,
       count(DISTINCT id) FILTER (WHERE v < 6) AS lo
FROM slots LEFT JOIN cells USING (slot) GROUP BY 1, 2, 3
$q$, date '2012-01-15' + days - 1, date '2012-02-15' + days - 1);
    j jsonb;
    p jsonb;
    g jsonb;
    probes bigint;
    rule_rows bigint;
BEGIN
    PERFORM set_config('sift.enable_agg', 'off', true),
            set_config('sift.enable_scan', 'off', true),
            set_config('sift.enable_col_scan', 'off', true);
    EXECUTE 'CREATE TEMP TABLE wanted AS ' || q;

    PERFORM set_config('sift.enable_agg', 'on', true),
            set_config('sift.enable_scan', 'on', true),
            set_config('sift.enable_col_scan', 'on', true);
    probes := pg_stat_get_xact_numscans('catalog_rule_key'::regclass);
    rule_rows := pg_stat_get_xact_tuples_returned('catalog_rules'::regclass);
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON' ||
            CASE WHEN current_setting('server_version_num')::int >= 180000 THEN ', SIFT' ELSE '' END ||
            ') CREATE TEMP TABLE got AS ' || q INTO j;
    probes := pg_stat_get_xact_numscans('catalog_rule_key'::regclass) - probes;
    rule_rows := pg_stat_get_xact_tuples_returned('catalog_rules'::regclass) - rule_rows;
    p := j #> '{0,Plan}';
    g := p #> '{Sift,Granules}';

    IF expect_sift THEN
        IF p->>'Custom Plan Provider' IS DISTINCT FROM 'Sift Two-Level Aggregate'
           OR (p->>'Input Aggregate Count')::int IS DISTINCT FROM 3 OR g IS NULL THEN
            RAISE EXCEPTION 'Expected 3-arm Sift Two-Level Aggregate for %', stage;
        END IF;
    ELSIF p->>'Custom Plan Provider' IS NOT NULL THEN
        RAISE EXCEPTION 'Expected native plan for %', stage;
    END IF;
    IF EXISTS ((TABLE wanted EXCEPT ALL TABLE got) UNION ALL (TABLE got EXCEPT ALL TABLE wanted)) THEN
        RAISE EXCEPTION 'Parity mismatch for %', stage;
    END IF;

    INSERT INTO metrics VALUES (
        stage,
        coalesce(p->>'Custom Plan Provider', p->>'Node Type'),
        (SELECT count(*) FROM wanted),
        (p->>'Input Aggregate Count')::int,
        coalesce((p->>'Streamed Arms')::int, 0),
        coalesce((p->>'Stored Preaggregate Arms')::int, 0),
        coalesce((g->>'Scanned')::int, 0),
        coalesce((g->>'Answered From Stored Aggregates')::int, 0),
        probes,
        rule_rows,
        (p->>'Shared Hit Blocks')::bigint + (p->>'Shared Read Blocks')::bigint +
        (p->>'Local Hit Blocks')::bigint + (p->>'Local Read Blocks')::bigint
    );
    DROP TABLE wanted, got;
END $$;

-- Without summaries, the 1-day window picks native Aggregate after 67755349bc (cost 228.92 vs Sift 271.16;
-- 1-day measured warm medians: native 3.087 ms vs Sift 5.504 ms), while the 31-day window streams all 3 arms.
CALL pg_temp.run_check('base', 1, false);
CALL pg_temp.run_check('base_wide', 31, true);

SELECT $$station_id -> stations(id, kind) | catalog_rules(kind, tag=tag, code=code) -> (cat_a, cat_b) $$ ||
       $$where COALESCE(scope_ids, '{}'::integer[]) = '{}'::integer[] AND cat_a IS NOT NULL bypass payload.direct$$ lookup \gset

CREATE INDEX readings_monthly ON readings USING sift_preagg(station_id, date_trunc('month', day::timestamp))
    WITH (base = 'readings_col', unnest = 'payload.items', dims = 'cat_a, cat_b',
          measures = 'avg(val), count(val), buckets(val, 6.0, 8.0), per_fact',
          element_enum = flag, list_lookup = :'lookup', granularity = part) WHERE retired IS NULL;
CREATE INDEX readings_daily ON readings USING sift_preagg(station_id, day)
    WITH (base = 'readings_col', unnest = 'payload.items', dims = 'cat_a, cat_b',
          measures = 'avg(val), count(val), buckets(val, 6.0, 8.0), per_fact',
          element_enum = flag, list_lookup = :'lookup', granularity = granule) WHERE retired IS NULL;

SELECT count(*) > 0 AS stats_reset FROM sift._test_read_stats(true);
CALL pg_temp.run_check('indexed', 1, true);
CREATE TEMP TABLE indexed_reads AS
SELECT sum(value) FILTER (WHERE key = 'preagg_stored_opens') AS opens,
       sum(value) FILTER (WHERE key = 'preagg_gran_reads') AS decoded
FROM sift._test_read_stats();
CALL pg_temp.run_check('wide', 31, true);

-- Summaries whose second label is NULL in some selected cells cannot cover the 2-dim/1-dim arms,
-- while the 0-dim overall rollup (kept by element folding) answers 1 arm from stored summaries.
-- One open reads the ledger, the part directory and the cube descriptors: at most 32 pages over the stream.
SELECT c.stage,
       c.streamed = 2 AS streamed_ok,
       c.stored_arms = 1 AS stored_arms_ok,
       r.opens = 1 AS one_open_ok,
       r.decoded > 0 AS decoded_ok,
       c.touches <= b.touches + 32 * r.opens AS touches_ok
FROM metrics c
JOIN metrics b ON b.stage = 'base'
CROSS JOIN indexed_reads r
WHERE c.stage = 'indexed';

SELECT c.stage,
       c.arms = 3 AS arms_ok,
       c.streamed = 2 AS streamed_ok,
       c.stored_arms = 1 AS stored_arms_ok,
       c.raw <= b.raw AS raw_ok,
       c.probes <= b.probes AS probes_ok,
       c.rule_rows = 0 AS rule_rows_ok,
       c.touches <= 2 * b.touches AS touches_ok
FROM metrics c
JOIN metrics b ON b.stage = 'base_wide'
WHERE c.stage = 'wide';

-- A never-NULL second label lets the summaries cover all 3 arms: the 1-day selective window streams
-- all 3 arms (cheaper than decoding all 3 stored arms), while the 31-day window answers all 3 arms
-- from stored summaries (stored_arms=3, stored=9, raw=0, probes=0).
UPDATE catalog_rules SET cat_b = 'b0' WHERE cat_b IS NULL;
DO $$ BEGIN PERFORM sift.maintain('readings_monthly'); PERFORM sift.maintain('readings_daily'); END $$;
CALL pg_temp.run_check('nonnull_covered_1d', 1, true);
CALL pg_temp.run_check('nonnull_covered', 31, true);

SELECT c.stage,
       c.arms = 3 AS arms_ok,
       c.streamed = 3 AS streamed_ok,
       c.stored_arms = 0 AS stored_arms_ok,
       c.stored = 0 AS stored_ok,
       c.touches < 1049 AS touches_ok
FROM metrics c
WHERE c.stage = 'nonnull_covered_1d';

SELECT c.stage,
       c.arms = 3 AS arms_ok,
       c.streamed = 0 AS streamed_ok,
       c.stored_arms = 3 AS stored_arms_ok,
       c.raw <= b.raw AS raw_ok,
       c.stored = 9 AS stored_ok,
       c.probes <= b.probes AS probes_ok
FROM metrics c
JOIN metrics b ON b.stage = 'base_wide'
WHERE c.stage = 'nonnull_covered';

-- When every group in the granule has cat_b NULL, the exact null-pattern summary proves it without decoding
-- the 2-dim cube; only the 3 granules of the 0-dim overall rollup arm are decoded (r.decoded = c.stored).
UPDATE readings SET payload = payload - 'direct' WHERE jsonb_exists(payload, 'direct');
UPDATE catalog_rules SET cat_b = NULL;
DO $$ BEGIN PERFORM sift.maintain('readings_monthly'); PERFORM sift.maintain('readings_daily'); END $$;
SELECT count(*) > 0 AS stats_reset FROM sift._test_read_stats(true);
CALL pg_temp.run_check('all_null_1d', 1, true);
CREATE TEMP TABLE all_null_reads AS
SELECT sum(value) FILTER (WHERE key = 'preagg_stored_opens') AS opens,
       sum(value) FILTER (WHERE key = 'preagg_gran_reads') AS decoded
FROM sift._test_read_stats();
SELECT c.stage,
       c.streamed = 2 AS streamed_ok,
       c.stored_arms = 1 AS stored_arms_ok,
       r.opens >= 1 AS open_ok,
       r.decoded = c.stored AS no_decode_ok
FROM metrics c
CROSS JOIN all_null_reads r
WHERE c.stage = 'all_null_1d';

SELECT count(*) = 3 AND min(backend_visits) > 0 AS visited FROM sift._test_phases()
WHERE phase_id = 'col.preagg.null_patterns' AND unit = 'count'
  AND resource_id IN ('assemble.visits', 'cube_nulls.visits', 'gran_nulls_add.visits');
DROP FUNCTION pg_temp.reading_rows(int);
DROP PROCEDURE pg_temp.run_check(text, int, bool);
DROP TABLE metrics, indexed_reads, all_null_reads, readings, catalog_rules, station_groups, stations;
DROP EXTENSION pg_sift_test;
