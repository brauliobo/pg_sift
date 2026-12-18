\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;

CREATE SCHEMA sorted_day_dim;
SET search_path = sorted_day_dim, public;

-- Day-grain cube keyed (site, day): within a block the day dimension only grows, by 0 or 1 a cell
CREATE TABLE events (id bigint PRIMARY KEY, site int NOT NULL, day date NOT NULL, kind int NOT NULL, amount int NOT NULL)
  WITH (autovacuum_enabled = false);
INSERT INTO events
SELECT i, 1 + (i / 3) % 16, date '2024-01-01' + (i / 48) % 720, abs(hashint4(i)) % 5, 1
FROM generate_series(0, 34559) i;
CREATE INDEX events_col ON events USING sift_col (id, site, day, kind, amount)
  WITH (key_order = 'site, day', preagg = 'off');
CREATE INDEX events_daily ON events USING sift_preagg (site, day)
  WITH (base = events_col, dims = 'kind', measures = 'sum(amount), count(amount)', granularity = granule);
VACUUM (FREEZE, ANALYZE) events;

SELECT $$
SELECT site, date_trunc('month', day)::date AS month, kind, sum(amount) AS total, count(amount) AS n
FROM events WHERE day BETWEEN date '2024-03-10' AND date '2025-02-20'
GROUP BY 1, 2, 3 ORDER BY 1, 2, 3
$$ AS q \gset

CREATE FUNCTION pg_temp.parity(q text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE
  diff bigint;
BEGIN
  PERFORM set_config('sift.enable_agg', 'off', true), set_config('sift.enable_scan', 'off', true),
          set_config('sift.enable_col_scan', 'off', true);
  EXECUTE 'CREATE TEMP TABLE pg_ref ON COMMIT DROP AS ' || q;
  PERFORM set_config('sift.enable_agg', 'on', true), set_config('sift.enable_scan', 'on', true),
          set_config('sift.enable_col_scan', 'on', true);
  EXECUTE 'CREATE TEMP TABLE sift_got ON COMMIT DROP AS ' || q;
  SELECT count(*) INTO diff FROM ((TABLE pg_ref EXCEPT ALL TABLE sift_got) UNION ALL (TABLE sift_got EXCEPT ALL TABLE pg_ref)) d;
  DROP TABLE pg_ref, sift_got;
  RETURN diff = 0;
END $$;

-- A sorted day dimension is delta-coded: the cube stays within 1.5x of the base index (1.7x when bit-packed by range)
SELECT 'sorted_day_dim_size',
       (SELECT sum(bytes) FROM sift.parts('events_daily')) * 10 <= (SELECT sum(bytes) FROM sift.parts('events_col')) * 15,
       (SELECT count(*) FROM sift.check('events_daily')) = 0,
       pg_temp.parity(:'q');

DROP SCHEMA sorted_day_dim CASCADE;
DROP EXTENSION pg_sift;
