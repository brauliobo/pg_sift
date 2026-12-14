\pset format unaligned
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET timezone = 'UTC';
SET sift.enable_agg = on;
SET sift.test_create_format1 = off;
SET sift.test_limits = 'f2_granule_rows=128';

CREATE TABLE t_entities (entity_id int PRIMARY KEY, etype text NOT NULL);
CREATE TABLE t_group_members (group_id int NOT NULL, entity_id int NOT NULL, deleted_at timestamp);
CREATE UNIQUE INDEX t_group_members_active ON t_group_members (entity_id, group_id) WHERE deleted_at IS NULL;
CREATE TABLE t_lmap (
  id int PRIMARY KEY, etype text, cat text, sub text, mapped_cat text, mapped_sub text, scope_ids int[],
  bad_div int NOT NULL DEFAULT 0
);
CREATE TABLE t_facts (
  id int PRIMARY KEY, entity_id int, event_date date, deleted_at timestamp,
  doc jsonb, source_id int, composition int, metrics jsonb DEFAULT '{"overall": 1, "combined": 2, "k": 3}'
);
CREATE INDEX t_entities_journal ON t_entities USING sift_col (entity_id) WITH (track_changes = 'entity_id');
CREATE INDEX t_lmap_journal ON t_lmap USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX t_lmap_key ON t_lmap (etype, cat, sub);

INSERT INTO t_entities VALUES (1, 'a'), (2, 'a'), (3, 'b');
INSERT INTO t_group_members VALUES (10, 1, NULL), (10, 2, NULL), (20, 3, NULL);
INSERT INTO t_lmap VALUES
  (1, 'a', 'x', 'a', 'combined', 'same', NULL),
  (2, 'a', 'y', 'b', 'combined', 'same', '{}'),
  (3, 'a', 'x', 'a', 'excluded', 'other', '{1}'),
  (4, 'a', 'x', 'a', NULL, 'other', '{}'),
  (5, 'b', 'x', 'a', 'alternate', 'same', '{}');
INSERT INTO t_facts
SELECT g, 1 + g % 3, DATE '2025-01-01' + (g % 360), NULL,
       jsonb_build_object('items', jsonb_build_array(
         jsonb_build_object('cat', 'x', 'sub', 'a', 'pol', 'positive', 'score', 5 + g % 5),
         jsonb_build_object('cat', 'y', 'sub', 'b', 'pol', 'negative', 'score', 7 + g % 5),
         jsonb_build_object('cat', 'missing', 'sub', 'c', 'pol', 'neutral', 'score', 4 + g % 4))),
       g % 2, g / 5 % 3
FROM generate_series(1, 768) g;

VACUUM (FREEZE, ANALYZE) t_entities, t_group_members, t_lmap, t_facts;
SELECT $$doc.items: entity_id -> t_entities(entity_id, etype) | t_lmap(etype, cat=cat, sub=sub) -> (mapped_cat, mapped_sub) where COALESCE(scope_ids, '{}'::int[]) = '{}'::int[] AND mapped_cat IS NOT NULL bypass doc.mapped$$ AS lookup \gset
CREATE INDEX t_facts_col ON t_facts USING sift_col
  (id, entity_id, event_date, deleted_at, doc, source_id, composition, metrics)
WITH (key_order = 'entity_id, event_date',
      paths = 'metrics.* float8, doc.mapped astext, doc.items[]{cat astext, sub astext, pol astext, score float8}',
      preagg = 'rollup(metrics.*)', buckets = 'doc.items[].score: [6.0, 8.0]', list_lookup = :'lookup',
      scope = 'group_id: entity_id -> t_group_members(entity_id, group_id) using t_group_members_active max_multiplicity(3)');

CREATE FUNCTION pg_temp.derived_cubes(regclass)
RETURNS TABLE(part_gen bigint, granules int, covered int, core boolean, bytes bigint)
AS '$libdir/pg_sift', 'sift_test_derived_list_cubes' LANGUAGE C STRICT;

CREATE FUNCTION pg_temp.check_parts(idx regclass, label text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
  expected int;
  complete int;
BEGIN
  SELECT count(*) INTO expected FROM sift.parts(idx);
  SELECT count(*) INTO complete FROM (
    SELECT part_gen FROM pg_temp.derived_cubes(idx) WHERE core
    GROUP BY part_gen HAVING count(*) = 4 AND bool_and(covered = granules)
  ) p;
  IF expected = 0 OR complete <> expected OR EXISTS (SELECT FROM sift.check(idx)) THEN
    RAISE EXCEPTION '% incomplete derived parts (% of %)', label, complete, expected;
  END IF;
  RETURN label || ': ok';
END $$;
SELECT pg_temp.check_parts('t_facts_col', 'first build');

\set ECHO none
CREATE FUNCTION pg_temp.item_ctes(shared boolean) RETURNS text LANGUAGE sql AS $body$
SELECT format($query$
WITH periods AS (
  SELECT * FROM (VALUES ('cur', daterange('2025-07-01', '2025-12-31', '[]')),
                        ('prev', daterange('2025-01-01', '2025-06-30', '[]'))) p(period, rng)
),
all_dates AS (SELECT period FROM periods),
base_facts AS %1$s(
  SELECT f.id, f.entity_id, p.period AS bperiod, e.etype, f.doc, f.source_id, f.composition, %2$s
  FROM t_facts f
  JOIN periods p ON f.event_date <@ p.rng
  JOIN t_entities e ON e.entity_id = f.entity_id
  WHERE f.deleted_at IS NULL
    AND f.entity_id IN (SELECT entity_id FROM t_group_members WHERE deleted_at IS NULL AND group_id = 10)
    AND f.event_date BETWEEN '2025-01-01' AND '2025-12-31'
),
mapped_items AS %3$s(
  SELECT bf.id, bf.entity_id, bf.bperiod, bf.source_id, bf.composition%4$s, mi.cat, mi.sub, mi.pol, mi.score
  FROM base_facts bf
  JOIN LATERAL (
    SELECT CASE WHEN jsonb_exists(bf.doc, 'mapped') THEN it.src_cat ELSE rm.mapped_cat END AS cat,
           CASE WHEN jsonb_exists(bf.doc, 'mapped') THEN it.src_sub ELSE rm.mapped_sub END AS sub,
           it.pol, it.score
    FROM LATERAL (
      SELECT cat AS src_cat, sub AS src_sub, pol, score
      FROM jsonb_to_recordset(bf.doc -> 'items') AS it(cat text, sub text, pol text, score float8)
      WHERE it.score IS NOT NULL
    ) it
    LEFT JOIN LATERAL (
      SELECT mapped_cat, mapped_sub
      FROM t_lmap
      WHERE mapped_cat IS NOT NULL AND COALESCE(scope_ids, '{}'::int[]) = '{}'::int[] AND mapped_cat IS NOT NULL
        AND t_lmap.etype = bf.etype
        AND t_lmap.cat = it.src_cat
        AND t_lmap.sub = it.src_sub
        AND NOT jsonb_exists(bf.doc, 'mapped')
      LIMIT 1
    ) rm ON true
  ) mi ON true
  %5$s
)
$query$,
CASE WHEN NOT shared THEN 'NOT MATERIALIZED ' END,
CASE WHEN shared THEN 'f.metrics' ELSE 'date_trunc(''month'', f.event_date::timestamptz)::date AS month' END,
CASE WHEN shared THEN 'MATERIALIZED ' ELSE 'NOT MATERIALIZED ' END,
CASE WHEN NOT shared THEN ', bf.month' END,
CASE WHEN NOT shared THEN 'WHERE mi.cat IS NOT NULL' END);
$body$;

CREATE FUNCTION pg_temp.rollup(shared boolean DEFAULT false, blended boolean DEFAULT false,
                               overall_only boolean DEFAULT false, rating_spine boolean DEFAULT false)
RETURNS text LANGUAGE sql AS $body$
SELECT pg_temp.item_ctes(shared) || $query$,
arms AS (
  SELECT * FROM (
$query$ || CASE WHEN overall_only THEN '' ELSE format($categories$
    SELECT * FROM (
      SELECT id, entity_id, bperiod, cat, sub,
             avg(score) AS score,
             count(*) FILTER (WHERE pol = 'positive') AS pos_cnt,
             count(*) FILTER (WHERE pol = 'negative') AS neg_cnt,
             count(*) FILTER (WHERE pol = 'neutral') AS neu_cnt,
             count(*) AS items_cnt
      FROM mapped_items %1$s
      GROUP BY id, entity_id, bperiod, cat, sub
      UNION ALL
      (SELECT id, entity_id, bperiod, cat, NULL::text AS sub,
              avg(score) AS score,
              count(*) FILTER (WHERE pol = 'positive') AS pos_cnt,
             count(*) FILTER (WHERE pol = 'negative') AS neg_cnt,
             count(*) FILTER (WHERE pol = 'neutral') AS neu_cnt,
              count(*) AS items_cnt
       FROM mapped_items %1$s
       GROUP BY id, entity_id, bperiod, cat)
    ) AS t1
    UNION ALL
$categories$, CASE WHEN shared THEN 'WHERE cat IS NOT NULL' END) END || format($overall$
    (SELECT bf.id, bf.entity_id, bf.bperiod, NULL::text AS cat, NULL::text AS sub,
            avg(%1$s.score) AS score,
            count(*) FILTER (WHERE %1$s.pol = 'positive') AS pos_cnt,
            count(*) FILTER (WHERE %1$s.pol = 'negative') AS neg_cnt,
            count(*) FILTER (WHERE %1$s.pol = 'neutral') AS neu_cnt,
            count(*) AS items_cnt
     FROM %2$s
     GROUP BY bf.id, bf.entity_id, bf.bperiod)
  ) AS t1
)
$overall$, CASE WHEN shared THEN 'bf' ELSE 'it' END,
CASE WHEN shared THEN 'mapped_items bf' ELSE $source$base_facts bf
     JOIN LATERAL (
       SELECT pol, score
       FROM jsonb_to_recordset(bf.doc -> 'items') AS it(cat text, sub text, pol text, score float8)
       WHERE it.score IS NOT NULL
     ) it ON true$source$ END) || CASE WHEN blended THEN $metrics$
, parsed_metrics AS (
  SELECT bperiod, k, CAST(v AS float8) AS val
  FROM base_facts JOIN LATERAL jsonb_each_text(metrics) r(k, v) ON true
)
$metrics$ || CASE WHEN rating_spine THEN $spine$
, ratings AS (
  SELECT coalesce(a.k, 'overall') AS k, ad.period AS bperiod, a.score
  FROM all_dates ad LEFT JOIN (
    SELECT k, bperiod, avg(val) AS score FROM parsed_metrics GROUP BY k, bperiod
  ) a ON ad.period = a.bperiod
)
$spine$ ELSE $ratings$
, ratings AS (SELECT bperiod, k, sum(val) AS score FROM parsed_metrics GROUP BY 1, 2)
$ratings$ END || ', rollup AS (' ELSE '' END || $query$
SELECT coalesce(a.cat, 'overall') AS cat, a.sub, ad.period,
       round(avg(a.score)::numeric, 6) AS avg_s, sum(a.pos_cnt) AS pos_cnt, sum(a.neg_cnt) AS neg_cnt, sum(a.neu_cnt) AS neu_cnt, sum(a.items_cnt) AS items_cnt,
       coalesce(count(DISTINCT a.id), 0) AS c_id, count(DISTINCT a.entity_id) AS c_ent,
       count(DISTINCT a.id) FILTER (WHERE a.score >= 8.0) AS c_hi,
       count(DISTINCT a.id) FILTER (WHERE a.score < 6.0) AS c_lo,
       count(DISTINCT a.id) FILTER (WHERE a.score >= 6.0 AND a.score < 8.0) AS c_mid
FROM all_dates ad
LEFT JOIN arms a ON ad.period = a.bperiod
GROUP BY a.cat, a.sub, ad.period
ORDER BY 1, 2 NULLS FIRST, 3
$query$ || CASE WHEN blended THEN $blend$
)
SELECT a.*, r.k, r.bperiod AS rating_period, r.score AS rating_score
FROM rollup a FULL JOIN ratings r ON a.period = r.bperiod AND a.cat = r.k
$blend$ ELSE '' END;
$body$;

\set ECHO all
CREATE FUNCTION pg_temp.check_rollup(label text, q text, want_lookup bool, min_preagg int DEFAULT 0, min_loops int DEFAULT 1,
                                     want_metrics bool DEFAULT false, inlined_cte text DEFAULT NULL)
RETURNS text LANGUAGE plpgsql AS $$
DECLARE
  plan jsonb;
  two_level jsonb;
  before_scans bigint;
  did_lookup bool;
  diff bigint;
BEGIN
  SET LOCAL sift.enable_agg = on;
  SET LOCAL sift.parallel_scan = off;
  SELECT seq_scan + coalesce(idx_scan, 0) INTO before_scans
  FROM pg_stat_xact_user_tables WHERE relid = 't_lmap'::regclass;
  EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON, COSTS OFF, TIMING OFF, SUMMARY OFF) ' || q INTO plan;
  SELECT jsonb_path_query_first(plan, '$.** ? (@."Custom Plan Provider" == "Sift Two-Level Aggregate")') INTO two_level;
  SELECT seq_scan + coalesce(idx_scan, 0) > before_scans INTO did_lookup
  FROM pg_stat_xact_user_tables WHERE relid = 't_lmap'::regclass;
  EXECUTE 'CREATE TEMP TABLE t_on ON COMMIT DROP AS ' || q;
  SET LOCAL sift.enable_agg = off;
  EXECUTE 'CREATE TEMP TABLE t_off ON COMMIT DROP AS ' || q;
  SELECT count(*) INTO diff FROM ((TABLE t_on EXCEPT ALL TABLE t_off) UNION ALL (TABLE t_off EXCEPT ALL TABLE t_on)) d;
  SET LOCAL sift.enable_agg = on;
  SET LOCAL sift.parallel_scan = on;
  SET LOCAL max_parallel_workers_per_gather = 3;
  EXECUTE 'CREATE TEMP TABLE t_par ON COMMIT DROP AS ' || q;
  SELECT diff + count(*) INTO diff FROM
    ((TABLE t_par EXCEPT ALL TABLE t_off) UNION ALL (TABLE t_off EXCEPT ALL TABLE t_par)) d;
  DROP TABLE t_on, t_off, t_par;
  IF diff <> 0 THEN
    RAISE EXCEPTION '% parity failed: %', label, diff;
  END IF;
  IF want_lookup IS NOT NULL AND want_lookup IS DISTINCT FROM did_lookup THEN
    RAISE EXCEPTION '% lookup scan mismatch: %', label, plan;
  END IF;
  IF want_lookup = false AND (two_level IS NULL OR (two_level->>'Input Aggregate Count')::int <> 3 OR
      coalesce((two_level->>'Streamed Arms')::int, 0) <> 0 OR coalesce((two_level->>'Pre-Aggregated Granules')::int, 0) < 3) THEN
    RAISE EXCEPTION '% did not pre-aggregate all arms: %', label, plan;
  END IF;
  IF coalesce((two_level->>'Pre-Aggregated Granules')::int, 0) < min_preagg OR
      coalesce((two_level->>'Actual Loops')::int, 0) < min_loops THEN
    RAISE EXCEPTION '% did not use the expected pre-aggregate scans: %', label, plan;
  END IF;
  IF want_metrics AND (NOT jsonb_path_exists(plan, '$.** ? (@."Custom Plan Provider" == "Sift Aggregate" && @."Actual Loops" > 0)')
      OR jsonb_path_exists(plan, '$.** ? (@."CTE Name" == "mapped_items" || @."CTE Name" == "base_facts")')) THEN
    RAISE EXCEPTION '% did not aggregate the sibling metrics on inlined facts: %', label, plan;
  END IF;
  IF inlined_cte IS NOT NULL AND (two_level IS NULL OR
      jsonb_path_exists(plan, '$.** ? (@."CTE Name" == $name)', jsonb_build_object('name', inlined_cte))) THEN
    RAISE EXCEPTION '% did not use a two-level aggregate with an inlined dimension: %', label, plan;
  END IF;
  RETURN label || ': ok';
END $$;

CREATE TABLE t_order_facts AS
SELECT id + 768 * n AS id, entity_id, date_trunc('month', event_date::timestamp)::date AS event_date,
       deleted_at, doc, source_id, composition, metrics
FROM t_facts CROSS JOIN generate_series(0, 15) n;
ALTER TABLE t_order_facts ADD PRIMARY KEY (id);
VACUUM (FREEZE, ANALYZE) t_order_facts;
CREATE INDEX t_order_facts_col ON t_order_facts USING sift_col (id, entity_id, event_date, deleted_at, doc, source_id, composition, metrics)
WITH (key_order = 'entity_id, event_date',
      paths = 'metrics.* float8, doc.mapped astext, doc.items[]{cat astext, sub astext, pol astext, score float8}',
      preagg = 'rollup(metrics.*)', buckets = 'doc.items[].score: [6.0, 8.0]', list_lookup = :'lookup',
      scope = 'group_id: entity_id -> t_group_members(entity_id, group_id) using t_group_members_active max_multiplicity(3)');

CREATE TABLE t_metric_map (k text PRIMARY KEY, mapped_key text NOT NULL);
INSERT INTO t_metric_map VALUES ('k', 'mapped');

CREATE FUNCTION pg_temp.full_rollup(monthly boolean, period_union boolean DEFAULT false, flipped boolean DEFAULT false) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
  q text := pg_temp.rollup(true, true, rating_spine => true);
  month_key text := CASE WHEN monthly THEN ', ad.month' ELSE '' END;
  spine text;
  facts text;
  periods text;
BEGIN
  q := replace(q, 'FROM t_facts f', 'FROM t_order_facts f');
  IF monthly THEN
    SELECT 'all_dates(period, month) AS (VALUES ' ||
      string_agg(format('(%L, %L::date)', period, make_date(2025, m, 1)), ', ' ORDER BY period, m) || ')'
    INTO spine FROM (VALUES ('cur'), ('prev')) p(period), generate_series(1, 12) m;
    q := replace(q, 'all_dates AS (SELECT period FROM periods)', spine);
    q := replace(q, 'f.source_id, f.composition, f.metrics', 'f.source_id, f.composition, f.metrics, f.event_date AS month');
    q := replace(q, 'bf.composition, mi.cat', 'bf.composition, bf.month, mi.cat');
    q := replace(q, 'entity_id, bperiod, cat', 'entity_id, bperiod, month, cat');
    q := replace(q, 'bf.entity_id, bf.bperiod, NULL', 'bf.entity_id, bf.bperiod, bf.month, NULL');
    q := replace(q, 'GROUP BY bf.id, bf.entity_id, bf.bperiod)', 'GROUP BY bf.id, bf.entity_id, bf.bperiod, bf.month)');
    q := replace(q, 'SELECT bperiod, k, CAST', 'SELECT bperiod, month, k, CAST');
    q := replace(q, 'SELECT k, bperiod, avg(val) AS score FROM parsed_metrics GROUP BY k, bperiod',
                    'SELECT k, bperiod, month, avg(val) AS score FROM parsed_metrics GROUP BY k, bperiod, month');
    q := replace(q, 'ON ad.period = a.bperiod', 'ON ad.period = a.bperiod AND ad.month = a.month');
    q := replace(q, 'GROUP BY a.cat, a.sub, ad.period', 'GROUP BY a.cat, a.sub, ad.period, ad.month');
  END IF;
  IF period_union THEN
    spine := CASE WHEN monthly THEN
      'SELECT period, d::date AS month FROM periods CROSS JOIN LATERAL generate_series(
         lower(rng)::timestamp + shift, date_trunc(''month'', (upper(rng) - 1)::timestamp) + shift, interval ''1 month'') d'
      ELSE 'SELECT period, NULL::date AS month FROM periods' END;
    SELECT string_agg(format($arm$
      SELECT f.id, f.entity_id, %L::text AS bperiod, e.etype, f.doc, f.source_id, f.composition, f.metrics, %s AS month
      FROM t_order_facts f JOIN entities e ON e.entity_id = f.entity_id
      WHERE f.deleted_at IS NULL AND f.event_date >= %L::date AND f.event_date <= %L::date
    $arm$, period, CASE WHEN monthly THEN format(
      '(date_trunc(''month'', f.event_date::timestamptz)::date + %L::interval)::date', shift)
      ELSE 'NULL::date' END, lo, hi), ' UNION ALL ' ORDER BY lo DESC),
      string_agg(format('(%L, %L::daterange, %L::interval)', period, daterange(lo, hi, '[]'), shift), ', ' ORDER BY lo DESC)
    INTO facts, periods FROM (VALUES ('cur', '0 days', DATE '2025-07-01', DATE '2025-12-31'),
                                      ('prev', '6 months', DATE '2025-01-01', DATE '2025-06-30')) p(period, shift, lo, hi);
    q := 'WITH entities AS MATERIALIZED (
      SELECT * FROM t_entities WHERE entity_id IN
        (SELECT entity_id FROM t_group_members WHERE deleted_at IS NULL AND group_id = 10)
    ), periods(period, rng, shift) AS (VALUES ' || periods || '),
    all_dates AS (' || spine || '), base_facts AS (' || facts || '), mapped_items AS' ||
    split_part(q, 'mapped_items AS', 2);
  END IF;
  q := replace(q, 'AS bperiod, a.score', format('AS bperiod, a.score,
    jsonb_build_array(jsonb_build_array(ad.period%s, coalesce(a.k, ''overall''))) AS join_key', month_key));
  q := replace(q, E'\n)\n, rollup AS (', E' ORDER BY join_key\n)\n, rollup AS (');
  q := replace(q, E'ad.period,\n       round', format('ad.period,
    jsonb_build_array(ad.period%s, coalesce(a.cat, ''overall'')) AS join_key, round', month_key));
  q := replace(q, 'ORDER BY 1, 2 NULLS FIRST, 3', 'ORDER BY join_key');
  q := replace(q, 'SELECT a.*, r.k', ', finished_items AS (
    SELECT rollup.*, avg_s::int AS rounded_score, jsonb_build_array(join_key) AS sort_key FROM rollup
    GROUP BY cat, sub, period, join_key, avg_s, pos_cnt, neg_cnt, neu_cnt, items_cnt, c_id, c_ent, c_hi, c_lo, c_mid
    ORDER BY sort_key
  ) SELECT a.*, r.k');
  q := replace(q, 'FROM rollup a FULL JOIN ratings r ON a.period = r.bperiod AND a.cat = r.k',
                  'FROM finished_items a FULL JOIN ratings r ON a.sort_key = r.join_key');
  IF period_union THEN
    q := replace(q, ', k, CAST(v AS float8)', ', coalesce(m.mapped_key, r.k) AS k, CAST(v AS float8)');
    q := replace(q, 'jsonb_each_text(metrics) r(k, v) ON true',
                    'jsonb_each_text(metrics) r(k, v) ON true LEFT JOIN t_metric_map m ON m.k = r.k');
    IF NOT monthly THEN
      q := replace(q, 'ORDER BY sort_key', '');
      IF NOT flipped THEN
        q := replace(q, 'ORDER BY join_key', '');
      END IF;
    END IF;
    q := replace(q, 'r.score AS rating_score', 'r.score AS rating_score, r.join_key AS rating_key');
    q := 'SELECT g.*, row_number() OVER (PARTITION BY period ORDER BY sort_key, sub, rating_key)
          FROM (' || q || ') g ORDER BY period, sort_key, sub, rating_key';
  END IF;
  RETURN q;
END $$;

SELECT pg_temp.check_rollup('summary full join', pg_temp.full_rollup(false), NULL, want_metrics => true);
SELECT pg_temp.check_rollup('monthly full join', pg_temp.full_rollup(true), NULL, want_metrics => true);
SELECT pg_temp.check_rollup('summary union full join', pg_temp.full_rollup(false, true), NULL, 1, want_metrics => true);
SELECT pg_temp.check_rollup('monthly union full join', pg_temp.full_rollup(true, true), NULL, 1, want_metrics => true);

DO $$
DECLARE plan jsonb;
BEGIN
  EXECUTE 'EXPLAIN (FORMAT JSON) ' || pg_temp.full_rollup(false, true, true) INTO plan;
  IF NOT jsonb_path_exists(plan, '$.** ? (@."Custom Plan Provider" == "Sift Two-Level Aggregate")') AND
     (NOT jsonb_path_exists(plan, '$.** ? (@."CTE Name" == "base_facts")') OR
      NOT jsonb_path_exists(plan, '$.** ? (@."CTE Name" == "mapped_items")')) THEN
    RAISE EXCEPTION 'the flipped FULL JOIN must either accelerate safely or keep both fact CTEs materialized';
  END IF;
END $$;

CREATE FUNCTION pg_temp.full_rollup_state(q text, enabled boolean) RETURNS text LANGUAGE plpgsql AS $$
BEGIN
  PERFORM set_config('sift.enable_agg', enabled::text, true);
  EXECUTE q;
  RETURN '00000';
EXCEPTION WHEN invalid_parameter_value OR invalid_text_representation OR division_by_zero THEN
  RETURN SQLSTATE;
END $$;

CREATE FUNCTION pg_temp.full_rollup_errors(monthly boolean, bad_metrics boolean, bad_items boolean,
                                           period_union boolean DEFAULT false, flipped boolean DEFAULT false)
RETURNS TABLE(postgres text, sift text) LANGUAGE plpgsql AS $$
DECLARE q text := pg_temp.full_rollup(monthly, period_union, flipped);
BEGIN
  UPDATE t_order_facts f
  SET doc = CASE WHEN bad_items THEN '{"items":{}}' ELSE original.doc END,
      metrics = CASE WHEN bad_metrics THEN '{"k":"invalid"}' ELSE original.metrics END
  FROM t_facts original WHERE f.id = 1 AND original.id = f.id;
  RETURN QUERY SELECT pg_temp.full_rollup_state(q, false), pg_temp.full_rollup_state(q, true);
END $$;

SELECT shape, bad_metrics, bad_items, postgres, sift
FROM (VALUES (1, 'summary', false, false, false), (2, 'monthly', true, false, false),
             (3, 'summary union', false, true, false), (4, 'monthly union', true, true, false),
             (5, 'flipped union', false, true, true)) AS shapes(n, shape, monthly, period_union, flipped)
CROSS JOIN (VALUES (false, false), (true, false), (false, true), (true, true)) AS inputs(bad_metrics, bad_items)
CROSS JOIN LATERAL pg_temp.full_rollup_errors(monthly, bad_metrics, bad_items, period_union, flipped)
ORDER BY n, bad_metrics, bad_items;
\set ECHO none
CREATE FUNCTION pg_temp.full_join_branches(shape text, shared boolean, nonnull boolean) RETURNS text LANGUAGE sql AS $body$
SELECT replace(q, 'SELECT a.*, r.k', format($query$
, branch_c AS (
  SELECT jsonb_build_array(jsonb_build_array(entity_id, 'metric_c')) AS merged_key,
         1 / min(CASE WHEN composition = 3 THEN 0 ELSE 1 END) AS metric_c
  FROM %s GROUP BY entity_id ORDER BY merged_key
), branch_d AS (
  SELECT jsonb_build_array(jsonb_build_array(entity_id, 'metric_d')) AS merged_key, count(*) AS metric_d
  FROM t_entities GROUP BY entity_id
)
SELECT a.*, c.metric_c, r.k$query$, CASE WHEN shared THEN 'base_facts' ELSE 't_order_facts' END) ||
  CASE WHEN shape = 'bushy' THEN ', d.metric_d' ELSE '' END)
FROM (SELECT replace(pg_temp.full_rollup(false), 'FROM finished_items a FULL JOIN ratings r ON a.sort_key = r.join_key',
  'FROM ' || CASE shape
    WHEN 'explicit' THEN 'finished_items a FULL JOIN ratings r ON a.sort_key = r.join_key
      FULL JOIN branch_c c ON coalesce(a.sort_key, r.join_key) = c.merged_key'
    WHEN 'left' THEN format('(%s FULL JOIN %s USING (merged_key)) FULL JOIN branch_c c USING (merged_key)', branch_a, branch_b)
    WHEN 'right' THEN format('%s FULL JOIN (%s FULL JOIN branch_c c USING (merged_key)) USING (merged_key)', branch_a, branch_b)
    WHEN 'bushy' THEN format('(%s FULL JOIN %s USING (merged_key)) FULL JOIN
      (branch_c c FULL JOIN branch_d d USING (merged_key)) USING (merged_key)', branch_a, branch_b)
  END || CASE WHEN nonnull THEN CASE shape
    WHEN 'explicit' THEN ' WHERE coalesce(a.sort_key, r.join_key, c.merged_key) IS NOT NULL'
    ELSE ' WHERE merged_key IS NOT NULL' END ELSE '' END) AS q
  FROM (VALUES (
    'finished_items a(cat, sub, period, join_key, avg_s, pos_cnt, neg_cnt, neu_cnt, items_cnt,
      c_id, c_ent, c_hi, c_lo, c_mid, rounded_score, merged_key)',
    'ratings r(k, bperiod, score, merged_key)'
  )) AS branches(branch_a, branch_b)
) roots;
$body$;

\set ECHO all
UPDATE t_order_facts f SET doc = original.doc, metrics = original.metrics
FROM t_facts original WHERE f.id = 1 AND original.id = f.id;
SELECT pg_temp.check_rollup('three branches, two readers', pg_temp.full_join_branches('explicit', false, true), NULL, want_metrics => true);
SELECT pg_temp.check_rollup('three branches, three readers', pg_temp.full_join_branches('left', true, true), NULL, want_metrics => true);
SET enable_mergejoin = off;
SELECT pg_temp.check_rollup('bushy full join', pg_temp.full_join_branches('bushy', true, true), NULL, want_metrics => true);
RESET enable_mergejoin;

CREATE FUNCTION pg_temp.full_join_plan(q text, enabled boolean) RETURNS jsonb LANGUAGE plpgsql AS $$
DECLARE plan jsonb;
BEGIN
  PERFORM set_config('sift.enable_agg', enabled::text, true);
  EXECUTE 'EXPLAIN (FORMAT JSON, COSTS OFF) ' || q INTO plan;
  RETURN plan;
END $$;

CREATE FUNCTION pg_temp.check_full_join_errors(shape text, shared boolean, last_accelerated_mask int DEFAULT NULL)
RETURNS void LANGUAGE plpgsql AS $$
DECLARE
  q text := pg_temp.full_join_branches(shape, shared, shared);
  baseline text;
  actual text;
  plan jsonb;
  accelerated boolean;
BEGIN
  FOR mask IN 1..7 LOOP
    UPDATE t_order_facts f
    SET doc = CASE WHEN (mask & 1) <> 0 THEN '{"items":{}}' ELSE original.doc END,
        metrics = CASE WHEN (mask & 2) <> 0 THEN '{"metric_b":"invalid"}' ELSE original.metrics END,
        composition = CASE WHEN (mask & 4) <> 0 THEN 3 ELSE original.composition END
    FROM t_facts original WHERE f.id = 1 AND original.id = f.id;
    baseline := pg_temp.full_rollup_state(q, false);
    actual := pg_temp.full_rollup_state(q, true);
    IF actual IS DISTINCT FROM baseline OR baseline = '00000' OR
       (last_accelerated_mask IS NOT NULL AND mask = 3 AND baseline <> '22P02') OR
       (mask IN (1, 2, 4) AND baseline <> (ARRAY['22023', '22P02', NULL, '22012'])[mask]) THEN
      RAISE EXCEPTION 'full join SQLSTATE (shape %, hash %, mask %): PostgreSQL %, Sift %',
        shape, current_setting('enable_hashjoin'), mask, baseline, actual;
    END IF;
    IF last_accelerated_mask IS NOT NULL THEN
      plan := pg_temp.full_join_plan(q, true);
      accelerated := mask <= last_accelerated_mask;
      IF jsonb_path_exists(plan, '$.** ? (@."Custom Plan Provider" starts with "Sift ")') <> accelerated OR
         jsonb_path_exists(plan, '$.** ? (@."CTE Name" == "base_facts" || @."CTE Name" == "mapped_items")') = accelerated THEN
        RAISE EXCEPTION 'unexpected bushy full join plan (last accelerated mask %, mask %)', last_accelerated_mask, mask;
      END IF;
    END IF;
  END LOOP;
END $$;

DO $$
DECLARE
  hashjoin boolean;
  shared boolean;
  shape text;
  q text;
BEGIN
  FOREACH hashjoin IN ARRAY ARRAY[true, false] LOOP
    PERFORM set_config('enable_hashjoin', hashjoin::text, true);
    FOREACH shared IN ARRAY ARRAY[false, true] LOOP
      shape := CASE WHEN shared THEN 'left' ELSE 'explicit' END;
      q := pg_temp.full_join_branches(shape, shared, shared);
      IF jsonb_path_exists(pg_temp.full_join_plan(q, false), '$.** ? (@."Node Type" == "Hash Join" && @."Join Type" == "Full")')
         IS DISTINCT FROM hashjoin THEN
        RAISE EXCEPTION 'unexpected full join method (enable_hashjoin %, shared %)', hashjoin, shared;
      END IF;
      PERFORM pg_temp.check_full_join_errors(shape, shared);
    END LOOP;
  END LOOP;
END $$;

DO $$ BEGIN
  SET LOCAL enable_mergejoin = off;
  PERFORM pg_temp.check_full_join_errors('bushy', true, 7);
END $$;

DO $$
DECLARE
  q text := pg_temp.full_join_branches('right', true, true);
  inlined text := replace(replace(q, 'base_facts AS (', 'base_facts AS NOT MATERIALIZED ('),
                                  'mapped_items AS MATERIALIZED (', 'mapped_items AS NOT MATERIALIZED (');
  baseline text;
BEGIN
  SET LOCAL sift.agg_force = on;
  UPDATE t_order_facts SET doc = '{"items":{}}', metrics = '{"metric_b":"invalid"}', composition = 3 WHERE id = 1;
  baseline := pg_temp.full_rollup_state(q, false);
  IF baseline <> '22P02' OR pg_temp.full_rollup_state(inlined, true) <> '22023' OR
     pg_temp.full_rollup_state(q, true) IS DISTINCT FROM baseline OR
     NOT jsonb_path_exists(pg_temp.full_join_plan(q, true), '$.** ? (@."CTE Name" == "base_facts")') THEN
    RAISE EXCEPTION 'right-deep full join changed error order';
  END IF;
END $$;

SET sift.test_create_format1 = on;
DROP INDEX t_order_facts_col;
UPDATE t_order_facts f SET doc = original.doc, metrics = original.metrics, composition = original.composition
FROM t_facts original WHERE f.id = 1 AND original.id = f.id;
VACUUM (FREEZE, ANALYZE) t_order_facts;
CREATE INDEX t_order_facts_col ON t_order_facts USING sift_col
  (id, entity_id, event_date, deleted_at, doc, source_id, composition, metrics)
WITH (key_order = 'entity_id, event_date',
      paths = 'metrics.* float8, doc.mapped astext, doc.items[]{cat astext, sub astext, pol astext, score float8}',
      buckets = 'doc.items[].score: [6.0, 8.0]');
SELECT format_major FROM sift.status('t_order_facts_col');
SELECT pg_temp.check_rollup('Format 1 three branches', pg_temp.full_join_branches('left', true, true), NULL, want_metrics => true);
SET enable_mergejoin = off;
SELECT pg_temp.check_rollup('Format 1 bushy full join', pg_temp.full_join_branches('bushy', true, true), NULL, want_metrics => true);
DO $$ BEGIN
  PERFORM pg_temp.check_full_join_errors('bushy', true, 7);
  PERFORM pg_temp.check_full_join_errors('left', true);
END $$;
RESET enable_mergejoin;
SET sift.test_create_format1 = off;

DROP TABLE t_order_facts, t_metric_map;

-- Each arm can serve at most the 4 granules occupied by the two selected entities.
SELECT pg_temp.check_rollup('unmapped', pg_temp.rollup(), false, 12);
SELECT pg_temp.check_rollup('shared mapped arms', pg_temp.rollup(true), false, 12);
SELECT pg_temp.check_rollup('membership dimension supplies the scope',
  replace(replace(replace(pg_temp.rollup(true), 'WITH periods AS', $q$WITH dim_scope AS MATERIALIZED (
    SELECT e.* FROM t_entities e WHERE e.entity_id IN (
      SELECT entity_id FROM t_group_members WHERE deleted_at IS NULL AND group_id = 10)
  ), periods AS$q$), 'JOIN t_entities e', 'JOIN dim_scope e'),
  'AND f.entity_id IN (SELECT entity_id FROM t_group_members WHERE deleted_at IS NULL AND group_id = 10)', ''),
  NULL, inlined_cte => 'dim_scope');
SELECT pg_temp.check_rollup('shared facts with metrics', pg_temp.rollup(true, true), false, 12, want_metrics => true);
SELECT pg_temp.check_rollup('shared facts with ratings spine', pg_temp.rollup(true, true, rating_spine => true),
                            false, 12, want_metrics => true);
SELECT pg_temp.check_rollup('inner spine', replace(pg_temp.rollup(), 'LEFT JOIN arms', 'JOIN arms'), false);
ALTER TABLE t_lmap RENAME COLUMN scope_ids TO renamed_scope_ids;
SELECT pg_temp.check_rollup('stale lookup predicate',
  replace(pg_temp.rollup(), 'scope_ids', 'renamed_scope_ids'), true);
ALTER TABLE t_lmap RENAME COLUMN renamed_scope_ids TO scope_ids;
SET max_parallel_workers_per_gather = 2;
SELECT pg_temp.check_rollup('unmapped with workers', pg_temp.rollup(), false);
SET max_parallel_workers_per_gather = 0;

CREATE TEMP SEQUENCE lookup_visits;
CREATE TEMP TABLE lookup_unique (cat text PRIMARY KEY, mapped_cat text, mapped_sub text);
CREATE TEMP TABLE lookup_duplicate () INHERITS (lookup_unique);
INSERT INTO lookup_unique VALUES ('x', 'parent', 'same');
INSERT INTO lookup_duplicate VALUES ('x', 'child', 'same');

CREATE FUNCTION pg_temp.check_overall_lookups() RETURNS void
LANGUAGE plpgsql SET sift.agg_force = on SET enable_memoize = off AS $$
DECLARE
  q text := pg_temp.rollup(true, overall_only => true);
  dup text := replace(q, 'AND COALESCE(scope_ids, ''{}''::int[]) = ''{}''::int[]', '');
  inherited text := regexp_replace(q, 'LEFT JOIN LATERAL \(.*?\) rm ON true',
    'LEFT JOIN lookup_unique rm ON rm.cat = it.src_cat');
  enabled bool;
  c record;
  items bigint;
BEGIN
  FOREACH enabled IN ARRAY ARRAY[false, true] LOOP
    PERFORM set_config('sift.enable_agg', enabled::text, true);
    FOR c IN SELECT * FROM (VALUES
      ('non-unique lookup', replace(dup, 'LIMIT 1', ''), 2048),
      ('lookup with limit two', replace(dup, 'LIMIT 1', 'LIMIT 2'), 2048),
      ('inherited lookup', inherited, 2048),
      ('lookup without children', replace(inherited, 'JOIN lookup_unique', 'JOIN ONLY lookup_unique'), 1536),
      ('volatile lookup', replace(q, 'WHERE mapped_cat IS NOT NULL',
        'WHERE nextval(''lookup_visits'') > 0 AND mapped_cat IS NOT NULL'), 1536),
      ('lookup used by filter', replace(q, 'FROM mapped_items bf', 'FROM mapped_items bf WHERE bf.cat IS NOT NULL'), 1024),
      ('lookup used by aggregate', replace(q, 'count(*) AS items_cnt', 'count(bf.cat) AS items_cnt'), 1024)
    ) cases(label, query, expected) LOOP
      PERFORM setval('lookup_visits', 1, false);
      EXECUTE 'SELECT sum(items_cnt) FROM (' || c.query || ') totals' INTO items;
      IF items IS DISTINCT FROM c.expected THEN
        RAISE EXCEPTION '% with sift.enable_agg = % returned % items, expected %', c.label, enabled, items, c.expected;
      END IF;
      IF c.label = 'volatile lookup' AND NOT (SELECT is_called FROM lookup_visits) THEN
        RAISE EXCEPTION 'volatile lookup with sift.enable_agg = % did not advance the sequence', enabled;
      END IF;
    END LOOP;
  END LOOP;
END $$;

CREATE FUNCTION pg_temp.check_foreign_lookups() RETURNS void LANGUAGE plpgsql AS $$
DECLARE
  enabled bool;
  dim text;
  q text;
BEGIN
  IF NOT EXISTS (SELECT FROM pg_available_extensions WHERE name = 'file_fdw') THEN
    RETURN;
  END IF;
  CREATE EXTENSION file_fdw;
  CREATE SERVER lookup_files FOREIGN DATA WRAPPER file_fdw;
  CREATE FOREIGN TABLE lookup_file (id int) SERVER lookup_files OPTIONS (program 'exit 1');
  CREATE TABLE lookup_parent (id int);
  CREATE FOREIGN TABLE lookup_child () INHERITS (lookup_parent) SERVER lookup_files OPTIONS (program 'exit 1');
  CREATE TABLE lookup_part_parent (id int) PARTITION BY RANGE (id);
  CREATE FOREIGN TABLE lookup_part PARTITION OF lookup_part_parent FOR VALUES FROM (1) TO (1000)
    SERVER lookup_files OPTIONS (program 'exit 1');

  FOREACH enabled IN ARRAY ARRAY[false, true] LOOP
    PERFORM set_config('sift.enable_agg', enabled::text, true);
    FOREACH dim IN ARRAY ARRAY['lookup_file', 'lookup_parent', 'lookup_part_parent'] LOOP
      FOREACH q IN ARRAY ARRAY[
        'SELECT count(*) FROM t_facts f LEFT JOIN LATERAL (SELECT 1 FROM %I d WHERE d.id = f.id LIMIT 1) d ON true',
        'WITH f AS MATERIALIZED (SELECT id FROM t_facts)
         SELECT a.n, b.n FROM (SELECT count(*) AS n FROM f) a
         FULL JOIN (SELECT count(*) AS n FROM %I) b ON true'
      ] LOOP
        BEGIN
          EXECUTE format(q, dim);
          RAISE EXCEPTION '% with sift.enable_agg = % did not raise 38000: %', dim, enabled, q;
        EXCEPTION WHEN SQLSTATE '38000' THEN
          NULL;
        END;
      END LOOP;
    END LOOP;
  END LOOP;

  DROP TABLE lookup_parent, lookup_part_parent CASCADE;
  DROP EXTENSION file_fdw CASCADE;
END $$;

DO $$ BEGIN
  PERFORM pg_temp.check_overall_lookups();
  PERFORM pg_temp.check_foreign_lookups();
END $$;

BEGIN;
DROP INDEX t_facts_col;
SET LOCAL sift.test_create_format1 = on;
CREATE INDEX t_facts_col ON t_facts USING sift_col
  (id, entity_id, event_date, deleted_at, doc, source_id, composition, metrics)
WITH (key_order = 'entity_id, event_date',
      paths = 'metrics.* float8, doc.mapped astext, doc.items[]{cat astext, sub astext, pol astext, score float8}',
      buckets = 'doc.items[].score: [6.0, 8.0]');
DO $$ BEGIN
  PERFORM pg_temp.check_overall_lookups();
  PERFORM pg_temp.check_foreign_lookups();
END $$;
ROLLBACK;
DROP SEQUENCE lookup_visits;
DROP TABLE lookup_duplicate, lookup_unique;

UPDATE t_facts
SET doc = jsonb_set(doc, '{items}', (doc->'items') || '[{"cat":"x","sub":null,"pol":"positive","score":8},{"cat":"x","sub":"a","pol":"positive"}]'::jsonb)
WHERE id = 6;
VACUUM (FREEZE, ANALYZE) t_facts;
REINDEX INDEX t_facts_col;
SELECT pg_temp.check_rollup('null lookup key and score', pg_temp.rollup(), false, 12);
SELECT pg_temp.check_rollup('including null score',
  replace(pg_temp.rollup(), 'WHERE it.score IS NOT NULL', 'WHERE true'), false, 12);

CREATE FUNCTION pg_temp.positives(q text) RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE
  n bigint;
BEGIN
  EXECUTE 'SELECT sum(pos_cnt) FROM (' || q || ') a WHERE cat = ''combined''' INTO n;
  RETURN n;
END $$;
SELECT pg_temp.positives(replace(pg_temp.rollup(), 'WHERE it.score IS NOT NULL', 'WHERE true')) -
       pg_temp.positives(pg_temp.rollup()) AS extra_positive;

BEGIN;
INSERT INTO t_lmap VALUES (6, 'a', 'missing', 'c', 'added', 'same', '{}');
SELECT pg_temp.check_rollup('transaction insert', pg_temp.rollup(), true);
ROLLBACK;
BEGIN;
UPDATE t_lmap SET mapped_sub = 'transaction' WHERE id = 1;
SELECT pg_temp.check_rollup('transaction update', pg_temp.rollup(), true);
ROLLBACK;
SELECT pg_temp.check_rollup('rolled back journals', pg_temp.rollup(), false);

INSERT INTO t_lmap VALUES (6, 'a', 'missing', 'c', 'added', 'same', '{}');
SELECT pg_temp.check_rollup('committed insert', pg_temp.rollup(), true);
REINDEX INDEX t_facts_col;
SELECT pg_temp.check_rollup('rebuilt after insert', pg_temp.rollup(), false);
UPDATE t_lmap SET mapped_sub = 'changed' WHERE id = 2;
SELECT pg_temp.check_rollup('committed update', pg_temp.rollup(), true);
REINDEX INDEX t_facts_col;
SELECT pg_temp.check_rollup('rebuilt after update', pg_temp.rollup(), false);
DELETE FROM t_lmap WHERE id = 6;
SELECT pg_temp.check_rollup('committed delete', pg_temp.rollup(), true);
REINDEX INDEX t_facts_col;
SELECT pg_temp.check_rollup('rebuilt after delete', pg_temp.rollup(), false);
UPDATE t_entities SET etype = 'b' WHERE entity_id = 2;
SELECT pg_temp.check_rollup('committed entity update', pg_temp.rollup(), true);
SELECT done FROM sift._test_f2_compact('t_facts_col', 1, NULL,
  (SELECT array_agg(part_gen ORDER BY part_gen) FROM sift.parts('t_facts_col')), false, true);
SELECT pg_temp.check_rollup('compacted after entity update', pg_temp.rollup(), false);

SELECT pg_temp.check_rollup('different lookup predicate',
  replace(pg_temp.rollup(), 'AND COALESCE(scope_ids, ''{}''::int[]) = ''{}''::int[]', 'AND scope_ids = ''{1}''::int[]'),
  true);

UPDATE t_facts
SET doc = '{"mapped":null,"items":[{"cat":"direct","sub":"same","pol":"neutral","score":8}]}'
WHERE id % 5 = 0;
VACUUM (FREEZE, ANALYZE) t_facts;
REINDEX INDEX t_facts_col;
SELECT pg_temp.check_rollup('mixed', pg_temp.rollup(), false);
SELECT pg_temp.check_rollup('partial month',
  replace(pg_temp.rollup(), '2025-01-01', '2025-02-15'), true, 4);
SELECT pg_temp.check_rollup('mapped element equality',
  replace(pg_temp.rollup(), 'WHERE mi.cat IS NOT NULL', 'WHERE mi.cat = ''direct'''), false);

CREATE FUNCTION pg_temp.row_rollup(dim text) RETURNS text LANGUAGE sql AS $$
  SELECT replace(replace(replace(replace(replace(replace(replace(pg_temp.rollup(),
    '2025-07-01'', ''2025-12-31', '2024-01-01'', ''2024-12-31'), '2025-06-30', '2025-12-31'),
    'bperiod, cat', format('bperiod, %I, cat', dim)),
    'bf.bperiod, NULL::text', format('bf.bperiod, bf.%I, NULL::text', dim)),
    'GROUP BY bf.id, bf.entity_id, bf.bperiod', format('GROUP BY bf.id, bf.entity_id, bf.bperiod, bf.%I', dim)),
    'ad.period,', format('ad.period, a.%I,', dim)),
    'GROUP BY a.cat, a.sub, ad.period', format('GROUP BY a.cat, a.sub, ad.period, a.%I', dim));
$$;
SELECT pg_temp.check_rollup('source grouping', pg_temp.row_rollup('source_id'), NULL, 3);
SELECT pg_temp.check_rollup('composition grouping', pg_temp.row_rollup('composition'), NULL, 3);
SELECT pg_temp.check_rollup('month grouping', pg_temp.row_rollup('month'), false);
SELECT pg_temp.check_rollup('lateral rescans',
  'SELECT a.* FROM generate_series(0, 3) g CROSS JOIN LATERAL
     (SELECT r.* FROM (' ||
     pg_temp.rollup() ||
     ') r OFFSET g % 2) a', false, 3, 4);

CREATE FUNCTION pg_temp.query_state(q text, enabled bool)
RETURNS text LANGUAGE plpgsql AS $$
BEGIN
  PERFORM set_config('sift.enable_agg', enabled::text, true);
  EXECUTE q;
  RETURN '00000';
EXCEPTION WHEN division_by_zero OR invalid_parameter_value OR invalid_text_representation OR numeric_value_out_of_range THEN
  RETURN SQLSTATE;
END $$;

BEGIN;
SET LOCAL sift.agg_force = on;
CREATE TEMP TABLE raise_facts (id int, entity_id int, divisor int, score float8, tag text);
INSERT INTO raise_facts
SELECT g, 1 + g % 3, CASE WHEN g = 1 THEN 0 ELSE 1 END,
       CASE WHEN g = 1 THEN 0.0 WHEN g = 2 THEN 1e308 ELSE 1.0 END,
       CASE WHEN g <= 2 THEN '1' ELSE 'bad' END
FROM generate_series(1, 1024) g;
CREATE TEMP TABLE raise_metrics (k text, metrics jsonb);
INSERT INTO raise_metrics
SELECT (g % 256)::text, '{"m":"bad"}'::jsonb FROM generate_series(1, 1024) g;
CREATE TEMP TABLE raise_other (divisor int);
INSERT INTO raise_other SELECT divisor FROM raise_facts;
ANALYZE raise_facts, raise_metrics, raise_other;
CREATE TEMP TABLE dual_raising_cases AS
SELECT n, label, format($query$
  WITH periods AS (VALUES ('cur'), ('prev')),
  all_dates AS (SELECT column1 AS period FROM periods),
  shared_c AS MATERIALIZED (SELECT id, entity_id, divisor FROM raise_facts),
  arms AS (%s),
  ratings AS (%s)
  SELECT a.entity_id, a.cnt, r.k, r.avg_m FROM arms a FULL JOIN ratings r ON a.p = r.bperiod
$query$, arms, coalesce(ratings, $ratings$
    SELECT coalesce(g.k, 'overall') AS k, ad.period AS bperiod, g.avg_m
    FROM all_dates ad
    LEFT JOIN (SELECT k, 'cur'::text AS bperiod, avg((metrics->>'m')::float8) AS avg_m FROM raise_metrics GROUP BY 1, 2) g
      ON ad.period = g.bperiod
$ratings$)) AS q
FROM (VALUES
  (1, 'grouped aggregate argument', $$SELECT entity_id, 'cur'::text AS p, sum(1 / divisor) AS cnt FROM shared_c GROUP BY 1
    UNION ALL SELECT NULL::int, 'prev'::text, count(*) FROM shared_c$$, NULL),
  (2, 'aggregate result', $$SELECT entity_id, 'cur'::text AS p, (1 / min(divisor))::bigint AS cnt FROM shared_c GROUP BY 1
    UNION ALL SELECT NULL::int, 'prev'::text, count(*) FROM shared_c$$, NULL),
  (3, 'aggregate result with grouping key', $$SELECT entity_id, 'cur'::text AS p, (1 / (min(divisor) + entity_id - 2))::bigint AS cnt
    FROM shared_c GROUP BY 1 UNION ALL SELECT NULL::int, 'prev'::text, count(*) FROM shared_c$$, NULL),
  (4, 'aggregate result in HAVING', $$SELECT entity_id, 'cur'::text AS p, count(*) AS cnt FROM shared_c GROUP BY 1
    HAVING 1 / min(divisor) > 0 UNION ALL SELECT NULL::int, 'prev'::text, count(*) FROM shared_c$$, NULL),
  (5, 'ungrouped aggregate argument', $$SELECT NULL::int AS entity_id, 'cur'::text AS p, sum(1 / divisor) AS cnt FROM shared_c$$,
    $$SELECT 'overall'::text AS k, min(k) AS bperiod, avg((metrics->>'m')::float8) AS avg_m FROM raise_metrics$$),
  (6, 'raising UNION ALL sibling', $$SELECT entity_id, 'cur'::text AS p, count(*) AS cnt FROM shared_c GROUP BY 1
    UNION ALL SELECT NULL::int, 'prev'::text, sum(1 / divisor) FROM raise_other$$, NULL)
) AS cases(n, label, arms, ratings)
UNION ALL
SELECT 7, 'where_raises float aggregate result', $query$
  WITH shared_c AS MATERIALIZED (SELECT id, entity_id, score FROM raise_facts WHERE tag::int > 0)
  SELECT entity_id, (1 / avg(score))::bigint AS cnt FROM shared_c WHERE id = 1 GROUP BY 1
  UNION ALL
  SELECT NULL::int, count(*) FROM shared_c
$query$
UNION ALL
SELECT 8, 'where_raises count division', $query$
  WITH shared_c AS MATERIALIZED (SELECT id, entity_id, score FROM raise_facts WHERE tag::int > 0)
  SELECT NULL::int, (1 / count(*))::bigint AS cnt FROM shared_c WHERE id < 0
  UNION ALL
  SELECT NULL::int, count(*) FROM shared_c
$query$
UNION ALL
SELECT 9, 'where_raises float8 division', $query$
  WITH shared_c AS MATERIALIZED (SELECT id, entity_id, score FROM raise_facts WHERE tag::int > 0)
  SELECT entity_id, (1.0 / avg(score))::bigint AS cnt FROM shared_c WHERE id = 1 GROUP BY 1
  UNION ALL
  SELECT NULL::int, count(*) FROM shared_c
$query$
UNION ALL
SELECT 10, 'where_raises float8 overflow', $query$
  WITH shared_c AS MATERIALIZED (SELECT id, entity_id, score FROM raise_facts WHERE tag::int > 0)
  SELECT entity_id, (avg(score) + 1e308)::float8 AS cnt FROM shared_c WHERE id = 2 GROUP BY 1
  UNION ALL
  SELECT NULL::int, count(*)::float8 FROM shared_c
$query$
UNION ALL
SELECT 11, 'where_raises float8 int cast', $query$
  WITH shared_c AS MATERIALIZED (SELECT id, entity_id, score FROM raise_facts WHERE tag::int > 0)
  SELECT entity_id, avg(score)::int::bigint AS cnt FROM shared_c WHERE id = 2 GROUP BY 1
  UNION ALL
  SELECT NULL::int, count(*) FROM shared_c
$query$
UNION ALL
SELECT 12, 'where_raises float8 HAVING', $query$
  WITH shared_c AS MATERIALIZED (SELECT id, entity_id, score FROM raise_facts WHERE tag::int > 0)
  SELECT entity_id, count(*) AS cnt FROM shared_c WHERE id = 1 GROUP BY 1 HAVING 1 / avg(score) > 0
  UNION ALL
  SELECT NULL::int, count(*) FROM shared_c
$query$;
CREATE INDEX raise_facts_col ON raise_facts USING sift_col (id, entity_id, divisor, score, tag);
SELECT 'F2' AS format, label, pg_temp.query_state(q, false) AS postgres, pg_temp.query_state(q, true) AS sift
FROM dual_raising_cases ORDER BY n;
DROP INDEX raise_facts_col;
SET LOCAL sift.test_create_format1 = on;
CREATE INDEX raise_facts_col ON raise_facts USING sift_col (id, entity_id, divisor, score, tag);
SELECT 'F1' AS format, label, pg_temp.query_state(q, false) AS postgres, pg_temp.query_state(q, true) AS sift
FROM dual_raising_cases ORDER BY n;
ROLLBACK;

SELECT replace(replace(pg_temp.rollup(true, true, rating_spine => true), 'k, CAST(v AS float8)',
  '''k''::text AS k, CAST(metrics ->> ''k'' AS float8)'),
  ' JOIN LATERAL jsonb_each_text(metrics) r(k, v) ON true', '') AS fixed_metric \gset
SELECT pg_temp.check_rollup('fixed metric key with ratings spine', :'fixed_metric', false, 12);
SELECT replace(:'fixed_metric', 'metrics ->> ''k''',
  $$(metrics || '{"k":"invalid"}'::jsonb) ->> 'k'$$) AS bad_metric \gset
SELECT pg_temp.query_state(:'bad_metric', false) AS postgres, pg_temp.query_state(:'bad_metric', true) AS sift;
SELECT pg_temp.check_rollup('empty ratings spine with invalid metric',
  replace(:'bad_metric', 'FROM all_dates ad LEFT JOIN (',
          'FROM (SELECT period FROM all_dates WHERE false) ad LEFT JOIN ('),
  true, min_loops => 0);

INSERT INTO t_lmap (id, etype, cat, sub, mapped_cat, mapped_sub)
SELECT i + 100, 'z', i::text, 'pad', 'pad', 'pad' FROM generate_series(1, 50000) i;
VACUUM (FREEZE, ANALYZE) t_lmap;
REINDEX INDEX t_facts_col;

BEGIN;
SET LOCAL seq_page_cost = 100;
SET LOCAL sift.agg_force = on;
SET LOCAL enable_memoize = off;
SELECT pg_temp.check_rollup('parameterized lookup with unnest keys', pg_temp.rollup(), false, 12);
SELECT label, pg_temp.query_state(q, false) AS postgres, pg_temp.query_state(q, true) AS sift
FROM (VALUES
  (1, 'lookup qual', '1 / bad_div > 0'),
  (2, 'lookup InitPlan', 'bad_div = (SELECT 1 / bad_div FROM t_lmap WHERE id = 1)')
) AS cases(n, label, qual)
CROSS JOIN LATERAL (SELECT replace(pg_temp.rollup(), 'WHERE mapped_cat IS NOT NULL', 'WHERE mapped_cat IS NOT NULL AND ' || qual) AS q) p
ORDER BY n;

WITH overall(q) AS (VALUES (pg_temp.rollup(true, overall_only => true))),
cases(n, label, qual, q) AS (
  SELECT 1, 'unused lookup qual', '1 / bad_div > 0', q FROM overall
  UNION ALL
  SELECT 2, 'unused lookup InitPlan', 'bf.divisor > 0',
    replace(q, 'f.metrics', '(SELECT 1 / bad_div FROM t_lmap WHERE id = 1) AS divisor')
  FROM overall
)
SELECT label, materialization,
  pg_temp.query_state(probe, false) AS postgres, pg_temp.query_state(probe, true) AS sift
FROM cases CROSS JOIN (VALUES ('AS MATERIALIZED'), ('AS NOT MATERIALIZED')) m(materialization)
CROSS JOIN LATERAL (
  SELECT replace(replace(q, 'AS MATERIALIZED', materialization),
                 'WHERE mapped_cat IS NOT NULL', 'WHERE mapped_cat IS NOT NULL AND ' || qual) AS probe
) p
ORDER BY n, materialization;

DO $$
DECLARE
  c record;
  q text := pg_temp.rollup();
  sealed bool;
  enabled bool;
  actual text;
BEGIN
  FOR c IN SELECT * FROM (VALUES
    (1, '{}'::jsonb, '22023'),
    (1, 'null'::jsonb, '22023'),
    (1, '[null]'::jsonb, '22023'),
    (1, '[{"cat":"x","sub":"a","score":"invalid"}]'::jsonb, '22P02'),
    (2, '{}'::jsonb, '00000')
  ) AS cases(id, items, expected) LOOP
    BEGIN
      UPDATE t_facts SET doc = jsonb_set(doc, '{items}', c.items) WHERE id = c.id;
      FOREACH sealed IN ARRAY ARRAY[false, true] LOOP
        IF sealed THEN
          REINDEX INDEX t_facts_col;
        END IF;
        FOREACH enabled IN ARRAY ARRAY[false, true] LOOP
          actual := pg_temp.query_state(q, enabled);
          IF actual <> c.expected THEN
            RAISE EXCEPTION 'recordset returned SQLSTATE %, expected % (agg %, sealed %, id %, items %)',
              actual, c.expected, enabled, sealed, c.id, c.items;
          END IF;
        END LOOP;
      END LOOP;
      RAISE SQLSTATE 'ZX001';
    EXCEPTION WHEN SQLSTATE 'ZX001' THEN
      NULL;
    END;
  END LOOP;
END $$;

SAVEPOINT duplicate_key;
INSERT INTO t_lmap
SELECT 6, etype, cat, sub, mapped_cat, mapped_sub, scope_ids, bad_div FROM t_lmap WHERE id = 1;
REINDEX INDEX t_facts_col;
SELECT pg_temp.check_rollup('parameterized duplicate lookup key', pg_temp.rollup(), true);
ROLLBACK TO duplicate_key;
COMMIT;

SELECT count(*) AS errors FROM sift.check('t_facts_col');

DROP INDEX t_facts_col;
INSERT INTO t_facts
SELECT id + 768 * g, entity_id, event_date, deleted_at, doc, source_id, composition
FROM t_facts CROSS JOIN generate_series(1, 5) g;
VACUUM (FREEZE, ANALYZE) t_facts;
CREATE INDEX t_lmap_parallel_partial ON t_lmap (etype, cat, sub) WHERE mapped_cat IS NOT NULL;
CREATE INDEX t_lmap_parallel_expression ON t_lmap (etype, lower(cat));
ALTER TABLE t_facts SET (parallel_workers = 2);
SET maintenance_work_mem = '1MB';
SET min_parallel_table_scan_size = 0;
SET max_parallel_maintenance_workers = 2;
SELECT format($ddl$ON t_facts USING sift_col (id, entity_id, event_date, doc)
  WITH (key_order = 'entity_id, id', paths = 'doc.mapped astext, doc.items[]{cat astext, sub astext, pol astext, score float8}',
        preagg = 'basic', buckets = 'doc.items[].score: [6, 8]', list_lookup = %L)$ddl$, :'lookup') AS index_options \gset

CREATE FUNCTION pg_temp.check_parallel(idx regclass, label text) RETURNS text LANGUAGE plpgsql AS $$
BEGIN
  IF current_setting('sift.test_par_workers')::int <> 2 OR (SELECT count(*) FROM sift.parts(idx)) < 2 THEN
    RAISE EXCEPTION '% did not build with two workers and multiple parts', label;
  END IF;
  RETURN pg_temp.check_parts(idx, label);
END $$;

CREATE FUNCTION pg_temp.derived(regclass)
RETURNS TABLE(cat text, facts bigint, sum_of_avgs double precision, bins int[], current boolean, has_enum boolean)
AS '$libdir/pg_sift', 'sift_test_derived_list' LANGUAGE C STRICT;

BEGIN;
UPDATE t_entities SET etype = 'b' WHERE entity_id = 1;
UPDATE t_lmap SET mapped_cat = 'updated' WHERE id = 5;
SET sift.test_par_workers = 0;
CREATE INDEX t_facts_col :index_options;
SELECT pg_temp.check_parallel('t_facts_col', 'parallel create after dimension writes');
SELECT coalesce(sum(facts) FILTER (WHERE cat = 'updated'), 0) =
  (SELECT count(*) FROM t_facts WHERE NOT jsonb_exists(doc, 'mapped')) AS own_updates_visible
FROM pg_temp.derived('t_facts_col');
COMMIT;

SET sift.test_par_workers = 0;
REINDEX INDEX t_facts_col;
SELECT pg_temp.check_parallel('t_facts_col', 'parallel reindex');
DROP INDEX t_facts_col;

SET sift.test_par_workers = 0;
CREATE INDEX CONCURRENTLY t_facts_col :index_options;
SELECT pg_temp.check_parallel('t_facts_col', 'parallel concurrent create');

DROP TABLE t_facts, t_group_members, t_entities, t_lmap;
DROP EXTENSION pg_sift_test;
