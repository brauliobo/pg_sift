-- Safe inverse half-open time-expression bounds for zone pruning and stored sift_preagg binding.
SET client_min_messages = warning;
SELECT NOT EXISTS (SELECT FROM pg_extension WHERE extname = 'pg_sift') AS needs_extension \gset
\if :needs_extension
CREATE EXTENSION pg_sift;
\endif
LOAD 'pg_sift';
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET sift.async_maintenance = off;
SET work_mem = '64MB';
SET maintenance_work_mem = '96MB';
SET default_statistics_target = 300;
SET TIME ZONE 'UTC';

CREATE TEMP TABLE pulses (
  seq int PRIMARY KEY,
  rack int NOT NULL,
  stamp date,
  tick timestamp,
  observed timestamptz,
  volts int
);
INSERT INTO pulses
SELECT i, i % 7, t::date, t, t::timestamptz, CASE WHEN i % 13 <> 1 THEN i % 55 END
FROM generate_series(0, 32767) i,
LATERAL (SELECT CASE WHEN i % 1023 <> 12 THEN TIMESTAMP '2011-09-01' + interval '30 min' * i END) v(t);
CREATE TEMP TABLE reference AS TABLE pulses;
CREATE INDEX pulse_col ON pulses USING sift_col(seq, rack, stamp, tick, observed, volts)
  WITH (key_order = 'tick', preagg = 'off');
VACUUM (FREEZE, ANALYZE) pulses, reference;

CREATE TEMP TABLE checks (
  layout text, name text, variant text, accelerated boolean, touched int, raw int, stored int, rows_out int, n bigint,
  PRIMARY KEY (layout, name, variant)
);

-- Pass 1: raw sift_col zone pruning (no sift_preagg); Pass 2: with stored sift_preagg.
DO $$
DECLARE
  q text := 'SELECT rack, count(*) AS n, sum(volts) AS charge FROM %I WHERE %s GROUP BY 1';
  layout text;
  c record;
  v text;
  p jsonb;
  a jsonb;
  direct text;
BEGIN
  FOREACH layout IN ARRAY ARRAY['raw', 'preagg'] LOOP
    IF layout = 'preagg' THEN
      EXECUTE $ddl$
        CREATE INDEX pulse_days ON pulses USING sift_preagg(rack, stamp) INCLUDE(volts)
          WITH (base = 'pulse_col', measures = 'sum(volts), count(*)', granularity = 'granule');
        CREATE INDEX pulse_clock ON pulses USING sift_preagg(rack, date_trunc('day', tick)) INCLUDE(volts)
          WITH (base = 'pulse_col', measures = 'sum(volts), count(*)', granularity = 'granule');
      $ddl$;
    END IF;
    FOR c IN SELECT * FROM (VALUES
      ('month',   $q$date_trunc('month', tick) = timestamp '2012-02-01'$q$, 'tick', '2012-02-01', '2012-03-01'),
      ('week',    $q$date_trunc('week', tick) = timestamp '2012-01-02'$q$, 'tick', '2012-01-02', '2012-01-09'),
      ('date',    $q$tick::date = date '2012-02-29'$q$, 'tick', '2012-02-29', '2012-03-01'),
      ('between', $q$tick::date BETWEEN date '2012-02-27' AND date '2012-02-29'$q$, 'tick', '2012-02-27', '2012-03-01'),
      ('bin',     $q$date_bin('1 hour', tick, timestamp '2001-01-01 00:30') = timestamp '2012-02-29 23:30'$q$, 'tick', '2012-02-29 23:30', '2012-03-01 00:30'),
      ('quarter', $q$date_trunc('quarter', stamp::timestamp) = timestamp '2012-04-01'$q$, 'stamp', '2012-04-01', '2012-07-01'),
      ('shift',   $q$stamp + 7 = date '2012-03-07'$q$, 'stamp', '2012-02-29', '2012-03-01'),
      ('offset',  $q$tick + interval '1 day' = timestamp '2012-03-01'$q$, 'tick', '2012-02-29', '2012-02-29 00:00:00.000001'),
      ('year',    $q$extract(year FROM tick) = 2011$q$, 'tick', '2011-01-01', '2012-01-01'),
      ('empty',   $q$date_trunc('month', tick) = timestamp '2012-03-02'$q$, 'tick', '2012-03-02', '2012-03-02'),
      ('spring',  $q$observed::date = date '2012-03-11'$q$, 'observed', '2012-03-11 05:00+00', '2012-03-12 04:00+00'),
      ('autumn',  $q$date_trunc('day', observed) = timestamptz '2012-11-04 00:00-04'$q$, 'observed', '2012-11-04 04:00+00', '2012-11-05 05:00+00')
    ) t(name, pred, k, lo, hi) LOOP
      PERFORM set_config('TimeZone', CASE WHEN c.k = 'observed' THEN 'America/New_York' ELSE 'UTC' END, true);
      direct := format('%I >= %L AND %I < %L', c.k, c.lo, c.k, c.hi);
      EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE expected AS ' ||
              format(q, 'reference', c.pred) INTO p;
      FOREACH v IN ARRAY ARRAY['wrapped', 'direct'] LOOP
        EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE actual AS ' ||
                format(q, 'pulses', CASE WHEN v = 'wrapped' THEN c.pred ELSE direct END) INTO p;
        IF EXISTS ((TABLE expected EXCEPT ALL TABLE actual) UNION ALL (TABLE actual EXCEPT ALL TABLE expected)) THEN
          RAISE EXCEPTION 'result mismatch % % %', layout, c.name, v;
        END IF;
        a := jsonb_path_query_first(p, 'strict $.** ? (@."Custom Plan Provider" == "Sift Aggregate" && @."Actual Loops" > 0)');
        INSERT INTO checks SELECT layout, c.name, v, a IS NOT NULL,
          coalesce((a #>> '{Sift,Granules,Scanned}')::int, 0) + coalesce((a #>> '{Sift,Granules,Answered From Stored Aggregates}')::int, 0),
          coalesce((a #>> '{Sift,Granules,Scanned}')::int, 0),
          coalesce((a #>> '{Sift,Granules,Answered From Stored Aggregates}')::int, 0),
          count(*), sum(n) FROM actual;
        DROP TABLE actual;
      END LOOP;
      DROP TABLE expected;
    END LOOP;
  END LOOP;
  PERFORM set_config('TimeZone', 'UTC', true);
END $$;

SELECT w.layout, w.name, w.raw, w.stored, b.raw AS bound_raw, b.stored AS bound_stored, w.n,
       w.raw <= b.raw AND w.touched <= b.touched AS bounded
FROM checks w JOIN checks b USING (layout, name)
WHERE w.variant = 'wrapped' AND b.variant = 'direct'
ORDER BY w.layout, w.name;

-- Runtime TimeZone changes on a prepared statement with stored sift_preagg present.
CREATE INDEX pulse_obs ON pulses USING sift_preagg(rack, date_trunc('day', observed, 'Etc/UTC')) INCLUDE(volts)
  WITH (base = 'pulse_col', measures = 'sum(volts), count(*)', granularity = 'granule');
SET plan_cache_mode = force_generic_plan;
SET TIME ZONE 'UTC';
PREPARE tz_probe(date) AS
  SELECT count(*) AS rows_out, sum(n) AS total_n, sum(charge) AS total_charge
  FROM (SELECT rack, count(*) AS n, sum(volts) AS charge FROM pulses WHERE observed::date = $1 GROUP BY 1) s;
EXECUTE tz_probe(date '2012-03-11');
SET TIME ZONE 'America/New_York';
EXECUTE tz_probe(date '2012-03-11');
SELECT count(*) AS ref_rows, sum(n) AS ref_n, sum(charge) AS ref_charge
FROM (SELECT rack, count(*) AS n, sum(volts) AS charge FROM reference WHERE observed::date = date '2012-03-11' GROUP BY 1) s;
DEALLOCATE tz_probe;
SET TIME ZONE 'UTC';
RESET plan_cache_mode;

-- -infinity / infinity parity with heap reference.
INSERT INTO pulses VALUES
  (32768, 0, DATE '-infinity', TIMESTAMP '-infinity', TIMESTAMPTZ '-infinity', 5),
  (32769, 1, DATE 'infinity',  TIMESTAMP 'infinity',  TIMESTAMPTZ 'infinity',  7);
INSERT INTO reference SELECT * FROM pulses WHERE seq IN (32768, 32769);
DO $$
DECLARE
  pred text;
BEGIN
  FOREACH pred IN ARRAY ARRAY[
    $q$tick::date = date '2012-02-29'$q$,
    $q$tick::date >= date '2012-02-27'$q$,
    $q$tick::date <= date '2012-02-29'$q$,
    $q$date_trunc('month', tick) = timestamp '2012-02-01'$q$,
    $q$extract(year FROM tick) = 2011$q$
  ] LOOP
    EXECUTE format('CREATE TEMP TABLE e AS SELECT rack, count(*) AS n, sum(volts) AS s FROM reference WHERE %s GROUP BY 1', pred);
    EXECUTE format('CREATE TEMP TABLE a AS SELECT rack, count(*) AS n, sum(volts) AS s FROM pulses WHERE %s GROUP BY 1', pred);
    IF EXISTS ((TABLE e EXCEPT ALL TABLE a) UNION ALL (TABLE a EXCEPT ALL TABLE e)) THEN
      RAISE EXCEPTION 'infinity parity mismatch for %', pred;
    END IF;
    DROP TABLE e, a;
  END LOOP;
END $$;
SELECT 'infinity_parity_ok' AS check_inf;

-- Explicit 22008 overflow controls: domain proofs must not suppress overflow errors.
INSERT INTO pulses VALUES (32770, 1, DATE '5874897-12-31', TIMESTAMP '294276-12-31 23:59:59', NULL, 1);
INSERT INTO reference SELECT * FROM pulses WHERE seq = 32770;
DO $$
DECLARE
  pred text;
  src text;
BEGIN
  FOREACH pred IN ARRAY ARRAY[
    $q$stamp + 7 = date '2012-03-07'$q$,
    $q$tick + interval '1 day' = timestamp '2012-03-01'$q$,
    $q$date_trunc('quarter', stamp::timestamp) = timestamp '2012-04-01'$q$
  ] LOOP
    FOREACH src IN ARRAY ARRAY['reference', 'pulses'] LOOP
      BEGIN
        EXECUTE format('SELECT rack, count(*), sum(volts) FROM %I WHERE %s GROUP BY 1', src, pred);
        RAISE EXCEPTION '% suppressed overflow for %', src, pred;
      EXCEPTION WHEN datetime_field_overflow THEN
        NULL;
      END;
    END LOOP;
  END LOOP;
END $$;
SELECT 'overflow_22008_ok' AS check_ovf;

DROP TABLE checks, pulses, reference;
\if :needs_extension
DROP EXTENSION pg_sift;
\endif
