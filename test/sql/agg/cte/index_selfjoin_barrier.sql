SET client_min_messages = warning;
SET jit = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET work_mem = '32MB';
SET maintenance_work_mem = '96MB';

CREATE SCHEMA index_selfjoin_barrier;
SET search_path = index_selfjoin_barrier, public;

CREATE UNLOGGED TABLE dim_group_members (
    group_id int NOT NULL,
    entity_id int NOT NULL,
    PRIMARY KEY (group_id, entity_id)
);
INSERT INTO dim_group_members
SELECT 10, i FROM generate_series(1, 12) i
UNION ALL
SELECT 20, i FROM generate_series(13, 24) i;

CREATE UNLOGGED TABLE facts (
    fact_id int PRIMARY KEY,
    entity_id int NOT NULL,
    event_date date NOT NULL,
    origin int NOT NULL,
    metrics jsonb NOT NULL,
    payload text NOT NULL
);
INSERT INTO facts
SELECT i,
       1 + ((i - 1) % 24),
       DATE '2024-01-01' + (((i - 1) / 32) % 730),
       1 + ((i - 1) % 3),
       jsonb_build_object(
           'overall', ((i % 5) * 2),
           'speed',   (((i + 1) % 5) * 2),
           'quality', (((i + 2) % 5) * 2)
       ),
       repeat('p', 400)
FROM generate_series(1, 24576) i;

VACUUM (FREEZE, ANALYZE) dim_group_members, facts;

CREATE INDEX facts_col ON facts
    USING sift_col (fact_id, entity_id, event_date, origin, metrics)
    WITH (key_order = 'entity_id,event_date', paths = 'metrics.* float8', buckets = 'metrics.*: [4.0, 8.0]', preagg = 'off');

CREATE TEMP TABLE checks (
    ord int PRIMARY KEY,
    case_name text NOT NULL,
    sift_nodes int NOT NULL,
    pg_fact_scans int NOT NULL,
    touches int NOT NULL,
    diff int NOT NULL
);

CREATE PROCEDURE probe_case(p_ord int, p_case text, p_sql text)
LANGUAGE plpgsql AS $$
DECLARE
    j jsonb;
    p jsonb;
    sn int;
    fs int;
    tchs int;
    d int;
    sift_opt text := CASE WHEN current_setting('server_version_num')::int >= 180000 THEN ', SIFT' ELSE '' END;
BEGIN
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE wanted AS ' || p_sql INTO j;
    IF jsonb_path_exists(j, 'strict $.** ? (exists(@."Custom Plan Provider") || @."Index Name" == "facts_col")') THEN
        RAISE EXCEPTION 'reference accelerated for %', p_case;
    END IF;

    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON' || sift_opt || ') CREATE TEMP TABLE got AS ' || p_sql INTO j;
    SELECT count(*) INTO d FROM (
        (TABLE wanted EXCEPT ALL TABLE got)
        UNION ALL
        (TABLE got EXCEPT ALL TABLE wanted)
    ) x;

    p := j#>'{0,Plan}';
    SELECT count(*) INTO sn
    FROM jsonb_path_query(p, 'strict $.** ? (exists(@."Custom Plan Provider"))') q(v);
    SELECT count(*) INTO fs
    FROM jsonb_path_query(p, 'strict $.** ? (@."Relation Name" == "facts" && !exists(@."Custom Plan Provider"))') q(v);
    tchs := coalesce((p->>'Shared Hit Blocks')::int, 0) + coalesce((p->>'Shared Read Blocks')::int, 0) +
            coalesce((p->>'Local Hit Blocks')::int, 0) + coalesce((p->>'Local Read Blocks')::int, 0);

    INSERT INTO checks VALUES (p_ord, p_case, sn, fs, tchs, d);
    DROP TABLE wanted, got;
END $$;

CREATE FUNCTION query_outcome(p_sql text, p_enabled bool) RETURNS text
LANGUAGE plpgsql AS $$
DECLARE
    r text;
BEGIN
    PERFORM set_config('sift.enable_agg', p_enabled::text, true);
    PERFORM set_config('sift.enable_scan', p_enabled::text, true);
    PERFORM set_config('sift.enable_col_scan', p_enabled::text, true);
    EXECUTE format('SELECT coalesce(string_agg(x::text, ''|'' ORDER BY x::text), ''<empty>'') FROM (%s) x', p_sql) INTO r;
    RETURN 'OK:' || md5(r);
EXCEPTION WHEN OTHERS THEN
    RETURN 'ERR:' || SQLSTATE;
END $$;

CREATE TEMP TABLE case_sql (
    ord int PRIMARY KEY,
    case_name text NOT NULL,
    q text NOT NULL
);

INSERT INTO case_sql VALUES
(1, 'control_selfjoin_quiet', $q$
  WITH scoped_facts AS (
    SELECT f.fact_id, f.entity_id, f.origin, m.k AS code, m.v AS raw_val
    FROM facts f
    CROSS JOIN LATERAL jsonb_each_text(f.metrics) m(k, v)
    WHERE f.entity_id IN (SELECT entity_id FROM dim_group_members WHERE group_id = 10)
      AND f.event_date >= DATE '2025-01-01' AND f.event_date < DATE '2025-07-01'
  ),
  b1 AS (SELECT entity_id, origin, count(*) AS v1 FROM scoped_facts GROUP BY 1, 2),
  b2 AS (SELECT entity_id, origin, count(DISTINCT fact_id) AS v2 FROM scoped_facts GROUP BY 1, 2),
  b3 AS (SELECT entity_id, origin, count(DISTINCT code) AS v3 FROM scoped_facts GROUP BY 1, 2),
  b4 AS (SELECT entity_id, origin, count(*) FILTER (WHERE code = 'overall') AS v4 FROM scoped_facts GROUP BY 1, 2),
  b5 AS (SELECT entity_id, origin, count(*) FILTER (WHERE code = 'speed') AS v5 FROM scoped_facts GROUP BY 1, 2),
  blended AS (
    SELECT b1.entity_id, b1.origin, b1.v1, b2.v2, b3.v3, b4.v4, b5.v5
    FROM b1
    LEFT JOIN b2 USING (entity_id, origin)
    LEFT JOIN b3 USING (entity_id, origin)
    LEFT JOIN b4 USING (entity_id, origin)
    LEFT JOIN b5 USING (entity_id, origin)
  )
  SELECT w.entity_id, w.origin, w.v1,
         round(g.avg_v1::numeric, 6) AS grp_avg
  FROM blended w
  LEFT JOIN (SELECT origin, avg(v1) AS avg_v1 FROM blended WHERE v4 > 0 GROUP BY 1) g
    ON g.origin = w.origin
$q$),
(2, 'selfjoin_select_ratio', $q$
  WITH scoped_facts AS (
    SELECT f.fact_id, f.entity_id, f.origin, m.k AS code, m.v AS raw_val
    FROM facts f
    CROSS JOIN LATERAL jsonb_each_text(f.metrics) m(k, v)
    WHERE f.entity_id IN (SELECT entity_id FROM dim_group_members WHERE group_id = 10)
      AND f.event_date >= DATE '2025-01-01' AND f.event_date < DATE '2025-07-01'
  ),
  b1 AS (SELECT entity_id, origin, count(*) AS v1 FROM scoped_facts GROUP BY 1, 2),
  b2 AS (SELECT entity_id, origin, count(DISTINCT fact_id) AS v2 FROM scoped_facts GROUP BY 1, 2),
  b3 AS (SELECT entity_id, origin, count(DISTINCT code) AS v3 FROM scoped_facts GROUP BY 1, 2),
  b4 AS (SELECT entity_id, origin, count(*) FILTER (WHERE code = 'overall') AS v4 FROM scoped_facts GROUP BY 1, 2),
  b5 AS (SELECT entity_id, origin, count(*) FILTER (WHERE code = 'speed') AS v5 FROM scoped_facts GROUP BY 1, 2),
  blended AS (
    SELECT b1.entity_id, b1.origin, b1.v1, b2.v2, b3.v3, b4.v4, b5.v5
    FROM b1
    LEFT JOIN b2 USING (entity_id, origin)
    LEFT JOIN b3 USING (entity_id, origin)
    LEFT JOIN b4 USING (entity_id, origin)
    LEFT JOIN b5 USING (entity_id, origin)
  )
  SELECT w.entity_id, w.origin, w.v1,
         round(g.avg_v1::numeric, 6) AS grp_avg,
         round((w.v1 / NULLIF(g.avg_v1, 0))::numeric, 6) AS idx_ratio
  FROM blended w
  LEFT JOIN (SELECT origin, avg(v1) AS avg_v1 FROM blended WHERE v4 > 0 GROUP BY 1) g
    ON g.origin = w.origin
$q$),
(3, 'selfjoin_ratio_where', $q$
  WITH scoped_facts AS (
    SELECT f.fact_id, f.entity_id, f.origin, m.k AS code, m.v AS raw_val
    FROM facts f
    CROSS JOIN LATERAL jsonb_each_text(f.metrics) m(k, v)
    WHERE f.entity_id IN (SELECT entity_id FROM dim_group_members WHERE group_id = 10)
      AND f.event_date >= DATE '2025-01-01' AND f.event_date < DATE '2025-07-01'
  ),
  b1 AS (SELECT entity_id, origin, count(*) AS v1 FROM scoped_facts GROUP BY 1, 2),
  b2 AS (SELECT entity_id, origin, count(DISTINCT fact_id) AS v2 FROM scoped_facts GROUP BY 1, 2),
  b3 AS (SELECT entity_id, origin, count(DISTINCT code) AS v3 FROM scoped_facts GROUP BY 1, 2),
  b4 AS (SELECT entity_id, origin, count(*) FILTER (WHERE code = 'overall') AS v4 FROM scoped_facts GROUP BY 1, 2),
  b5 AS (SELECT entity_id, origin, count(*) FILTER (WHERE code = 'speed') AS v5 FROM scoped_facts GROUP BY 1, 2),
  blended AS (
    SELECT b1.entity_id, b1.origin, b1.v1, b2.v2, b3.v3, b4.v4, b5.v5
    FROM b1
    LEFT JOIN b2 USING (entity_id, origin)
    LEFT JOIN b3 USING (entity_id, origin)
    LEFT JOIN b4 USING (entity_id, origin)
    LEFT JOIN b5 USING (entity_id, origin)
  ),
  scored AS (
    SELECT w.entity_id, w.origin, w.v1,
           round(g.avg_v1::numeric, 6) AS grp_avg,
           round((w.v1 / NULLIF(g.avg_v1, 0))::numeric, 6) AS idx_ratio
    FROM blended w
    LEFT JOIN (SELECT origin, avg(v1) AS avg_v1 FROM blended WHERE v4 > 0 GROUP BY 1) g
      ON g.origin = w.origin
  )
  SELECT * FROM scored
  WHERE v1 / NULLIF(grp_avg, 0) >= 0.5
$q$),
(4, 'selfjoin_composite_cast_where', $q$
  WITH scoped_facts AS (
    SELECT f.fact_id, f.entity_id, f.origin, m.k AS code, m.v AS raw_val
    FROM facts f
    CROSS JOIN LATERAL jsonb_each_text(f.metrics) m(k, v)
    WHERE f.entity_id IN (SELECT entity_id FROM dim_group_members WHERE group_id = 10)
      AND f.event_date >= DATE '2025-01-01' AND f.event_date < DATE '2025-07-01'
  ),
  b1 AS (SELECT entity_id, origin, count(*) AS v1 FROM scoped_facts GROUP BY 1, 2),
  b2 AS (SELECT entity_id, origin, count(DISTINCT fact_id) AS v2 FROM scoped_facts GROUP BY 1, 2),
  b3 AS (SELECT entity_id, origin, count(DISTINCT code) AS v3 FROM scoped_facts GROUP BY 1, 2),
  b4 AS (SELECT entity_id, origin, count(*) FILTER (WHERE code = 'overall') AS v4 FROM scoped_facts GROUP BY 1, 2),
  b5 AS (SELECT entity_id, origin, count(*) FILTER (WHERE code = 'speed') AS v5 FROM scoped_facts GROUP BY 1, 2),
  blended AS (
    SELECT b1.entity_id, b1.origin, b1.v1::text AS val_txt, b1.v1, b2.v2, b3.v3, b4.v4, b5.v5
    FROM b1
    LEFT JOIN b2 USING (entity_id, origin)
    LEFT JOIN b3 USING (entity_id, origin)
    LEFT JOIN b4 USING (entity_id, origin)
    LEFT JOIN b5 USING (entity_id, origin)
  ),
  scored AS (
    SELECT w.entity_id, w.origin, w.v1,
           round(g.grp_val::numeric, 6) AS grp_val,
           round((CAST(w.val_txt AS float8) * 0.5 + coalesce(g.grp_val, 0) * 0.5)::numeric, 6) AS composite_idx
    FROM blended w
    LEFT JOIN (
      SELECT origin, v3, avg(CAST(val_txt AS float8)) AS grp_val
      FROM blended
      WHERE v4 > 0
      GROUP BY 1, 2
    ) g
      ON jsonb_build_array(g.origin, g.v3) = jsonb_build_array(w.origin, w.v3)
  )
  SELECT * FROM scored
  WHERE CAST(grp_val AS float8) >= 1.0
$q$),
(5, 'selfjoin_multicol_where', $q$
  WITH scoped_facts AS (
    SELECT f.fact_id, f.entity_id, f.origin, m.k AS code, m.v AS raw_val
    FROM facts f
    CROSS JOIN LATERAL jsonb_each_text(f.metrics) m(k, v)
    WHERE f.entity_id IN (SELECT entity_id FROM dim_group_members WHERE group_id = 10)
      AND f.event_date >= DATE '2025-01-01' AND f.event_date < DATE '2025-07-01'
  ),
  b1 AS (SELECT entity_id, origin, count(*) AS v1 FROM scoped_facts GROUP BY 1, 2),
  b2 AS (SELECT entity_id, origin, count(DISTINCT fact_id) AS v2 FROM scoped_facts GROUP BY 1, 2),
  b3 AS (SELECT entity_id, origin, count(DISTINCT code) AS v3 FROM scoped_facts GROUP BY 1, 2),
  b4 AS (SELECT entity_id, origin, count(*) FILTER (WHERE code = 'overall') AS v4 FROM scoped_facts GROUP BY 1, 2),
  b5 AS (SELECT entity_id, origin, count(*) FILTER (WHERE code = 'speed') AS v5 FROM scoped_facts GROUP BY 1, 2),
  blended AS (
    SELECT b1.entity_id, b1.origin, b1.v1, b2.v2, b3.v3, b4.v4, b5.v5
    FROM b1
    LEFT JOIN b2 USING (entity_id, origin)
    LEFT JOIN b3 USING (entity_id, origin)
    LEFT JOIN b4 USING (entity_id, origin)
    LEFT JOIN b5 USING (entity_id, origin)
  ),
  scored AS (
    SELECT w.entity_id, w.origin, w.v1,
           round(g.avg_v1::numeric, 6) AS grp_avg
    FROM blended w
    LEFT JOIN (SELECT origin, v3, avg(v1) AS avg_v1 FROM blended WHERE v4 > 0 GROUP BY 1, 2) g
      ON g.origin = w.origin AND g.v3 = w.v3
  )
  SELECT * FROM scored
  WHERE CAST(grp_avg::text AS float8) >= 1.0
$q$);

DO $$
DECLARE r record;
BEGIN
    FOR r IN SELECT ord, case_name, q FROM case_sql ORDER BY ord LOOP
        CALL probe_case(r.ord, r.case_name, r.q);
    END LOOP;
END $$;

SELECT c.case_name,
       c.sift_nodes >= 2 AS has_sift,
       c.pg_fact_scans,
       c.touches <= b.touches * 3 AS touches_ok,
       c.diff
FROM checks c
CROSS JOIN (SELECT touches FROM checks WHERE case_name = 'control_selfjoin_quiet') b
ORDER BY c.ord;

-- Error parity: when an upstream row causes jsonb_each_text() to raise,
-- Sift and native PostgreSQL must agree on all positive cases and on a
-- contradictory-WHERE negative case (where PostgreSQL skips the scan).
INSERT INTO facts VALUES (99999, 1, DATE '2025-03-01', 1, '123'::jsonb, 'bad');

SELECT case_name,
       query_outcome(q, false) = query_outcome(q, true) AS same_err,
       query_outcome(q, true) AS outcome
FROM case_sql
ORDER BY ord;

SELECT query_outcome(q, false) = query_outcome(q, true) AS same_dummy,
       query_outcome(q, true) AS outcome
FROM (VALUES ($q$
  WITH scoped_facts AS (
    SELECT f.fact_id, f.entity_id, f.origin, m.k AS code, m.v AS raw_val
    FROM facts f
    CROSS JOIN LATERAL jsonb_each_text(f.metrics) m(k, v)
    WHERE f.entity_id IN (SELECT entity_id FROM dim_group_members WHERE group_id = 10)
      AND f.event_date >= DATE '2025-01-01' AND f.event_date < DATE '2025-07-01'
  ),
  b1 AS (SELECT entity_id, origin, count(*) AS v1 FROM scoped_facts GROUP BY 1, 2),
  b2 AS (SELECT entity_id, origin, count(DISTINCT fact_id) AS v2 FROM scoped_facts GROUP BY 1, 2),
  blended AS (SELECT b1.entity_id, b1.origin, b1.v1, b2.v2 FROM b1 LEFT JOIN b2 USING (entity_id, origin))
  SELECT w.entity_id, w.v1 / NULLIF(g.avg_v1, 0)
  FROM blended w
  LEFT JOIN (SELECT origin, avg(v1) AS avg_v1 FROM blended GROUP BY 1) g ON g.origin = w.origin
  WHERE w.entity_id = 1 AND w.entity_id = 2
$q$)) t(q);

DELETE FROM facts WHERE fact_id = 99999;

DROP TABLE case_sql, checks;
DROP SCHEMA index_selfjoin_barrier CASCADE;

RESET search_path;
RESET maintenance_work_mem;
RESET work_mem;
RESET max_parallel_maintenance_workers;
RESET max_parallel_workers_per_gather;
RESET sift.async_maintenance;
RESET jit;
RESET client_min_messages;
