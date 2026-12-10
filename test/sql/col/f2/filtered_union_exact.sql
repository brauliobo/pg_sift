-- Verify exact/bounded filtered multi-period UNION ALL pushdown across all 12 API shapes
-- (ratings, sentiment, rpi) x (rating=10, sent_cat, sent_cat+pol, polarity=neg), on both
-- standalone sift_col and partial (WHERE deleted_at IS NULL) + sift_preagg layouts, with
-- zero reviews table scans, dirty-tail DML parity, and strict div0 / 22P02 error parity.
-- requires: build col
\pset format unaligned
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET sift.agg_force = on;
SET enable_memoize = off;
SET enable_nestloop = off;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET sift.test_limits = 'f2_granule_rows=64';
\ir test/common/sql/agg/base.sql
\ir test/common/sql/agg/same.sql

CREATE TABLE fu_props (id int PRIMARY KEY, name text NOT NULL, type text NOT NULL);
CREATE TABLE fu_gp (property_id int NOT NULL, group_id int NOT NULL, deleted_at timestamp);
CREATE TABLE fu_rmap (source_id int NOT NULL, source_rating text NOT NULL, mapped_category text NOT NULL, mapped_subrating text);
CREATE TABLE fu_smap (id int PRIMARY KEY, property_type text NOT NULL, category text NOT NULL, subrating text, mapped_category text, mapped_subrating text, subscription_ids int[]);
CREATE TABLE fu_reviews (
  id int PRIMARY KEY,
  property_id int NOT NULL,
  source_id int NOT NULL,
  review_date date NOT NULL,
  deleted_at timestamp,
  ratings jsonb,
  sentiment jsonb
) WITH (autovacuum_enabled = false);

INSERT INTO fu_props VALUES (1, 'Alpha', 'hotel'), (2, 'Beta', 'hostel'), (3, 'Gamma', 'hotel');
INSERT INTO fu_gp VALUES (1, 10, NULL), (2, 10, NULL), (3, 99, NULL);
INSERT INTO fu_rmap VALUES (1, 'clean', 'rooms', 'clean'), (1, 'food', 'food_drink', NULL);
INSERT INTO fu_smap VALUES
  (1, 'hotel', 'dining', 'breakfast', 'food_drink', 'breakfast', NULL),
  (2, 'hostel', 'dining', 'breakfast', 'food_drink', 'breakfast', '{}'),
  (3, 'hotel', 'noise', 'street', 'rooms', 'quietness', '{7}'),
  (4, 'hotel', 'bad_null', 'none', NULL, NULL, NULL);

INSERT INTO fu_reviews
SELECT
  i,
  1 + (i % 3),
  1 + (i % 2),
  CASE WHEN i % 2 = 0 THEN date '2025-07-01' + (i % 120) ELSE date '2024-07-01' + (i % 120) END,
  CASE WHEN i % 29 = 0 THEN timestamp '2025-08-01 00:00:00' ELSE NULL END,
  jsonb_build_object(
    'overall', CASE WHEN i % 5 = 0 THEN 10 ELSE 7 + (i % 4) END,
    'clean', 6 + (i % 5),
    'food', 5 + (i % 6)
  ),
  jsonb_build_object(
    'mapped', CASE WHEN i % 7 = 0 THEN true ELSE NULL END,
    'opinions', jsonb_build_array(
      jsonb_build_object(
        'category', CASE WHEN i % 7 = 0 THEN 'food_drink' ELSE 'dining' END,
        'subrating', 'breakfast',
        'polarity', CASE WHEN i % 3 = 0 THEN 'negative' WHEN i % 3 = 1 THEN 'positive' ELSE 'neutral' END,
        'score', 5.0 + (i % 6)
      ),
      jsonb_build_object(
        'category', 'noise',
        'subrating', 'street',
        'polarity', 'negative',
        'score', 4.0 + (i % 5)
      )
    )
  )
FROM generate_series(1, 384) i;

UPDATE fu_reviews SET sentiment = sentiment - 'mapped' WHERE id % 7 <> 0;
CREATE UNIQUE INDEX fu_gp_active_pairs ON fu_gp (group_id, property_id) WHERE deleted_at IS NULL;
CREATE INDEX fu_props_col ON fu_props USING sift_col (id, name, type) WITH (track_changes = id);
CREATE INDEX fu_smap_col ON fu_smap USING sift_col (id, subscription_ids, property_type, category, subrating, mapped_category, mapped_subrating) WITH (track_changes = id);
CREATE INDEX fu_reviews_col ON fu_reviews USING sift_col (id, property_id, source_id, review_date, deleted_at, ratings, sentiment)
WITH (
  key_order = 'property_id, review_date',
  paths = 'ratings.* float8, sentiment.mapped astext, sentiment.opinions[]{category text, subrating text, polarity text, score float8}',
  list_lookup = 'sentiment.opinions: property_id -> fu_props(id, type) | fu_smap(property_type, category=category, subrating=subrating) -> (mapped_category, mapped_subrating) where COALESCE(subscription_ids, ''{}''::integer[]) = ''{}''::integer[] AND mapped_category IS NOT NULL bypass sentiment.mapped',
  scope = 'group_id: property_id -> fu_gp(property_id, group_id) using fu_gp_active_pairs max_multiplicity(3)'
);
VACUUM (FREEZE, ANALYZE) fu_props, fu_gp, fu_rmap, fu_smap, fu_reviews;

CREATE FUNCTION zero_rev_scans(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE l text; n int := 0;
BEGIN
  PERFORM set_config('sift.enable_agg', 'on', true);
  FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
    IF l ~ ' on fu_reviews( |$)' THEN
      n := n + 1;
    END IF;
  END LOOP;
  RETURN n = 0;
END $$;

CREATE FUNCTION fu_sql(kind text, filt text, overlap bool DEFAULT false) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
  p2_lo date := CASE WHEN overlap THEN date '2025-05-01' ELSE date '2024-07-01' END;
  mapped_lat text := $m$
    LEFT JOIN LATERAL (
      SELECT mapped_category, mapped_subrating FROM fu_smap m
      WHERE coalesce(m.subscription_ids, '{}'::int[]) = '{}'::int[]
        AND m.mapped_category IS NOT NULL
        AND m.property_type = %s
        AND m.category = op.source_category
        AND m.subrating = op.source_subrating
        AND NOT jsonb_exists(r.sentiment, 'mapped')
      LIMIT 1
    ) raw_map ON true
  $m$;
  opinions_join text;
  filt_expr text;
  rev_cte text;
BEGIN
  opinions_join := format($o$
    SELECT
      CASE WHEN jsonb_exists(r.sentiment, 'mapped') THEN op.source_category ELSE raw_map.mapped_category END AS category,
      CASE WHEN jsonb_exists(r.sentiment, 'mapped') THEN op.source_subrating ELSE raw_map.mapped_subrating END AS subrating,
      op.polarity, op.score
    FROM LATERAL (
      SELECT category AS source_category, subrating AS source_subrating, polarity, score
      FROM jsonb_to_recordset(r.sentiment['opinions']) AS x(category text, subrating text, polarity text, score float8)
      WHERE score IS NOT NULL
    ) op %s
  $o$, format(mapped_lat, 'p.type'));

  filt_expr := CASE filt
    WHEN 'rating10' THEN $f$(CAST(r.ratings ->> 'overall' AS float8) = 10)$f$
    WHEN 'sent_cat' THEN format($f$EXISTS (SELECT 1 FROM LATERAL (%s) mo WHERE mo.category IN ('food_drink'))$f$, opinions_join)
    WHEN 'sent_cat_pol' THEN format($f$EXISTS (SELECT 1 FROM LATERAL (%s) mo WHERE mo.category IN ('food_drink') AND mo.polarity IN ('negative'))$f$, opinions_join)
    WHEN 'polarity_neg' THEN $f$EXISTS (SELECT 1 FROM jsonb_to_recordset(r.sentiment['opinions']) AS x(category text, subrating text, polarity text, score float8) WHERE x.score IS NOT NULL AND x.polarity IN ('negative'))$f$
  END;

  rev_cte := format($r$
    WITH props AS MATERIALIZED (
      SELECT p.*, jsonb_build_object('id', p.id, 'name', p.name) AS perset
      FROM fu_props p WHERE p.id IN (SELECT property_id FROM fu_gp WHERE deleted_at IS NULL AND group_id = 10)
    ),
    periods AS (
      SELECT * FROM (VALUES ('current', '2025-07-01'::date, '2026-06-30'::date), ('current-1', %L::date, '2025-06-30'::date)) v(period, lo, hi)
    ),
    all_dates AS (SELECT period FROM periods),
    reviews AS (
      SELECT r.id, r.property_id, r.source_id, r.ratings, r.sentiment, 'current'::text AS bucket_period, p.type AS property_type
      FROM fu_reviews r INNER JOIN props p ON p.id = r.property_id
      WHERE r.deleted_at IS NULL AND r.review_date >= '2025-07-01' AND r.review_date <= '2026-06-30' AND %s
      UNION ALL
      SELECT r.id, r.property_id, r.source_id, r.ratings, r.sentiment, 'current-1'::text AS bucket_period, p.type AS property_type
      FROM fu_reviews r INNER JOIN props p ON p.id = r.property_id
      WHERE r.deleted_at IS NULL AND r.review_date >= %L AND r.review_date <= '2025-06-30' AND %s
    )
  $r$, p2_lo, filt_expr, p2_lo, filt_expr);

  IF kind = 'ratings' THEN
    RETURN rev_cte || $q$,
      parsed_ratings AS (
        SELECT r.id, r.property_id, r.bucket_period AS period,
          coalesce(rm.mapped_category, split_part(k.key, '_', 1)) AS category,
          coalesce(rm.mapped_subrating, nullif(split_part(k.key, '_', 2), '')) AS subrating,
          CAST(k.value #>> '{}' AS float8) AS rating_value
        FROM reviews r
        CROSS JOIN LATERAL jsonb_each(r.ratings) AS k(key, value)
        LEFT JOIN fu_rmap rm ON rm.source_id = r.source_id AND rm.source_rating = k.key
      ),
      grouped AS (
        SELECT coalesce(a.category, 'overall') AS category, a.subrating, d.period,
          a.val, coalesce(a.rc, 0) AS reviews_count, a.nps
        FROM all_dates d
        LEFT JOIN (
          SELECT coalesce(category, 'overall') AS category, subrating, period,
            round(avg(rating_value)::numeric, 6) AS val,
            coalesce(count(DISTINCT id), 0) AS rc,
            json_build_object('v', round((100 * ((count(DISTINCT id) FILTER (WHERE rating_value >= 8.0)::float8 / nullif(count(DISTINCT id), 0)) - (count(DISTINCT id) FILTER (WHERE rating_value < 6.0)::float8 / nullif(count(DISTINCT id), 0))))::numeric, 6)) AS nps
          FROM parsed_ratings GROUP BY category, subrating, period
        ) a ON d.period = a.period
      )
      SELECT category, subrating, period, val, reviews_count, nps::text FROM grouped ORDER BY (category = 'overall') DESC, category, subrating NULLS FIRST, period
    $q$;
  END IF;

  IF kind = 'sentiment' THEN
    RETURN rev_cte || format($q$,
      mapped_opinion_rows AS MATERIALIZED (
        SELECT r.id, r.property_id, r.bucket_period, mo.category, mo.subrating, mo.polarity, mo.score
        FROM reviews r
        INNER JOIN LATERAL (%s) mo ON true
      ),
      mapped_sentiment AS (
        SELECT id, property_id, bucket_period, category, subrating, avg(score) AS score,
          count(id) FILTER (WHERE polarity = 'positive') AS positive_count, count(id) AS opinions_count
        FROM mapped_opinion_rows WHERE category IS NOT NULL GROUP BY id, property_id, bucket_period, category, subrating
        UNION ALL
        SELECT id, property_id, bucket_period, category, NULL::text, avg(score),
          count(id) FILTER (WHERE polarity = 'positive'), count(id)
        FROM mapped_opinion_rows WHERE category IS NOT NULL GROUP BY id, property_id, bucket_period, category
        UNION ALL
        SELECT id, property_id, bucket_period, NULL::text, NULL::text, avg(score),
          count(id) FILTER (WHERE polarity = 'positive'), count(id)
        FROM mapped_opinion_rows GROUP BY id, property_id, bucket_period
      ),
      sentiment AS (
        SELECT coalesce(category, 'overall') AS category, subrating, d.period,
          round(avg(score)::numeric, 6) AS val, CAST(sum(positive_count) AS int) AS pos,
          coalesce(count(DISTINCT id), 0) AS reviews_count
        FROM all_dates d LEFT JOIN mapped_sentiment r ON d.period = r.bucket_period
        GROUP BY category, subrating, d.period
      )
      SELECT category, subrating, period, val, pos, reviews_count FROM sentiment ORDER BY (category = 'overall') DESC, category, subrating NULLS FIRST, period
    $q$, replace(opinions_join, 'p.type', 'r.property_type'));
  END IF;

  RETURN rev_cte || format($q$,
    mapped_opinion_rows AS MATERIALIZED (
      SELECT r.id, r.property_id, r.bucket_period, mo.category, mo.subrating, mo.polarity, mo.score
      FROM reviews r
      INNER JOIN LATERAL (%s) mo ON true
    ),
    mapped_sentiment AS (
      SELECT id, property_id, bucket_period, category, subrating, avg(score) AS score,
        count(id) FILTER (WHERE polarity = 'positive') AS positive_count, count(id) AS opinions_count
      FROM mapped_opinion_rows WHERE category IS NOT NULL GROUP BY id, property_id, bucket_period, category, subrating
      UNION ALL
      SELECT id, property_id, bucket_period, category, NULL::text, avg(score),
        count(id) FILTER (WHERE polarity = 'positive'), count(id)
      FROM mapped_opinion_rows WHERE category IS NOT NULL GROUP BY id, property_id, bucket_period, category
      UNION ALL
      SELECT id, property_id, bucket_period, NULL::text, NULL::text, avg(score),
        count(id) FILTER (WHERE polarity = 'positive'), count(id)
      FROM mapped_opinion_rows GROUP BY id, property_id, bucket_period
    ),
    sentiment AS (
      SELECT coalesce(category, 'overall') AS category, subrating, d.period,
        avg(score) AS value, CAST(sum(positive_count) AS int) AS positive_count,
        coalesce(count(DISTINCT id), 0) AS reviews_count, count(DISTINCT property_id) AS properties_count,
        json_build_object('value', (100 * ((count(DISTINCT id) FILTER (WHERE score >= 8.0)::float8 / nullif(count(DISTINCT id), 0)) - (count(DISTINCT id) FILTER (WHERE score < 6.0)::float8 / nullif(count(DISTINCT id), 0))))) AS nps
      FROM all_dates d LEFT JOIN mapped_sentiment r ON d.period = r.bucket_period
      GROUP BY category, subrating, d.period
    ),
    parsed_ratings AS (
      SELECT r.id, r.property_id, r.bucket_period AS period,
        coalesce(rm.mapped_category, split_part(k.key, '_', 1)) AS category,
        coalesce(rm.mapped_subrating, nullif(split_part(k.key, '_', 2), '')) AS subrating,
        CAST(k.value #>> '{}' AS float8) AS rating_value
      FROM reviews r
      CROSS JOIN LATERAL jsonb_each(r.ratings) AS k(key, value)
      LEFT JOIN fu_rmap rm ON rm.source_id = r.source_id AND rm.source_rating = k.key
    ),
    ratings AS (
      SELECT coalesce(a.category, 'overall') AS category, a.subrating, d.period,
        a.value, coalesce(a.reviews_count, 0) AS reviews_count, coalesce(a.properties_count, 0) AS properties_count,
        coalesce(a.nps, json_build_object('value', CAST(NULL AS float8))) AS nps
      FROM all_dates d LEFT JOIN (
        SELECT coalesce(category, 'overall') AS category, subrating, period,
          avg(rating_value) AS value, coalesce(count(DISTINCT id), 0) AS reviews_count, count(DISTINCT property_id) AS properties_count,
          json_build_object('value', (100 * ((count(DISTINCT id) FILTER (WHERE rating_value >= 8.0)::float8 / nullif(count(DISTINCT id), 0)) - (count(DISTINCT id) FILTER (WHERE rating_value < 6.0)::float8 / nullif(count(DISTINCT id), 0))))) AS nps
        FROM parsed_ratings GROUP BY category, subrating, period
      ) a ON d.period = a.period
    ),
    grouped AS (
      SELECT coalesce(s.category, r.category) AS category, coalesce(s.subrating, r.subrating) AS subrating,
        coalesce(s.period, r.period) AS period,
        coalesce(((coalesce(s.value * s.reviews_count, 0) + coalesce(r.value * r.reviews_count, 0)) / nullif(coalesce(s.reviews_count, 0) + coalesce(r.reviews_count, 0), 0)), s.value, r.value) AS value,
        coalesce(r.reviews_count, s.reviews_count) AS reviews_count,
        s.value AS sentiment_value, s.reviews_count AS sentiment_reviews_count,
        r.value AS ratings_value, r.reviews_count AS ratings_reviews_count,
        s AS sentiment_rec, r AS ratings_rec
      FROM sentiment s FULL JOIN ratings r ON s.category = r.category AND coalesce(s.subrating, '') = coalesce(r.subrating, '') AND (s.subrating IS NULL) = (r.subrating IS NULL) AND s.period = r.period
    ),
    rpi_trended AS (
      SELECT w.*, json_build_object('change', round((100 * ((w.value / nullif(w._lag_value, 0)) - 1))::numeric, 6)) AS sentiment_trend
      FROM (SELECT g.*, lag(g.value, 1) OVER (PARTITION BY g.category, g.subrating ORDER BY g.period DESC) AS _lag_value FROM grouped g) w
      WHERE w.period = 'current'
    ),
    trended AS (
      SELECT rt.category, rt.subrating, round(rt.value::numeric, 6) AS val, rt.reviews_count,
        CASE WHEN (rt.sentiment_rec).value IS NOT NULL THEN CAST(jsonb_build_object('cat', (rt.sentiment_rec).category, 'nps', (rt.sentiment_rec).nps, 'trend', CAST(rt.sentiment_trend AS jsonb)) AS json) END AS sentiment
      FROM rpi_trended rt
    )
    SELECT category, subrating, val, reviews_count, sentiment::text FROM trended ORDER BY (category = 'overall') DESC, category, subrating NULLS FIRST
  $q$, replace(opinions_join, 'p.type', 'r.property_type'));
END $$;

-- 1. Standalone sift_col: all 12 shapes (zero reviews scans + parity + Sift pushdown)
SELECT kind, filt,
       zero_rev_scans(fu_sql(kind, filt)) AS zero_scans,
       pushed(fu_sql(kind, filt)) AS sift_pushed,
       same(fu_sql(kind, filt)) AS parity
FROM unnest(ARRAY['ratings', 'sentiment', 'rpi']) kind
CROSS JOIN unnest(ARRAY['rating10', 'sent_cat', 'sent_cat_pol', 'polarity_neg']) filt
ORDER BY kind, filt;

-- 2. Partial index (WHERE deleted_at IS NULL) + decoupled layout: all 12 shapes
DROP INDEX fu_reviews_col;
CREATE INDEX fu_reviews_partial ON fu_reviews USING sift_col (id, property_id, source_id, review_date, ratings, sentiment)
WITH (
  key_order = 'property_id, review_date',
  paths = 'ratings.* float8, sentiment.mapped astext, sentiment.opinions[]{category text, subrating text, polarity text, score float8}',
  list_lookup = 'sentiment.opinions: property_id -> fu_props(id, type) | fu_smap(property_type, category=category, subrating=subrating) -> (mapped_category, mapped_subrating) where COALESCE(subscription_ids, ''{}''::integer[]) = ''{}''::integer[] AND mapped_category IS NOT NULL bypass sentiment.mapped',
  scope = 'group_id: property_id -> fu_gp(property_id, group_id) using fu_gp_active_pairs max_multiplicity(3)'
)
WHERE (deleted_at IS NULL);
VACUUM (FREEZE, ANALYZE) fu_reviews;

SELECT kind, filt,
       zero_rev_scans(fu_sql(kind, filt)) AS zero_scans,
       pushed(fu_sql(kind, filt)) AS sift_pushed,
       same(fu_sql(kind, filt)) AS parity
FROM unnest(ARRAY['ratings', 'sentiment', 'rpi']) kind
CROSS JOIN unnest(ARRAY['rating10', 'sent_cat', 'sent_cat_pol', 'polarity_neg']) filt
ORDER BY kind, filt;

-- 3. Dirty tail DML (duplicate opinions, key-presence bypass, missing/scoped mappings, deleted rows, NULLs, out-of-group property) + overlapping periods
INSERT INTO fu_reviews VALUES
  (1001, 1, 1, '2025-07-15', NULL, '{"overall": 10, "clean": 10}', '{"mapped": false, "opinions": [{"category": "food_drink", "subrating": "breakfast", "polarity": "negative", "score": 9.0}, {"category": "food_drink", "subrating": "breakfast", "polarity": "negative", "score": 9.0}]}'),
  (1002, 2, 2, '2025-05-15', NULL, '{"overall": 10}', '{"opinions": [{"category": "dining", "subrating": "breakfast", "polarity": "negative", "score": 8.0}]}'),
  (1003, 1, 1, '2024-08-15', NULL, NULL, NULL),
  (1004, 3, 1, '2025-07-20', NULL, '{"overall": 10}', '{"opinions": [{"category": "food_drink", "subrating": "breakfast", "polarity": "negative", "score": 10.0}]}'),
  (1005, 1, 1, '2025-08-01', NULL, '{"overall": 10}', '{"opinions": [{"category": "noise", "subrating": "street", "polarity": "negative", "score": 6.0}]}');
DELETE FROM fu_reviews WHERE id IN (5, 10, 15, 20);
UPDATE fu_reviews SET deleted_at = '2025-09-01' WHERE id IN (25, 30);

-- Pending tail / unsealed WAL rows fail closed to PG scans with strict parity, then after maintenance/vacuum resume 0-scan pushdown
SELECT kind, filt,
       same(fu_sql(kind, filt, true)) AS parity
FROM unnest(ARRAY['ratings', 'sentiment', 'rpi']) kind
CROSS JOIN unnest(ARRAY['rating10', 'sent_cat', 'sent_cat_pol', 'polarity_neg']) filt
ORDER BY kind, filt;

SELECT sift.maintain('fu_reviews_partial'::regclass) IS NOT NULL AS maintained;
VACUUM (FREEZE, ANALYZE) fu_reviews;

SELECT kind, filt,
       zero_rev_scans(fu_sql(kind, filt, true)) AS zero_scans,
       pushed(fu_sql(kind, filt, true)) AS sift_pushed,
       same(fu_sql(kind, filt, true)) AS parity
FROM unnest(ARRAY['ratings', 'sentiment', 'rpi']) kind
CROSS JOIN unnest(ARRAY['rating10', 'sent_cat', 'sent_cat_pol', 'polarity_neg']) filt
ORDER BY kind, filt;

-- 4. Guard tests: div0 in arm qual and div0 in top, plus uncovered malformed JSONB cast (22P02)
SELECT same(replace(fu_sql('ratings', 'rating10'), 'r.deleted_at IS NULL', 'r.deleted_at IS NULL AND (1 / (r.id - r.id)) = 0')) AS div0_arm_parity,
       zero_rev_scans(replace(fu_sql('ratings', 'rating10'), 'r.deleted_at IS NULL', 'r.deleted_at IS NULL AND (1 / (r.id - r.id)) = 0')) AS div0_arm_zero_scans,
       same(replace(fu_sql('rpi', 'rating10'), 'SELECT category, subrating, val', 'SELECT (1 / (reviews_count - reviews_count)) AS x, category, subrating, val')) AS div0_top_parity,
       zero_rev_scans(replace(fu_sql('rpi', 'rating10'), 'SELECT category, subrating, val', 'SELECT (1 / (reviews_count - reviews_count)) AS x, category, subrating, val')) AS div0_top_zero_scans;

INSERT INTO fu_reviews VALUES (1006, 1, 1, '2025-07-16', NULL, '{"overall": 10, "unindexed_bad": "not_a_float"}', NULL);
SELECT same(replace(fu_sql('ratings', 'rating10'), $$'overall'$$, $$'unindexed_bad'$$)) AS malformed_22p02_parity;

DROP FUNCTION fu_sql(text, text, bool), zero_rev_scans(text);
DROP FUNCTION IF EXISTS outcome(text, bool), runs_in_scan(text), runq(text, bool), pushed(text), same(text);
DROP TABLE fu_reviews, fu_smap, fu_rmap, fu_gp, fu_props;
