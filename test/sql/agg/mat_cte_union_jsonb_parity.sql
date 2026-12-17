-- Wave 9 Track 2A: T2-3 (MATERIALIZED CTE per-expression/per-reader evaluation coverage + raise-edge parity),
-- T2-4 (UNION ALL collapse for int/date/timestamp ranges, params, and discrete equalities),
-- T2-5 (guarded JSONB casts under CASE and COALESCE with invalid-cast rows).
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET seq_page_cost = 1000;
SET random_page_cost = 1000;

CREATE TABLE w9_events (
    id       int4 PRIMARY KEY,
    grp_id   int4 NOT NULL,
    cat_code text NOT NULL,
    ev_date  date NOT NULL,
    ev_ts    timestamp NOT NULL,
    val_num  int4 NOT NULL,
    denom    int4 NOT NULL,
    payload  jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO w9_events
SELECT g,
       (g % 6) + 1,
       'c' || (g % 4),
       DATE '2025-01-01' + (g % 90),
       TIMESTAMP '2025-01-01 00:00:00' + ((g % 90) * INTERVAL '1 day') + ((g % 24) * INTERVAL '1 hour'),
       (g % 20) + 1,
       (g % 7) + 1,
       CASE
           WHEN g = 50 THEN jsonb_build_object('a', 'bad_num', 'b', 7.5)
           WHEN g = 60 THEN jsonb_build_object('a', 'bad_num', 'b', 'also_bad')
           WHEN g = 70 THEN jsonb_build_object('a', 12.5, 'b', 'bad_num')
           ELSE jsonb_build_object('a', (g % 10) + 1.5, 'b', ((g * 3) % 10) + 0.5)
       END
FROM generate_series(1, 1200) g;

CREATE INDEX w9_events_col ON w9_events USING sift_col (id, grp_id, cat_code, ev_date, ev_ts, val_num, denom, payload)
    WITH (paths = 'payload.a text, payload.b text');
CREATE TABLE w9_events_f8 (LIKE w9_events INCLUDING ALL) WITH (autovacuum_enabled = false);
INSERT INTO w9_events_f8 SELECT * FROM w9_events;
CREATE INDEX w9_events_f8_col ON w9_events_f8 USING sift_col (id, grp_id, payload)
    WITH (paths = 'payload.a float8, payload.b float8');
VACUUM ANALYZE w9_events, w9_events_f8;

CREATE FUNCTION w9_plan(sql text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE j json;
BEGIN
    EXECUTE 'EXPLAIN (FORMAT JSON) ' || sql INTO j;
    RETURN j::text;
END $$;

CREATE FUNCTION w9_parity(sql text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE n_a int; n_b int;
BEGIN
    SET LOCAL sift.enable_agg = on;
    EXECUTE 'CREATE TEMP TABLE _w9_on ON COMMIT DROP AS ' || sql;
    SET LOCAL sift.enable_agg = off;
    EXECUTE 'CREATE TEMP TABLE _w9_off ON COMMIT DROP AS ' || sql;
    SELECT count(*) INTO n_a FROM (SELECT * FROM _w9_on EXCEPT ALL SELECT * FROM _w9_off) d;
    SELECT count(*) INTO n_b FROM (SELECT * FROM _w9_off EXCEPT ALL SELECT * FROM _w9_on) d;
    DROP TABLE _w9_on, _w9_off;
    IF n_a <> 0 OR n_b <> 0 THEN
        RAISE EXCEPTION 'parity mismatch: on-off=% off-on=%', n_a, n_b;
    END IF;
    RETURN 'OK';
END $$;

CREATE FUNCTION w9_err(sql text, enable_agg bool) RETURNS text LANGUAGE plpgsql AS $$
DECLARE r text;
BEGIN
    PERFORM set_config('sift.enable_agg', CASE WHEN enable_agg THEN 'on' ELSE 'off' END, true);
    EXECUTE sql INTO r;
    RETURN 'OK:' || COALESCE(r, 'null');
EXCEPTION WHEN OTHERS THEN
    RETURN 'ERR:' || SQLSTATE;
END $$;

-- T2-3: Multi-ref MATERIALIZED CTE with raising column evaluated via non-bare expressions
SELECT (p ~ 'Sift.*Aggregate') AS pushed, NOT (p ~ 'CTE Scan') AS inlined, w9_parity(q) AS parity
FROM (VALUES ($$
    WITH base AS MATERIALIZED (
        SELECT grp_id, val_num, 100 / denom AS ratio
        FROM w9_events
    )
    SELECT 1 AS arm, grp_id, sum(COALESCE(ratio, 0)) AS s FROM base GROUP BY 2
    UNION ALL
    SELECT 2 AS arm, grp_id, max(ratio::int8) AS s FROM base GROUP BY 2
    ORDER BY 1, 2
$$)) AS t(q), LATERAL (SELECT w9_plan(q) AS p) pl;

-- T2-3b: Raise-edge parity: MATERIALIZED CTE with raising column NOT evaluated by any reader must still raise
SELECT w9_err(q, true) = w9_err(q, false) AS raise_parity, w9_err(q, true) AS err_code
FROM (VALUES ($$
    WITH base AS MATERIALIZED (
        SELECT grp_id, 100 / (id % 5) AS ratio
        FROM w9_events
    ),
    r1 AS (SELECT grp_id, count(*) AS c1 FROM base GROUP BY 1),
    r2 AS (SELECT grp_id, count(*) AS c2 FROM base GROUP BY 1)
    SELECT sum(r1.c1 + r2.c2)::text FROM r1 JOIN r2 ON r2.grp_id = r1.grp_id
$$)) AS t(q);

-- T2-4a: UNION ALL collapse — int4 ranges
SELECT (p ~ 'Sift.*Aggregate') AS pushed, NOT (p ~ '"Node Type": "Append"') AS collapsed, w9_parity(q) AS parity
FROM (VALUES ($$
    WITH u AS (
        SELECT 'lo'::text AS band, cat_code, val_num FROM w9_events WHERE grp_id >= 1 AND grp_id <= 2
        UNION ALL
        SELECT 'mid'::text AS band, cat_code, val_num FROM w9_events WHERE grp_id >= 3 AND grp_id <= 4
        UNION ALL
        SELECT 'hi'::text AS band, cat_code, val_num FROM w9_events WHERE grp_id >= 5 AND grp_id <= 6
    )
    SELECT band, cat_code, count(*) AS cnt, sum(val_num) AS total
    FROM u
    GROUP BY 1, 2
    ORDER BY 1, 2
$$)) AS t(q), LATERAL (SELECT w9_plan(q) AS p) pl;

-- T2-4b: UNION ALL collapse — date ranges
SELECT (p ~ 'Sift.*Aggregate') AS pushed, NOT (p ~ '"Node Type": "Append"') AS collapsed, w9_parity(q) AS parity
FROM (VALUES ($$
    WITH u AS (
        SELECT 'jan'::text AS m, grp_id, val_num FROM w9_events WHERE ev_date >= DATE '2025-01-01' AND ev_date < DATE '2025-02-01'
        UNION ALL
        SELECT 'feb'::text AS m, grp_id, val_num FROM w9_events WHERE ev_date >= DATE '2025-02-01' AND ev_date < DATE '2025-03-01'
    )
    SELECT m, grp_id, count(*) AS cnt, sum(val_num) AS total
    FROM u
    GROUP BY 1, 2
    ORDER BY 1, 2
$$)) AS t(q), LATERAL (SELECT w9_plan(q) AS p) pl;

-- T2-4c: UNION ALL collapse — timestamp ranges
SELECT (p ~ 'Sift.*Aggregate') AS pushed, NOT (p ~ '"Node Type": "Append"') AS collapsed, w9_parity(q) AS parity
FROM (VALUES ($$
    WITH u AS (
        SELECT 'p1'::text AS p, grp_id, val_num FROM w9_events WHERE ev_ts >= TIMESTAMP '2025-01-01 00:00:00' AND ev_ts < TIMESTAMP '2025-02-01 00:00:00'
        UNION ALL
        SELECT 'p2'::text AS p, grp_id, val_num FROM w9_events WHERE ev_ts >= TIMESTAMP '2025-02-01 00:00:00' AND ev_ts < TIMESTAMP '2025-03-01 00:00:00'
    )
    SELECT p, grp_id, count(*) AS cnt, sum(val_num) AS total
    FROM u
    GROUP BY 1, 2
    ORDER BY 1, 2
$$)) AS t(q), LATERAL (SELECT w9_plan(q) AS p) pl;

-- T2-4d: UNION ALL collapse — discrete equalities
SELECT (p ~ 'Sift.*Aggregate') AS pushed, NOT (p ~ '"Node Type": "Append"') AS collapsed, w9_parity(q) AS parity
FROM (VALUES ($$
    WITH u AS (
        SELECT 'x'::text AS tag, grp_id, val_num FROM w9_events WHERE cat_code = 'c0'
        UNION ALL
        SELECT 'y'::text AS tag, grp_id, val_num FROM w9_events WHERE cat_code = 'c1'
        UNION ALL
        SELECT 'z'::text AS tag, grp_id, val_num FROM w9_events WHERE cat_code = 'c2'
    )
    SELECT tag, grp_id, count(*) AS cnt, sum(val_num) AS total
    FROM u
    GROUP BY 1, 2
    ORDER BY 1, 2
$$)) AS t(q), LATERAL (SELECT w9_plan(q) AS p) pl;

-- T2-4e: UNION ALL collapse — parameterized ranges (normal + reversed/NULL params must not raise)
SET plan_cache_mode = force_generic_plan;
PREPARE w9_param_u (int4, int4, int4, int4) AS
WITH u AS (
    SELECT 'a'::text AS tag, cat_code, val_num FROM w9_events WHERE grp_id >= $1 AND grp_id <= $2
    UNION ALL
    SELECT 'b'::text AS tag, cat_code, val_num FROM w9_events WHERE grp_id >= $3 AND grp_id <= $4
)
SELECT tag, cat_code, count(*) AS cnt, sum(val_num) AS total
FROM u
GROUP BY 1, 2
ORDER BY 1, 2;

SELECT (p ~ 'Sift.*Aggregate') AS pushed, NOT (p ~ '"Node Type": "Append"') AS collapsed
FROM (SELECT w9_plan('EXECUTE w9_param_u(1, 2, 4, 5)') AS p) pl;

CREATE TEMP TABLE _p_on AS EXECUTE w9_param_u(1, 2, 4, 5);
SET sift.enable_agg = off;
CREATE TEMP TABLE _p_off AS EXECUTE w9_param_u(1, 2, 4, 5);
RESET sift.enable_agg;
SELECT (SELECT count(*) FROM (SELECT * FROM _p_on EXCEPT ALL SELECT * FROM _p_off) d) = 0
   AND (SELECT count(*) FROM (SELECT * FROM _p_off EXCEPT ALL SELECT * FROM _p_on) d) = 0 AS param_parity;
DROP TABLE _p_on, _p_off;

-- Reversed and NULL bounds must return 0 rows cleanly without raising range-bound errors
SELECT count(*) AS reversed_or_null_cnt FROM (
    SELECT 1 FROM (VALUES (1)) v WHERE EXISTS (
        SELECT 1 FROM (
            SELECT 1 FROM w9_events WHERE grp_id >= 5 AND grp_id <= 2
            UNION ALL
            SELECT 1 FROM w9_events WHERE grp_id >= 6 AND grp_id <= 1
        ) z
    )
) q;
EXECUTE w9_param_u(5, 2, NULL, 4);
DEALLOCATE w9_param_u;
RESET plan_cache_mode;

-- T2-5: Guarded JSONB casts under multi-branch CASE and COALESCE with invalid-cast rows
SELECT (w9_plan(q) ~ 'Sift.*Aggregate') AS pushed, w9_parity(q) AS parity
FROM (VALUES ($$
    SELECT grp_id,
           sum(CASE
                   WHEN jsonb_typeof(payload -> 'a') = 'number' THEN (payload ->> 'a')::float8
                   WHEN jsonb_typeof(payload -> 'b') = 'number' THEN (payload ->> 'b')::float8
                   ELSE 0.0
               END) AS s_case,
           sum(COALESCE(
                   CASE WHEN jsonb_typeof(payload -> 'a') = 'number' THEN (payload ->> 'a')::float8 END,
                   CASE WHEN jsonb_typeof(payload -> 'b') = 'number' THEN (payload ->> 'b')::float8 END,
                   0.0
               )) AS s_coal
    FROM w9_events
    GROUP BY 1
    ORDER BY 1
$$)) AS t(q);

-- T2-5b: Unconditional COALESCE first arg pushes down on clean rows and matches PG error on dirty rows
SELECT (w9_plan(q) ~ 'Sift.*Aggregate') AS pushed, w9_parity(q) AS parity
FROM (VALUES ($$
    SELECT grp_id, sum(COALESCE((payload ->> 'a')::float8, 0.0)) AS s
    FROM w9_events_f8
    WHERE id > 100
    GROUP BY 1
    ORDER BY 1
$$)) AS t(q);

SELECT w9_err(q, true) = w9_err(q, false) AS dirty_err_parity, w9_err(q, true) AS err_code
FROM (VALUES ($$
    SELECT sum(COALESCE((payload ->> 'a')::float8, 0.0))::text
    FROM w9_events_f8
    WHERE id = 50
$$)) AS t(q);

DROP FUNCTION w9_err(text, bool);
DROP FUNCTION w9_parity(text);
DROP FUNCTION w9_plan(text);
DROP TABLE w9_events_f8, w9_events;
