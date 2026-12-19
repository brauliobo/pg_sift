-- A shared 3-arm rollup served by daily granule summaries over a window that holds no whole calendar month:
-- the executor prices the stored read against one shared stream instead of reading the stored cubes unpriced,
-- and answers like PostgreSQL whichever read wins.
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test;
SET jit = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET work_mem = '64MB';
SET maintenance_work_mem = '96MB';

CREATE TEMP TABLE stations(id int PRIMARY KEY, kind text NOT NULL);
INSERT INTO stations SELECT i, 'k' || (i % 4) FROM generate_series(0, 63) i;

CREATE TEMP TABLE station_groups(gid int, station_id int, PRIMARY KEY(gid, station_id));
INSERT INTO station_groups SELECT i / 4 % 4, i FROM generate_series(0, 63) i;

CREATE TEMP TABLE catalog_rules(id int PRIMARY KEY, kind text, tag text, code text, cat_a text, cat_b text, scope_ids int[]);
INSERT INTO catalog_rules
SELECT i, 'k' || (i % 4), 't' || (i / 4 % 16), 'c' || (i / 64),
       'a' || (i / 4 % 4), 'b' || (i / 64 % 5), NULL
FROM generate_series(0, 8191) i;
CREATE UNIQUE INDEX catalog_rule_key ON catalog_rules(kind, tag, code);

CREATE TEMP TABLE readings(id int PRIMARY KEY, station_id int NOT NULL, day date NOT NULL,
    zone int, payload jsonb, retired timestamp);
INSERT INTO readings
SELECT i, i / 128,
       date '2012-01-01' + CASE WHEN i % 128 < 6 THEN 14 + i % 128 / 2 * 10 + i % 2 * 31 ELSE 100 + i % 128 END,
       i % 3,
       jsonb_build_object('items', jsonb_build_array(
           jsonb_build_object('tag', 't' || (i % 16), 'code', 'c' || (i % 17), 'flag', 'x', 'val', i % 9),
           jsonb_build_object('tag', 't' || (i % 16), 'code', 'c' || (i % 17 + 1), 'flag', 'y', 'val', i % 9 + 1),
           jsonb_build_object('tag', 't' || (i % 16), 'code', 'c' || (i % 17 + 2), 'flag', 'z', 'val', i % 9 + 2)))
       || CASE WHEN i % 13 = 0 THEN '{"direct":true}' ELSE '{}' END::jsonb,
       NULL
FROM generate_series(0, 8191) i;
CREATE INDEX readings_by_day ON readings(day, station_id);
VACUUM (FREEZE, ANALYZE) stations, station_groups, catalog_rules, readings;

CREATE INDEX stations_log ON stations USING sift_col(id) WITH (track_changes = 'id');
CREATE INDEX catalog_rules_log ON catalog_rules USING sift_col(id) WITH (track_changes = 'id');
CREATE INDEX readings_col ON readings USING sift_col(id, station_id, day, zone, payload, retired)
    WITH (key_order = 'station_id,day', time_slice = '1 year',
          paths = 'payload.direct astext, payload.items[]{tag astext, code astext, flag astext, val float8}',
          preagg = 'off');

SELECT $$station_id -> stations(id, kind) | catalog_rules(kind, tag=tag, code=code) -> (cat_a, cat_b) $$ ||
       $$where COALESCE(scope_ids, '{}'::integer[]) = '{}'::integer[] AND cat_a IS NOT NULL bypass payload.direct$$ lookup \gset

CREATE INDEX readings_daily ON readings USING sift_preagg(station_id, day)
    WITH (base = 'readings_col', unnest = 'payload.items', dims = 'cat_a, cat_b',
          measures = 'avg(val), count(val), buckets(val, 6.0, 8.0), per_fact',
          element_enum = flag, list_lookup = :'lookup', granularity = granule) WHERE retired IS NULL;

CREATE PROCEDURE pg_temp.run_check(days int) LANGUAGE plpgsql AS $$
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
    p jsonb;
BEGIN
    PERFORM set_config('sift.enable_agg', 'off', true),
            set_config('sift.enable_scan', 'off', true),
            set_config('sift.enable_col_scan', 'off', true);
    EXECUTE 'CREATE TEMP TABLE wanted AS ' || q;
    PERFORM set_config('sift.enable_agg', 'on', true),
            set_config('sift.enable_scan', 'on', true),
            set_config('sift.enable_col_scan', 'on', true);
    PERFORM sift._test_read_stats(true);
    EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE got AS ' || q INTO p;
    p := p #> '{0,Plan}';
    IF p->>'Custom Plan Provider' IS DISTINCT FROM 'Sift Two-Level Aggregate' OR (p->>'Input Aggregate Count')::int <> 3 THEN
        RAISE EXCEPTION 'Expected a 3-arm Sift Two-Level Aggregate over % days', days;
    END IF;
    IF EXISTS ((TABLE wanted EXCEPT ALL TABLE got) UNION ALL (TABLE got EXCEPT ALL TABLE wanted)) THEN
        RAISE EXCEPTION 'Parity mismatch over % days', days;
    END IF;
    DROP TABLE wanted, got;
END $$;

CALL pg_temp.run_check(31);
SELECT value = 1 AS granule_rollup_priced FROM sift._test_read_stats() WHERE key = 'preagg_rollup_priced';

DROP PROCEDURE pg_temp.run_check(int);
DROP TABLE readings, catalog_rules, station_groups, stations;
DROP EXTENSION pg_sift_test;
