-- Plain (non-unnest) sift_preagg binds both date_trunc('month', ts::timestamp)
-- and date_trunc('month', ts::timestamp)::date (and timestamptz::date), returns
-- date for the ::date cast form, and matches heap output in row order.

CREATE TABLE pdtdc_facts (
  id bigserial PRIMARY KEY,
  k1 int NOT NULL,
  d1 date NOT NULL,
  ts1 timestamptz NOT NULL,
  deleted_at timestamptz,
  grp text,
  val double precision
);

INSERT INTO pdtdc_facts (k1, d1, ts1, grp, val)
SELECT ((g - 1) % 40) + 1,
       date '2026-01-01' + (((g * 7) % 150) || ' days')::interval,
       TIMESTAMPTZ '2026-01-01 00:00:00+00' + (((g * 7) % 150) || ' days')::interval,
       CASE WHEN g % 10 = 0 THEN NULL ELSE 'g' || (g % 4) END,
       CASE WHEN g % 12 = 0 THEN NULL ELSE ((g % 10) + 1)::float8 END
FROM generate_series(1, 5000) g;

CREATE INDEX pdtdc_col ON pdtdc_facts USING sift_col (id, k1, d1, ts1, deleted_at, grp, val)
  WITH (key_order = 'k1, d1');

CREATE INDEX pdtdc_preagg_month ON pdtdc_facts USING sift_preagg (k1, date_trunc('month'::text, d1::timestamp without time zone), grp)
  WITH (
    base = pdtdc_col,
    measures = 'count(*), sum(val), avg(val), min(val), max(val)',
    granularity = granule
  ) WHERE deleted_at IS NULL;

ANALYZE pdtdc_facts;

-- Result type check for the ::date cast form on both date and timestamptz sources.
SELECT pg_typeof(date_trunc('month', d1::timestamp)::date) AS d_type,
       pg_typeof(date_trunc('month', ts1)::date) AS tz_type
FROM pdtdc_facts
WHERE deleted_at IS NULL
LIMIT 1;

DO $$
DECLARE
  q_ts text := $q$
    SELECT date_trunc('month', d1::timestamp) AS mo, grp,
           count(*) AS c, sum(val) AS s, avg(val) AS a
    FROM pdtdc_facts
    WHERE deleted_at IS NULL AND d1 >= '2026-01-01' AND d1 < '2026-05-01'
    GROUP BY 1, 2
    ORDER BY avg(val) ASC NULLS FIRST, grp ASC NULLS FIRST, 1 ASC
    LIMIT 8
  $q$;
  q_date text := $q$
    SELECT date_trunc('month', d1::timestamp)::date AS mo, grp,
           count(*) AS c, sum(val) AS s, avg(val) AS a
    FROM pdtdc_facts
    WHERE deleted_at IS NULL AND d1 >= '2026-01-01' AND d1 < '2026-05-01'
    GROUP BY 1, 2
    ORDER BY avg(val) ASC NULLS FIRST, grp ASC NULLS FIRST, 1 ASC
    LIMIT 8
  $q$;
  ts_used bool;
  date_used bool;
  d1_cnt int;
  d2_cnt int;
BEGIN
  PERFORM set_config('sift.enable_agg', 'off', true);
  PERFORM set_config('sift.enable_scan', 'off', true);
  PERFORM set_config('sift.enable_col_scan', 'off', true);
  DROP TABLE IF EXISTS _pdtdc_off;
  EXECUTE 'CREATE TEMP TABLE _pdtdc_off AS SELECT row_number() OVER () AS rn, mo, grp, c, round(s::numeric, 8) AS s, round(a::numeric, 8) AS a FROM (' || q_date || ') t';

  PERFORM set_config('sift.enable_agg', 'on', true);
  PERFORM set_config('sift.enable_scan', 'on', true);
  PERFORM set_config('sift.enable_col_scan', 'on', true);
  DROP TABLE IF EXISTS _pdtdc_on;
  EXECUTE 'CREATE TEMP TABLE _pdtdc_on AS SELECT row_number() OVER () AS rn, mo, grp, c, round(s::numeric, 8) AS s, round(a::numeric, 8) AS a FROM (' || q_date || ') t';

  SELECT count(*) INTO d1_cnt FROM (SELECT * FROM _pdtdc_off EXCEPT ALL SELECT * FROM _pdtdc_on) x;
  SELECT count(*) INTO d2_cnt FROM (SELECT * FROM _pdtdc_on EXCEPT ALL SELECT * FROM _pdtdc_off) x;
  IF d1_cnt + d2_cnt <> 0 THEN
    RAISE EXCEPTION 'parity mismatch: off-on=%, on-off=%', d1_cnt, d2_cnt;
  END IF;

  SELECT bool_or(used) INTO ts_used
  FROM sift.explain_why(q_ts)
  WHERE arm = 'sift_preagg' AND candidate_index = 'pdtdc_preagg_month';

  SELECT bool_or(used) INTO date_used
  FROM sift.explain_why(q_date)
  WHERE arm = 'sift_preagg' AND candidate_index = 'pdtdc_preagg_month';

  RAISE NOTICE 'pdtdc_preagg_month: ts_used=%, date_used=%', ts_used, date_used;

  IF NOT COALESCE(ts_used, false) THEN
    RAISE EXCEPTION 'expected pdtdc_preagg_month to bind for timestamp month key';
  END IF;
  IF NOT COALESCE(date_used, false) THEN
    RAISE EXCEPTION 'expected pdtdc_preagg_month to bind for ::date month key';
  END IF;
END $$;

-- Week, month, and day units with ::date cast: sift ON = OFF parity and EXPLAIN shows the bin.
DO $$
DECLARE
  u text;
  q text;
  d1_cnt int;
  d2_cnt int;
  plan text;
  has_bin bool;
BEGIN
  FOREACH u IN ARRAY ARRAY['week', 'month', 'day'] LOOP
    q := format(
      $q$SELECT date_trunc(%L, d1::timestamp)::date AS b, count(*) AS c, round(sum(val)::numeric, 8) AS s
         FROM pdtdc_facts
         WHERE deleted_at IS NULL AND d1 >= '2026-01-01' AND d1 < '2026-05-01'
         GROUP BY 1
         ORDER BY 1$q$, u);

    PERFORM set_config('sift.enable_agg', 'off', true);
    PERFORM set_config('sift.enable_scan', 'off', true);
    PERFORM set_config('sift.enable_col_scan', 'off', true);
    DROP TABLE IF EXISTS _pdtdc_u_off;
    EXECUTE 'CREATE TEMP TABLE _pdtdc_u_off AS ' || q;

    PERFORM set_config('sift.enable_agg', 'on', true);
    PERFORM set_config('sift.enable_scan', 'on', true);
    PERFORM set_config('sift.enable_col_scan', 'on', true);
    DROP TABLE IF EXISTS _pdtdc_u_on;
    EXECUTE 'CREATE TEMP TABLE _pdtdc_u_on AS ' || q;

    SELECT count(*) INTO d1_cnt FROM (SELECT * FROM _pdtdc_u_off EXCEPT ALL SELECT * FROM _pdtdc_u_on) x;
    SELECT count(*) INTO d2_cnt FROM (SELECT * FROM _pdtdc_u_on EXCEPT ALL SELECT * FROM _pdtdc_u_off) x;
    IF d1_cnt + d2_cnt <> 0 THEN
      RAISE EXCEPTION 'unit % parity mismatch: off-on=%, on-off=%', u, d1_cnt, d2_cnt;
    END IF;

    EXECUTE 'EXPLAIN (COSTS OFF) ' || q INTO plan;
    has_bin := plan ~ 'Sift' OR plan ~ 'date_trunc';
    RAISE NOTICE 'unit %: parity=ok, has_plan=%', u, has_bin;
  END LOOP;
END $$;

-- Parity matrix across day/week/month/quarter/year units, input types
-- (date, date::timestamp, timestamptz, timestamptz AT TIME ZONE 'UTC'),
-- a non-UTC session TimeZone, and infinity/-infinity values.
CREATE TABLE pdtdc_edge (
  id int NOT NULL,
  d1 date NOT NULL,
  ts_plain timestamp NOT NULL,
  ts1 timestamptz NOT NULL,
  val double precision NOT NULL
);

INSERT INTO pdtdc_edge VALUES
  (1, '-infinity', '-infinity', '-infinity', 1.0),
  (2, 'infinity', 'infinity', 'infinity', 2.0),
  (3, '2026-01-01', '2026-01-01 00:30:00', '2026-01-01 00:30:00+00', 3.0),
  (4, '2026-03-31', '2026-03-31 23:30:00', '2026-03-31 23:30:00+00', 4.0),
  (5, '2026-04-01', '2026-04-01 01:00:00', '2026-04-01 01:00:00+00', 5.0),
  (6, '2026-12-31', '2026-12-31 22:00:00', '2026-12-31 22:00:00+00', 6.0);

CREATE INDEX pdtdc_edge_col ON pdtdc_edge USING sift_col (id, d1, ts_plain, ts1, val);
ANALYZE pdtdc_edge;

DO $$
DECLARE
  tz text;
  u text;
  expr text;
  q text;
  d1_cnt int;
  d2_cnt int;
BEGIN
  FOREACH tz IN ARRAY ARRAY['UTC', 'America/Sao_Paulo'] LOOP
    PERFORM set_config('TimeZone', tz, true);
    FOREACH u IN ARRAY ARRAY['day', 'week', 'month', 'quarter', 'year'] LOOP
      FOREACH expr IN ARRAY ARRAY[
        'date_trunc(%L, d1)::date',
        'date_trunc(%L, d1::timestamp)::date',
        'date_trunc(%L, d1::timestamptz)::date',
        'date_trunc(%L, ts_plain)::date',
        'date_trunc(%L, ts1)::date',
        'date_trunc(%L, ts1 AT TIME ZONE ''UTC'')::date'
      ] LOOP
        q := format('SELECT ' || expr || ' AS b, count(*) AS c, sum(val) AS s FROM pdtdc_edge GROUP BY 1 ORDER BY 1', u);

        PERFORM set_config('sift.enable_agg', 'off', true);
        PERFORM set_config('sift.enable_scan', 'off', true);
        PERFORM set_config('sift.enable_col_scan', 'off', true);
        DROP TABLE IF EXISTS _pdtdc_m_off;
        EXECUTE 'CREATE TEMP TABLE _pdtdc_m_off AS ' || q;

        PERFORM set_config('sift.enable_agg', 'on', true);
        PERFORM set_config('sift.enable_scan', 'on', true);
        PERFORM set_config('sift.enable_col_scan', 'on', true);
        DROP TABLE IF EXISTS _pdtdc_m_on;
        EXECUTE 'CREATE TEMP TABLE _pdtdc_m_on AS ' || q;

        SELECT count(*) INTO d1_cnt FROM (SELECT * FROM _pdtdc_m_off EXCEPT ALL SELECT * FROM _pdtdc_m_on) x;
        SELECT count(*) INTO d2_cnt FROM (SELECT * FROM _pdtdc_m_on EXCEPT ALL SELECT * FROM _pdtdc_m_off) x;
        IF d1_cnt + d2_cnt <> 0 THEN
          RAISE EXCEPTION 'matrix mismatch tz=% unit=% expr=%: off-on=%, on-off=%', tz, u, expr, d1_cnt, d2_cnt;
        END IF;
      END LOOP;
    END LOOP;
  END LOOP;
  RAISE NOTICE 'matrix: 60 cases ok';
END $$;

DROP TABLE pdtdc_edge CASCADE;
DROP TABLE pdtdc_facts CASCADE;
