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
SET work_mem = '32MB';
SET maintenance_work_mem = '96MB';

CREATE SCHEMA rollup_fold;
SET search_path = rollup_fold, public;

CREATE TABLE sites (site_id int PRIMARY KEY, kind text NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO sites SELECT i, 'k' || (i % 4) FROM generate_series(1, 64) i;
CREATE INDEX sites_col ON sites USING sift_col (site_id) WITH (track_changes = site_id);

CREATE TABLE rules (id int PRIMARY KEY, kind text NOT NULL, tag text NOT NULL, code text NOT NULL, label text, band text)
  WITH (autovacuum_enabled = false);
INSERT INTO rules
SELECT i, 'k' || (i % 4), 't' || ((i / 4) % 16), 'c' || ((i / 64) % 32), 'lbl' || ((i / 4) % 6), 'bnd' || ((i / 64) % 8)
FROM generate_series(0, 2047) i;
CREATE INDEX rules_key ON rules (kind, tag, code);
CREATE INDEX rules_col ON rules USING sift_col (id) WITH (track_changes = id);

-- About one fact a site and day, three items a fact
CREATE TABLE events (id bigint PRIMARY KEY, site_id int NOT NULL, day date NOT NULL, doc jsonb NOT NULL)
  WITH (autovacuum_enabled = false);
INSERT INTO events
SELECT i, 1 + (i % 64), date '2025-01-01' + ((i * 7) % 365),
  jsonb_build_object('items', jsonb_build_array(
    jsonb_build_object('tag', 't' || (i % 16), 'code', 'c' || ((i * 5) % 32), 'flag', CASE WHEN i % 3 = 0 THEN 'pos' ELSE 'neg' END, 'val', 5 + i % 6),
    jsonb_build_object('tag', 't' || ((i + 5) % 16), 'code', 'c' || (((i + 11) * 5) % 32), 'flag', CASE WHEN i % 2 = 0 THEN 'pos' ELSE 'neu' END, 'val', 4 + (i + 2) % 7),
    jsonb_build_object('tag', 't' || ((i + 11) % 16), 'code', 'c' || (((i + 19) * 5) % 32), 'flag', 'pos', 'val', 6 + (i + 3) % 5)))
FROM generate_series(1, 24576) i;
CREATE INDEX events_col ON events USING sift_col (id, site_id, day, doc)
  WITH (key_order = 'site_id, day', paths = 'doc.mapped astext, doc.items[]{tag astext, code astext, flag astext, val float8}', preagg = 'off');
VACUUM (FREEZE, ANALYZE) sites, rules, events;

SELECT $$site_id -> sites(site_id, kind) | rules(kind, tag=tag, code=code) -> (label, band) where label IS NOT NULL bypass doc.mapped$$ AS lookup \gset
SELECT $$measures = 'avg(val), count(val), buckets(val, 6, 8), per_fact', element_enum = 'flag', granularity = 'granule'$$ AS pf \gset

CREATE FUNCTION pg_temp.items(days text) RETURNS text LANGUAGE sql AS $f$
SELECT format($q$
WITH base AS NOT MATERIALIZED (
  SELECT e.id, e.site_id, s.kind, e.doc
  FROM events e JOIN sites s ON s.site_id = e.site_id
  WHERE e.day BETWEEN %s
), items AS NOT MATERIALIZED (
  SELECT b.id, b.site_id, mi.label, mi.band, mi.flag, mi.val
  FROM base b
  JOIN LATERAL (
    SELECT CASE WHEN jsonb_exists(b.doc, 'mapped') THEN it.tag ELSE r.label END AS label,
           CASE WHEN jsonb_exists(b.doc, 'mapped') THEN it.code ELSE r.band END AS band,
           it.flag, it.val
    FROM jsonb_to_recordset(b.doc -> 'items') AS it(tag text, code text, flag text, val float8)
    LEFT JOIN LATERAL (
      SELECT label, band FROM rules
      WHERE label IS NOT NULL AND rules.kind = b.kind AND rules.tag = it.tag AND rules.code = it.code
        AND NOT jsonb_exists(b.doc, 'mapped')
      LIMIT 1
    ) r ON true
    WHERE it.val IS NOT NULL
  ) mi ON true
)
$q$, days)
$f$;

CREATE FUNCTION pg_temp.label_arms() RETURNS text LANGUAGE sql AS $f$
SELECT $q$
  SELECT id, site_id, label, band, avg(val) AS val, count(*) FILTER (WHERE flag = 'pos') AS pos
  FROM items WHERE label IS NOT NULL GROUP BY 1, 2, 3, 4
  UNION ALL
  SELECT id, site_id, label, NULL::text, avg(val), count(*) FILTER (WHERE flag = 'pos')
  FROM items WHERE label IS NOT NULL GROUP BY 1, 2, 3
$q$
$f$;

-- Per-fact answers of the full cube (label, band), the label rollup and the fact rollup, in one statement
CREATE FUNCTION pg_temp.per_fact(days text) RETURNS text LANGUAGE sql AS $f$
SELECT pg_temp.items(days) || $q$
, arms AS (
$q$ || pg_temp.label_arms() || $q$
  UNION ALL
  SELECT id, site_id, NULL::text, NULL::text, avg(val), count(*) FILTER (WHERE flag = 'pos')
  FROM items GROUP BY 1, 2
)
SELECT label, band, round(avg(val)::numeric, 6) AS avg_val, sum(pos) AS pos, count(DISTINCT id) AS facts,
       count(DISTINCT site_id) AS sites, count(DISTINCT id) FILTER (WHERE val < 6) AS low,
       count(DISTINCT id) FILTER (WHERE val >= 8) AS high
FROM arms GROUP BY 1, 2 ORDER BY 1, 2
$q$
$f$;

-- Additive answers by one element dimension and by the site alone
CREATE FUNCTION pg_temp.additive(days text, keys text) RETURNS text LANGUAGE sql AS $f$
SELECT pg_temp.items(days) || format($q$
SELECT %1$s, round(sum(val)::numeric, 6) AS total, count(val) AS n, min(val) AS lo, max(val) AS hi
FROM items WHERE label IS NOT NULL GROUP BY %1$s ORDER BY %1$s
$q$, keys)
$f$;

CREATE FUNCTION pg_temp.check(q text, OUT parity boolean, OUT stored_arms int) LANGUAGE plpgsql AS $$
DECLARE
  plan jsonb;
  pre jsonb;
  diff bigint;
BEGIN
  EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON, COSTS OFF, TIMING OFF, SUMMARY OFF) ' || q INTO plan;
  pre := jsonb_path_query_first(plan, '$.** ? (@."Custom Plan Provider" == "Sift Two-Level Aggregate")');
  stored_arms := CASE WHEN coalesce((pre->>'Pre-Aggregated Granules')::int, 0) > 0
                      THEN coalesce((pre->>'Stored Preaggregate Arms')::int, 0) ELSE 0 END;
  PERFORM set_config('sift.enable_agg', 'off', true), set_config('sift.enable_scan', 'off', true),
          set_config('sift.enable_col_scan', 'off', true);
  EXECUTE 'CREATE TEMP TABLE pg_ref ON COMMIT DROP AS ' || q;
  PERFORM set_config('sift.enable_agg', 'on', true), set_config('sift.enable_scan', 'on', true),
          set_config('sift.enable_col_scan', 'on', true);
  EXECUTE 'CREATE TEMP TABLE sift_got ON COMMIT DROP AS ' || q;
  SELECT count(*) INTO diff FROM ((TABLE pg_ref EXCEPT ALL TABLE sift_got) UNION ALL (TABLE sift_got EXCEPT ALL TABLE pg_ref)) d;
  DROP TABLE pg_ref, sift_got;
  parity := diff = 0;
END $$;

SELECT $$date '2025-02-10' AND date '2025-05-20'$$ AS days \gset

-- Day x site grain: declares list_lookup and averages >1 fact per (site_id, day) group, so since b871b1b200
-- (keep_rollups for declared list_lookup cubes where facts > ngroups) all 3 rollup arms are kept and stored
-- (about 4.1x the base index); every rollup form still answers as PostgreSQL does
CREATE INDEX events_daily ON events USING sift_preagg (site_id, day)
  WITH (base = events_col, unnest = 'doc.items', dims = 'label, band', list_lookup = :'lookup', :pf);
SELECT 'day_grain', pg_relation_size('events_daily') * 10 <= pg_relation_size('events_col') * 50,
       (SELECT count(*) FROM sift.check('events_daily')) = 0;
SELECT 'day_grain_per_fact', * FROM pg_temp.check(pg_temp.per_fact(:'days'));
SELECT 'day_grain_by_label', * FROM pg_temp.check(pg_temp.additive(:'days', 'label'));
SELECT 'day_grain_by_site', * FROM pg_temp.check(pg_temp.additive(:'days', 'site_id'));
DROP INDEX events_daily;

-- Month x site grain: rollup cells fold many facts, so they are kept and answer every arm
CREATE INDEX events_monthly ON events USING sift_preagg (site_id, date_trunc('month', day::timestamp))
  WITH (base = events_col, unnest = 'doc.items', dims = 'label, band', list_lookup = :'lookup', :pf);
SELECT $$date '2025-02-01' AND date '2025-05-31'$$ AS months \gset
SELECT 'month_grain_per_fact', * FROM pg_temp.check(pg_temp.per_fact(:'months'));
SELECT 'month_grain_by_label', * FROM pg_temp.check(pg_temp.additive(:'months', 'label'));

DROP INDEX events_monthly, events_col;
UPDATE events SET day = CASE WHEN id <= 768 THEN date '2025-01-01' + ((id - 1) / 64)::int
                              ELSE date '2025-02-01' END,
                  doc = doc || '{"mapped":true}'::jsonb;
VACUUM (FREEZE, ANALYZE) events;
CREATE INDEX events_col ON events USING sift_col (id, site_id, day, doc)
  WITH (key_order = 'site_id, day', time_slice = '1 month',
        paths = 'doc.mapped astext, doc.items[]{tag astext, code astext, flag astext, val float8}', preagg = 'off');
CREATE INDEX events_daily ON events USING sift_preagg (site_id, day)
  WITH (base = events_col, unnest = 'doc.items', dims = 'label, band', list_lookup = :'lookup', :pf);
SELECT 'sparse_first_part', * FROM pg_temp.check(pg_temp.items($$date '2025-01-03' AND date '2025-02-19'$$) || $q$
, arms AS (
$q$ || pg_temp.label_arms() || $q$
)
SELECT label, band, round(avg(val)::numeric, 6), sum(pos), count(DISTINCT id) FROM arms GROUP BY 1, 2
$q$);

DROP SCHEMA rollup_fold CASCADE;
DROP EXTENSION pg_sift;
