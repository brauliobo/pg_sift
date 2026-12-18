-- Two-level mapped-list point planning: planner memory slope gates and date = D vs BETWEEN D AND D parity.
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET timezone = 'UTC';
SET sift.async_maintenance = off;
SET sift.enable_agg = on;

CREATE TEMP TABLE devices (id int PRIMARY KEY, rev text NOT NULL);
CREATE TEMP TABLE channels (
    id int PRIMARY KEY, rev text, wire text, pin text, band text, lane text,
    UNIQUE (rev, wire, pin)
);
CREATE TEMP TABLE permits (id int PRIMARY KEY);
CREATE TEMP TABLE frames (
    seq int PRIMARY KEY, device int NOT NULL, stamp date, bus int NOT NULL, payload jsonb NOT NULL
);

INSERT INTO devices SELECT i, 'r' || (i % 2) FROM generate_series(1, 128) i;
INSERT INTO channels VALUES
    (1, 'r0', 'w1', 'p1', 'b0', 'l1'),
    (2, 'r0', 'w2', 'p2', 'b0', 'l1'),
    (3, 'r0', 'w3', 'p3', NULL, 'l3'),
    (4, 'r1', 'w1', 'p1', 'b1', 'l1'),
    (5, 'r1', 'w2', 'p2', 'b1', 'l2'),
    (6, 'r1', 'w3', 'p3', 'b1', 'l2');
INSERT INTO permits VALUES (1), (2), (3), (4);
INSERT INTO frames
SELECT i, 1 + i / 2048,
       CASE WHEN i = 15 THEN NULL ELSE DATE '2011-12-20' + i % 32 END,
       1,
       '{"ticks":[{"w":"w1","p":"p1","amp":5},{"w":"w2","p":"p2","amp":6}]}'::jsonb
FROM generate_series(0, 4 * 2048 - 1) i;

VACUUM (FREEZE, ANALYZE) frames;
CREATE INDEX devices_log ON devices USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX channels_log ON channels USING sift_col (id) WITH (track_changes = 'id');
VACUUM (FREEZE, ANALYZE) devices, channels, permits;

CREATE FUNCTION pg_temp.rollup_sql(binding text, pred1 text, pred2 text)
RETURNS text LANGUAGE sql AS $$
SELECT format($q$
    WITH scope AS MATERIALIZED (SELECT id, rev FROM devices WHERE id = 1 AND id IN (SELECT id FROM permits)),
    events AS NOT MATERIALIZED (
        SELECT f.seq, f.device, f.payload, d.rev, 1 AS axis
        FROM frames f JOIN scope d ON d.id = f.device WHERE %s
        UNION ALL
        SELECT f.seq, f.device, f.payload, d.rev, 2 AS axis
        FROM frames f JOIN scope d ON d.id = f.device WHERE %s
    ), decoded AS %s (
        SELECT e.seq, e.device, e.axis, t.amp,
               CASE WHEN e.payload ? 'direct' THEN t.w ELSE c.band END AS band,
               CASE WHEN e.payload ? 'direct' THEN t.p ELSE c.lane END AS lane
        FROM events e
        CROSS JOIN LATERAL jsonb_to_recordset(e.payload -> 'ticks') t(w text, p text, amp float8)
        LEFT JOIN LATERAL (
            SELECT band, lane FROM channels w
            WHERE w.rev = e.rev AND w.wire = t.w AND w.pin = t.p
              AND w.band IS NOT NULL AND NOT (e.payload ? 'direct')
            LIMIT 1
        ) c ON true
    ), strata AS (
        SELECT seq, device, axis, band, lane, avg(amp) AS v, count(*) AS n
        FROM decoded WHERE band IS NOT NULL GROUP BY 1, 2, 3, 4, 5
        UNION ALL
        SELECT seq, device, axis, band, NULL::text, avg(amp), count(*)
        FROM decoded WHERE band IS NOT NULL GROUP BY 1, 2, 3, 4
        UNION ALL
        SELECT seq, device, axis, NULL::text, NULL::text, avg(amp), count(*)
        FROM decoded GROUP BY 1, 2, 3
    )
    SELECT axis, band, lane, round(avg(v)::numeric, 6) AS mean, sum(n) AS samples, count(*) AS frames
    FROM strata GROUP BY 1, 2, 3
$q$, pred1, pred2, binding)
$$;

CREATE FUNCTION pg_temp.parity_ok(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE diff bigint;
BEGIN
    SET LOCAL sift.enable_agg = on;
    EXECUTE 'CREATE TEMP TABLE r_on ON COMMIT DROP AS ' || q;
    SET LOCAL sift.enable_agg = off;
    EXECUTE 'CREATE TEMP TABLE r_off ON COMMIT DROP AS ' || q;
    SELECT count(*) INTO diff
    FROM ((TABLE r_on EXCEPT ALL TABLE r_off) UNION ALL (TABLE r_off EXCEPT ALL TABLE r_on)) d;
    DROP TABLE r_on, r_off;
    RETURN diff = 0;
END $$;

CREATE FUNCTION pg_temp.gran_counts(q text, OUT raw int, OUT stored int) LANGUAGE plpgsql AS $$
DECLARE plan jsonb; gran jsonb;
BEGIN
    EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON' ||
            CASE WHEN current_setting('server_version_num')::int >= 180000 THEN ', SIFT' ELSE '' END ||
            ') ' || q INTO plan;
    gran := jsonb_path_query_first(plan -> 0,
        'strict $.Plan.** ? (@."Custom Plan Provider"=="Sift Two-Level Aggregate")') #> '{Sift,Granules}';
    raw := (gran ->> 'Scanned')::int;
    stored := (gran ->> 'Answered From Stored Aggregates')::int;
END $$;

CREATE INDEX frames_col ON frames USING sift_col (seq, device, stamp, bus, payload)
WITH (key_order = 'device, stamp',
      paths = 'payload.direct astext, payload.ticks[]{w astext, p astext, amp float8}',
      preagg = 'off', track_changes = 'seq');

CREATE TEMP TABLE metrics (
    source text, extras int, width int, bind text, parity bool,
    planner_kib int, plan_touches int, raw int, stored int
);

CREATE FUNCTION pg_temp.sample(src text, extras int) RETURNS void LANGUAGE plpgsql AS $$
DECLARE
    q text; binding text; plan jsonb; gran jsonb; width int; trial int; p1 text; p2 text;
BEGIN
    IF src = 'equality' THEN
        p1 := 'f.stamp = DATE ''2012-01-05''';
        p2 := 'f.stamp = DATE ''2011-12-21''';
    ELSE
        p1 := 'f.stamp BETWEEN DATE ''2012-01-05'' AND DATE ''2012-01-05''';
        p2 := 'f.stamp BETWEEN DATE ''2011-12-21'' AND DATE ''2011-12-21''';
    END IF;
    FOREACH width IN ARRAY ARRAY[0, 48] LOOP
        FOREACH binding IN ARRAY ARRAY['NOT MATERIALIZED', 'MATERIALIZED'] LOOP
            q := pg_temp.rollup_sql(binding, p1, p2);
            IF width > 0 THEN
                q := replace(q, 'SELECT id, rev FROM devices', 'SELECT id, rev, ' ||
                    (SELECT string_agg(format('rev AS extra_%s', i), ',') FROM generate_series(1, width) i) ||
                    ' FROM devices');
            END IF;
            FOR trial IN 1..2 LOOP
                EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, BUFFERS, MEMORY, FORMAT JSON' ||
                        CASE WHEN current_setting('server_version_num')::int >= 180000 THEN ', SIFT' ELSE '' END ||
                        ') ' || q INTO plan;
            END LOOP;
            plan := plan -> 0;
            gran := jsonb_path_query_first(plan,
                'strict $.Plan.** ? (@."Custom Plan Provider"=="Sift Two-Level Aggregate")') #> '{Sift,Granules}';
            INSERT INTO metrics VALUES (
                src, extras, width, binding, pg_temp.parity_ok(q),
                (plan #>> '{Planning,Memory Used}')::int,
                (plan #>> '{Planning,Shared Hit Blocks}')::int + (plan #>> '{Planning,Shared Read Blocks}')::int +
                    (plan #>> '{Planning,Local Hit Blocks}')::int + (plan #>> '{Planning,Local Read Blocks}')::int,
                (gran ->> 'Scanned')::int, (gran ->> 'Answered From Stored Aggregates')::int
            );
        END LOOP;
    END LOOP;
END $$;

-- 1. Raw phase (no stored preagg yet): raw scan chosen, exact parity.
SELECT pg_temp.sample('raw', 0);

-- 2. Stored daily preagg: both BETWEEN D AND D and = D use stored preagg (0 raw / 3 stored).
CREATE INDEX frames_day ON frames USING sift_preagg (device, stamp)
WITH (base = 'frames_col', unnest = 'payload.ticks', dims = 'band, lane',
      measures = 'avg(amp), count(amp), per_fact', granularity = 'part', refresh = 'manual',
      list_lookup = 'device -> devices(id, rev) | channels(rev, wire=w, pin=p) -> (band, lane) where band IS NOT NULL bypass payload.direct');

SELECT pg_temp.sample('daily', 0);
SELECT pg_temp.sample('equality', 0);

-- 3. Add 8 ineligible partial summaries: planner memory and touches stay bounded.
SELECT format('CREATE INDEX aux_%s ON frames USING sift_preagg (bus) WITH (base = frames_col, measures = ''count(*)'', granularity = granule) WHERE device = %s', i, i)
FROM generate_series(2, 9) i \gexec
SELECT pg_temp.sample('daily', 8);

-- Gate 1: all 16 samples exact, bounded touches, raw/daily/equality stored coverage.
SELECT count(*) = 16 AS sample_count_ok,
       bool_and(parity) AS all_parity_ok,
       bool_and(plan_touches <= 64) AS touches_bounded,
       bool_and(CASE WHEN source = 'raw' THEN raw > 0 AND stored = 0 ELSE raw = 0 AND stored = 3 END) AS coverage_ok
FROM metrics;

-- Gate 2: planner memory and touch slope bounded across width=0->48 and extras=0->8 (both NOT MATERIALIZED and MATERIALIZED).
SELECT NOT EXISTS (
    SELECT FROM metrics a JOIN metrics b USING (source, bind)
    WHERE ((a.width = 0 AND b.width = 48 AND a.extras = b.extras)
        OR (a.extras = 0 AND b.extras = 8 AND a.width = b.width))
      AND (b.planner_kib > a.planner_kib + 512 OR b.plan_touches > a.plan_touches + 8)
) AS slope_gate_ok;

-- Gate 3: edge cases for date = D / BETWEEN UNION arms (adjacent, overlapping, duplicate, NULL arm, both NULL, non-DATE operand).
SELECT 'adjacent_eq' AS case_name,
       pg_temp.parity_ok(q) AS parity_ok,
       (g.raw = 0 AND g.stored = 3) AS stored_ok
FROM (SELECT pg_temp.rollup_sql('NOT MATERIALIZED', 'f.stamp = DATE ''2012-01-05''', 'f.stamp = DATE ''2012-01-06''') AS q) s,
     LATERAL pg_temp.gran_counts(s.q) g
UNION ALL
SELECT 'overlapping_between',
       pg_temp.parity_ok(q),
       true
FROM (SELECT pg_temp.rollup_sql('NOT MATERIALIZED', 'f.stamp BETWEEN DATE ''2012-01-04'' AND DATE ''2012-01-05''', 'f.stamp BETWEEN DATE ''2012-01-05'' AND DATE ''2012-01-06''') AS q) s
UNION ALL
SELECT 'duplicate_date',
       pg_temp.parity_ok(q),
       true
FROM (SELECT pg_temp.rollup_sql('NOT MATERIALIZED', 'f.stamp = DATE ''2012-01-05''', 'f.stamp = DATE ''2012-01-05''') AS q) s
UNION ALL
SELECT 'one_null_arm',
       pg_temp.parity_ok(q),
       true
FROM (SELECT pg_temp.rollup_sql('NOT MATERIALIZED', 'f.stamp = DATE ''2012-01-05''', 'f.stamp = NULL::date') AS q) s
UNION ALL
SELECT 'both_null_arms',
       pg_temp.parity_ok(q),
       true
FROM (SELECT pg_temp.rollup_sql('NOT MATERIALIZED', 'f.stamp = NULL::date', 'f.stamp = NULL::date') AS q) s
UNION ALL
SELECT 'timestamp_operand',
       pg_temp.parity_ok(q),
       true
FROM (SELECT pg_temp.rollup_sql('NOT MATERIALIZED', 'f.stamp = TIMESTAMP ''2012-01-05 00:00:00''', 'f.stamp = TIMESTAMP ''2011-12-21 00:00:00''') AS q) s;

-- Gate 4: prepared parameters (distinct dates, duplicate dates, NULL param) under custom and generic plans.
PREPARE eq_param_q (date, date) AS
WITH scope AS MATERIALIZED (SELECT id, rev FROM devices WHERE id = 1 AND id IN (SELECT id FROM permits)),
events AS NOT MATERIALIZED (
    SELECT f.seq, f.device, f.payload, d.rev, 1 AS axis
    FROM frames f JOIN scope d ON d.id = f.device WHERE f.stamp = $1
    UNION ALL
    SELECT f.seq, f.device, f.payload, d.rev, 2 AS axis
    FROM frames f JOIN scope d ON d.id = f.device WHERE f.stamp = $2
), decoded AS NOT MATERIALIZED (
    SELECT e.seq, e.device, e.axis, t.amp,
           CASE WHEN e.payload ? 'direct' THEN t.w ELSE c.band END AS band,
           CASE WHEN e.payload ? 'direct' THEN t.p ELSE c.lane END AS lane
    FROM events e
    CROSS JOIN LATERAL jsonb_to_recordset(e.payload -> 'ticks') t(w text, p text, amp float8)
    LEFT JOIN LATERAL (
        SELECT band, lane FROM channels w
        WHERE w.rev = e.rev AND w.wire = t.w AND w.pin = t.p
          AND w.band IS NOT NULL AND NOT (e.payload ? 'direct')
        LIMIT 1
    ) c ON true
), strata AS (
    SELECT seq, device, axis, band, lane, avg(amp) AS v, count(*) AS n
    FROM decoded WHERE band IS NOT NULL GROUP BY 1, 2, 3, 4, 5
    UNION ALL
    SELECT seq, device, axis, band, NULL::text, avg(amp), count(*)
    FROM decoded WHERE band IS NOT NULL GROUP BY 1, 2, 3, 4
    UNION ALL
    SELECT seq, device, axis, NULL::text, NULL::text, avg(amp), count(*)
    FROM decoded GROUP BY 1, 2, 3
)
SELECT axis, band, lane, round(avg(v)::numeric, 6) AS mean, sum(n) AS samples, count(*) AS frames
FROM strata GROUP BY 1, 2, 3 ORDER BY 1, 2 NULLS LAST, 3 NULLS LAST;

CREATE FUNCTION pg_temp.exec_param_parity(d1 date, d2 date, mode text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE diff bigint;
BEGIN
    PERFORM set_config('plan_cache_mode', mode, true);
    SET LOCAL sift.enable_agg = on;
    EXECUTE format('CREATE TEMP TABLE p_on ON COMMIT DROP AS EXECUTE eq_param_q(%L::date, %L::date)', d1, d2);
    SET LOCAL sift.enable_agg = off;
    EXECUTE format('CREATE TEMP TABLE p_off ON COMMIT DROP AS EXECUTE eq_param_q(%L::date, %L::date)', d1, d2);
    SELECT count(*) INTO diff
    FROM ((TABLE p_on EXCEPT ALL TABLE p_off) UNION ALL (TABLE p_off EXCEPT ALL TABLE p_on)) d;
    DROP TABLE p_on, p_off;
    RETURN diff = 0;
END $$;

SELECT pg_temp.exec_param_parity(DATE '2012-01-05', DATE '2011-12-21', 'force_custom_plan') AS custom_distinct_ok,
       pg_temp.exec_param_parity(DATE '2012-01-05', DATE '2012-01-05', 'force_custom_plan') AS custom_dup_ok,
       pg_temp.exec_param_parity(DATE '2012-01-05', NULL, 'force_custom_plan') AS custom_null_ok,
       pg_temp.exec_param_parity(DATE '2012-01-05', DATE '2011-12-21', 'force_generic_plan') AS generic_distinct_ok,
       pg_temp.exec_param_parity(DATE '2012-01-05', DATE '2012-01-05', 'force_generic_plan') AS generic_dup_ok,
       pg_temp.exec_param_parity(DATE '2012-01-05', NULL, 'force_generic_plan') AS generic_null_ok;

DEALLOCATE eq_param_q;

-- Gate 5: dirty fact and dirty lookup controls maintain exact parity.
INSERT INTO frames VALUES (999999, 1, DATE '2012-01-05', 1, '{"ticks":[{"w":"w1","p":"p1","amp":11}]}'::jsonb);
SELECT pg_temp.parity_ok(pg_temp.rollup_sql('NOT MATERIALIZED', 'f.stamp = DATE ''2012-01-05''', 'f.stamp = DATE ''2011-12-21''')) AS dirty_fact_eq_ok,
       pg_temp.parity_ok(pg_temp.rollup_sql('MATERIALIZED', 'f.stamp = DATE ''2012-01-05''', 'f.stamp = DATE ''2011-12-21''')) AS dirty_fact_mat_ok;

UPDATE channels SET band = 'b9' WHERE id = 4;
SELECT pg_temp.parity_ok(pg_temp.rollup_sql('NOT MATERIALIZED', 'f.stamp = DATE ''2012-01-05''', 'f.stamp = DATE ''2011-12-21''')) AS dirty_lookup_eq_ok,
       pg_temp.parity_ok(pg_temp.rollup_sql('MATERIALIZED', 'f.stamp = DATE ''2012-01-05''', 'f.stamp = DATE ''2011-12-21''')) AS dirty_lookup_mat_ok;
