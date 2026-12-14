-- Wave 9 Track 1B (T1-10): Generalized calendar grain matching, origin-aligned
-- date_bin, aligned range filters, and timezone-invariant timestamptz grains.
SET client_min_messages = warning;
CREATE EXTENSION IF NOT EXISTS pg_sift;

CREATE TEMP TABLE t1b_cal (
    id       int4 NOT NULL,
    grp_id   int4 NOT NULL,
    ev_ts    timestamp NOT NULL,
    ev_tstz  timestamptz NOT NULL,
    ev_date  date NOT NULL,
    val      int4 NOT NULL
);

INSERT INTO t1b_cal
SELECT g,
       (g % 4) + 1,
       TIMESTAMP '2025-01-01 00:00:00' + ((g % 240) * INTERVAL '15 minutes'),
       TIMESTAMPTZ '2025-01-01 00:00:00+00' + ((g % 240) * INTERVAL '15 minutes'),
       DATE '2025-01-01' + (g % 365),
       (g * 7) % 100
FROM generate_series(1, 4096) g;

CREATE INDEX t1b_cal_col ON t1b_cal
    USING sift_col (grp_id, ev_ts, ev_tstz, ev_date, val);

-- Hourly timestamp preagg
CREATE INDEX t1b_cal_pa_hour ON t1b_cal
    USING sift_preagg (grp_id, date_trunc('hour', ev_ts)) INCLUDE (val)
    WITH (measures = 'count(*), sum(val)', granularity = 'granule', base = 't1b_cal_col');

-- Hourly UTC timestamptz preagg (3-arg immutable date_trunc)
CREATE INDEX t1b_cal_pa_tstz_hour ON t1b_cal
    USING sift_preagg (grp_id, date_trunc('hour', ev_tstz, 'Etc/UTC')) INCLUDE (val)
    WITH (measures = 'count(*), sum(val)', granularity = 'granule', base = 't1b_cal_col');

-- Quarterly date preagg
CREATE INDEX t1b_cal_pa_qtr ON t1b_cal
    USING sift_preagg (grp_id, date_trunc('quarter', ev_date::timestamp)) INCLUDE (val)
    WITH (measures = 'count(*), sum(val)', granularity = 'granule', base = 't1b_cal_col');

VACUUM ANALYZE t1b_cal;

CREATE OR REPLACE FUNCTION pg_temp.check_parity(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE d int;
BEGIN
    EXECUTE 'SET LOCAL sift.enable_agg = on';
    EXECUTE 'SET LOCAL enable_seqscan = off';
    EXECUTE 'CREATE TEMP TABLE _s ON COMMIT DROP AS ' || q;
    EXECUTE 'SET LOCAL sift.enable_agg = off';
    EXECUTE 'CREATE TEMP TABLE _p ON COMMIT DROP AS ' || q;
    SELECT count(*) INTO d FROM (
        (SELECT * FROM _s EXCEPT ALL SELECT * FROM _p)
        UNION ALL
        (SELECT * FROM _p EXCEPT ALL SELECT * FROM _s)
    ) x;
    RETURN CASE WHEN d = 0 THEN 'OK' ELSE 'DIFF(' || d || ')' END;
END $$;

CREATE OR REPLACE FUNCTION pg_temp.plan_json(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE j jsonb;
BEGIN
    EXECUTE 'SET LOCAL sift.enable_agg = on';
    EXECUTE 'SET LOCAL enable_seqscan = off';
    EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON) ' || q INTO j;
    RETURN j::text;
END $$;

-- 10a. Hourly preagg with aligned hour filter + rollup to daily
SELECT pg_temp.check_parity($$
    SELECT grp_id, date_trunc('day', ev_ts) AS d, count(*), sum(val)
    FROM t1b_cal
    WHERE ev_ts >= TIMESTAMP '2025-01-01 06:00:00' AND ev_ts < TIMESTAMP '2025-01-03 00:00:00'
    GROUP BY 1, 2 ORDER BY 1, 2
$$) AS hourly_to_daily_parity;

SELECT (p ~ '"Derived Index": "t1b_cal_pa_hour"') AS picks_pa_hour,
       (p ~ '"Answered From Stored Aggregates": [1-9]') AS uses_preagg_hourly
FROM (
    SELECT pg_temp.plan_json($$
        SELECT grp_id, date_trunc('day', ev_ts) AS d, count(*), sum(val)
        FROM t1b_cal
        WHERE ev_ts >= TIMESTAMP '2025-01-01 06:00:00' AND ev_ts < TIMESTAMP '2025-01-03 00:00:00'
        GROUP BY 1, 2
    $$) AS p
) q;

-- 10b. Origin-aligned date_bin('2 hours', ..., '2025-01-01 01:00:00') over hourly preagg
SELECT pg_temp.check_parity($$
    SELECT date_bin('2 hours', ev_ts, TIMESTAMP '2025-01-01 01:00:00') AS b, count(*), sum(val)
    FROM t1b_cal
    WHERE ev_ts >= TIMESTAMP '2025-01-01 02:00:00' AND ev_ts < TIMESTAMP '2025-01-02 10:00:00'
    GROUP BY 1 ORDER BY 1
$$) AS origin_aligned_bin_parity;

SELECT (p ~ '"Derived Index": "t1b_cal_pa_hour"') AS picks_pa_origin_bin,
       (p ~ '"Answered From Stored Aggregates": [1-9]') AS uses_preagg_origin_bin
FROM (
    SELECT pg_temp.plan_json($$
        SELECT date_bin('2 hours', ev_ts, TIMESTAMP '2025-01-01 01:00:00') AS b, count(*), sum(val)
        FROM t1b_cal
        WHERE ev_ts >= TIMESTAMP '2025-01-01 02:00:00' AND ev_ts < TIMESTAMP '2025-01-02 10:00:00'
        GROUP BY 1
    $$) AS p
) q;

-- 10c. Quarterly date preagg with aligned quarter range filter + rollup to year
SELECT pg_temp.check_parity($$
    SELECT grp_id, date_trunc('year', ev_date::timestamp) AS y, count(*), sum(val)
    FROM t1b_cal
    WHERE ev_date >= DATE '2025-04-01' AND ev_date <= DATE '2025-09-30'
    GROUP BY 1, 2 ORDER BY 1, 2
$$) AS quarterly_aligned_parity;

SELECT (p ~ '"Derived Index": "t1b_cal_pa_qtr"') AS picks_pa_qtr,
       (p ~ '"Answered From Stored Aggregates": [1-9]') AS uses_preagg_qtr
FROM (
    SELECT pg_temp.plan_json($$
        SELECT grp_id, date_trunc('year', ev_date::timestamp) AS y, count(*), sum(val)
        FROM t1b_cal
        WHERE ev_date >= DATE '2025-04-01' AND ev_date <= DATE '2025-09-30'
        GROUP BY 1, 2
    $$) AS p
) q;

-- 10d. Timestamptz UTC grain across non-UTC session timezones
SET TIME ZONE 'America/New_York';
SELECT pg_temp.check_parity($$
    SELECT date_trunc('hour', ev_tstz, 'Etc/UTC') AS h, count(*), sum(val)
    FROM t1b_cal
    WHERE ev_tstz >= TIMESTAMPTZ '2025-01-01 04:00:00+00' AND ev_tstz < TIMESTAMPTZ '2025-01-02 04:00:00+00'
    GROUP BY 1 ORDER BY 1
$$) AS tstz_ny_parity;

SELECT (p ~ '"Derived Index": "t1b_cal_pa_tstz_hour"') AS picks_pa_tstz_ny,
       (p ~ '"Answered From Stored Aggregates": [1-9]') AS uses_preagg_tstz_ny
FROM (
    SELECT pg_temp.plan_json($$
        SELECT date_trunc('hour', ev_tstz, 'Etc/UTC') AS h, count(*), sum(val)
        FROM t1b_cal
        WHERE ev_tstz >= TIMESTAMPTZ '2025-01-01 04:00:00+00' AND ev_tstz < TIMESTAMPTZ '2025-01-02 04:00:00+00'
        GROUP BY 1
    $$) AS p
) q;

SET TIME ZONE 'Asia/Tokyo';
SELECT pg_temp.check_parity($$
    SELECT date_trunc('day', ev_tstz AT TIME ZONE 'Etc/UTC') AS d, count(*), sum(val)
    FROM t1b_cal
    WHERE ev_tstz >= TIMESTAMPTZ '2025-01-01 00:00:00+00' AND ev_tstz < TIMESTAMPTZ '2025-01-03 00:00:00+00'
    GROUP BY 1 ORDER BY 1
$$) AS tstz_tokyo_parity;

RESET TIME ZONE;

DROP TABLE t1b_cal;
DROP EXTENSION pg_sift;
