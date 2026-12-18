-- A 3-arm Two-Level Aggregate over a lateral jsonb unnest with a two-hop lookup streams its arms from one scan:
-- the scan, the unnest calls and the lookup probes are paid once, not once per arm. A wide window must plan the
-- stream (fewer buffer touches and probes than native PostgreSQL); a narrow window stays native.
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
SET jit = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET work_mem = '64MB';
SET maintenance_work_mem = '96MB';
CREATE EXTENSION IF NOT EXISTS pg_sift_test;

CREATE TEMP TABLE depots(id int PRIMARY KEY, region text NOT NULL);
INSERT INTO depots SELECT i, 'r' || (i % 4) FROM generate_series(0, 127) i;

CREATE TEMP TABLE depot_sets(sid int, depot_id int, PRIMARY KEY(sid, depot_id));
INSERT INTO depot_sets SELECT i / 4 % 4, i FROM generate_series(0, 127) i;

CREATE TEMP TABLE tariffs(id int PRIMARY KEY, region text, sku text, lane text, tier_a text, tier_b text, only_ids int[]);
INSERT INTO tariffs
SELECT i, 'r' || (i % 4), 's' || (i / 4 % 16), 'l' || (i / 64),
       'a' || (i / 4 % 4), CASE WHEN i / 4 % 11 <> 0 THEN 'b' || (i / 64 % 5) END, NULL
FROM generate_series(0, 16383) i;
CREATE UNIQUE INDEX tariff_key ON tariffs(region, sku, lane);

CREATE TEMP TABLE shipments(id int PRIMARY KEY, depot_id int NOT NULL, shipped date NOT NULL,
    bay int, manifest jsonb, voided timestamp);
INSERT INTO shipments
SELECT i, i / 128,
       date '2014-01-01' + CASE WHEN i % 128 < 6 THEN 14 + i % 128 / 2 * 10 + i % 2 * 31 ELSE 100 + i % 128 END
       + CASE WHEN i >= 16338 THEN 365 ELSE 0 END,
       i % 3,
       jsonb_build_object('lines', jsonb_build_array(
           jsonb_build_object('sku', 's' || (i % 16), 'lane', 'l' || (i % 23), 'kind', 'x', 'qty', i % 9),
           jsonb_build_object('sku', 's' || (i % 16), 'lane', 'l' || (i % 23 + 1), 'kind', 'y', 'qty', i % 9 + 1),
           jsonb_build_object('sku', 's' || (i % 16), 'lane', 'l' || (i % 23 + 2), 'kind', 'z', 'qty', i % 9 + 2)))
       || CASE WHEN i % 13 = 0 THEN '{"flat":true}' ELSE '{}' END::jsonb,
       NULL
FROM generate_series(0, 16383) i;
CREATE INDEX shipments_by_day ON shipments(shipped, depot_id);
VACUUM (FREEZE, ANALYZE) depots, depot_sets, tariffs, shipments;

CREATE INDEX depots_log ON depots USING sift_col(id) WITH (track_changes = 'id');
CREATE INDEX tariffs_log ON tariffs USING sift_col(id) WITH (track_changes = 'id');
CREATE INDEX shipments_col ON shipments USING sift_col(id, depot_id, shipped, bay, manifest, voided)
    WITH (key_order = 'depot_id,shipped', time_slice = '1 year',
          paths = 'manifest.flat astext, manifest.lines[]{sku astext, lane astext, kind astext, qty float8}',
          preagg = 'off');

CREATE TEMP TABLE runs(stage text, engine text, provider text, arms int, streamed int, probes bigint, touches bigint,
    PRIMARY KEY(stage, engine));

CREATE PROCEDURE pg_temp.run_check(stage text, days int) LANGUAGE plpgsql AS $$
DECLARE
    q text := format($q$
WITH chosen AS MATERIALIZED (
    SELECT * FROM depots WHERE id IN (SELECT depot_id FROM depot_sets WHERE sid = 1)
), slots(slot) AS (VALUES ('p'), ('q')), active AS NOT MATERIALIZED (
    SELECT s.id, s.depot_id, d.region, s.manifest, 'p'::text AS slot
    FROM shipments s JOIN chosen d ON d.id = s.depot_id
    WHERE voided IS NULL AND shipped BETWEEN '2014-01-15' AND %1$L
    UNION ALL
    SELECT s.id, s.depot_id, d.region, s.manifest, 'q'::text AS slot
    FROM shipments s JOIN chosen d ON d.id = s.depot_id
    WHERE voided IS NULL AND shipped BETWEEN '2014-02-15' AND %2$L
), expanded AS NOT MATERIALIZED (
    SELECT s.id, depot_id, slot,
           CASE WHEN jsonb_exists(manifest, 'flat') THEN l.sku ELSE t.tier_a END AS a,
           CASE WHEN jsonb_exists(manifest, 'flat') THEN l.lane ELSE t.tier_b END AS b,
           l.kind, l.qty
    FROM active s CROSS JOIN LATERAL jsonb_to_recordset(manifest['lines']) l(sku text, lane text, kind text, qty float8)
    LEFT JOIN LATERAL (
        SELECT tier_a, tier_b FROM tariffs t
        WHERE coalesce(only_ids, '{}'::int[]) = '{}'::int[] AND tier_a IS NOT NULL
          AND t.region = s.region AND t.sku = l.sku AND t.lane = l.lane
          AND NOT jsonb_exists(manifest, 'flat')
        LIMIT 1
    ) t ON true
    WHERE l.qty IS NOT NULL
), cells AS (
    SELECT id, depot_id, slot, a, b, avg(qty) AS v,
           count(id) FILTER (WHERE kind = 'x') AS x, count(id) FILTER (WHERE kind = 'y') AS y,
           count(id) FILTER (WHERE kind = 'z') AS z, count(id) AS n
    FROM expanded WHERE a IS NOT NULL GROUP BY 1, 2, 3, 4, 5
    UNION ALL
    SELECT id, depot_id, slot, a, NULL::text, avg(qty),
           count(id) FILTER (WHERE kind = 'x'), count(id) FILTER (WHERE kind = 'y'),
           count(id) FILTER (WHERE kind = 'z'), count(id)
    FROM expanded WHERE a IS NOT NULL GROUP BY 1, 2, 3, 4
    UNION ALL
    SELECT id, depot_id, slot, NULL::text, NULL::text, avg(qty),
           count(id) FILTER (WHERE kind = 'x'), count(id) FILTER (WHERE kind = 'y'),
           count(id) FILTER (WHERE kind = 'z'), count(id)
    FROM expanded GROUP BY 1, 2, 3
)
SELECT slot, a, b, avg(v) AS avg_v, sum(x) AS sx, sum(y) AS sy, sum(z) AS sz, sum(n) AS sn,
       count(DISTINCT id) AS nf, count(DISTINCT depot_id) AS nd,
       count(DISTINCT id) FILTER (WHERE v >= 8) AS hi, count(DISTINCT id) FILTER (WHERE v < 6) AS lo
FROM slots LEFT JOIN cells USING (slot) GROUP BY 1, 2, 3
$q$, date '2014-01-15' + days - 1, date '2014-02-15' + days - 1);
    j jsonb;
    p jsonb;
    probes bigint;
    fast bool;
BEGIN
    FOREACH fast IN ARRAY ARRAY[false, true] LOOP
        PERFORM set_config('sift.enable_agg', fast::text, true),
                set_config('sift.enable_scan', fast::text, true),
                set_config('sift.enable_col_scan', fast::text, true);
        probes := pg_stat_get_xact_numscans('tariff_key'::regclass);
        EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON' ||
                CASE WHEN fast AND current_setting('server_version_num')::int >= 180000 THEN ', SIFT' ELSE '' END ||
                ') CREATE TEMP TABLE ' || CASE WHEN fast THEN 'got' ELSE 'wanted' END || ' AS ' || q INTO j;
        p := j #> '{0,Plan}';
        INSERT INTO runs VALUES (stage, CASE WHEN fast THEN 'sift' ELSE 'pg' END, p->>'Custom Plan Provider',
            (p->>'Input Aggregate Count')::int, coalesce((p->>'Streamed Arms')::int, 0),
            pg_stat_get_xact_numscans('tariff_key'::regclass) - probes,
            (p->>'Shared Hit Blocks')::bigint + (p->>'Shared Read Blocks')::bigint +
            (p->>'Local Hit Blocks')::bigint + (p->>'Local Read Blocks')::bigint);
    END LOOP;
    IF EXISTS ((TABLE wanted EXCEPT ALL TABLE got) UNION ALL (TABLE got EXCEPT ALL TABLE wanted)) THEN
        RAISE EXCEPTION 'Parity mismatch for %', stage;
    END IF;
    DROP TABLE wanted, got;
END $$;

CALL pg_temp.run_check('narrow', 1);
CALL pg_temp.run_check('wide', 31);

-- narrow: native; wide: one 3-arm stream with fewer touches and lookup probes than native PostgreSQL
SELECT s.stage,
       s.provider IS NOT DISTINCT FROM CASE WHEN s.stage = 'wide' THEN 'Sift Two-Level Aggregate' END AS plan_ok,
       s.stage = 'narrow' OR (s.arms = 3 AND s.streamed = 3) AS stream_ok,
       s.stage = 'narrow' OR (s.touches < p.touches AND s.probes < p.probes) AS work_ok
FROM runs s JOIN runs p ON p.stage = s.stage AND p.engine = 'pg'
WHERE s.engine = 'sift'
ORDER BY s.stage DESC;

SELECT count(*) = 3 AND min(backend_visits) > 0 AS visited FROM sift._test_phases()
WHERE phase_id = 'agg.two.stream_specs' AND unit = 'count'
  AND resource_id IN ('stream_specs.visits', 'stream_spec_ok.visits', 'stream_arm.visits');
DROP PROCEDURE pg_temp.run_check(text, int);
DROP TABLE runs, shipments, tariffs, depot_sets, depots;
DROP EXTENSION pg_sift_test;
