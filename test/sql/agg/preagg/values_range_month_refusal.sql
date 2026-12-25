-- VALUES date-window joins (SAGG_J_RANGE_SMALL) with mid-month ranges
-- (zero full calendar months) refuse the month-only sift_preagg summary
-- with derived_shape at plan time and select the day summary. Whole-month
-- VALUES ranges still select the month summary.

CREATE TABLE facts (
  id bigserial PRIMARY KEY,
  k1 int NOT NULL,
  ts date NOT NULL,
  deleted_at timestamptz,
  tag text,
  doc jsonb NOT NULL
);

INSERT INTO facts (k1, ts, tag, doc)
SELECT ((g - 1) % 40) + 1,
       date '2026-01-01' + (((g * 7) % 150) || ' days')::interval,
       'g' || (g % 4),
       jsonb_build_object('m', jsonb_build_object('a', ((g % 10) + 1)::float8, 'b', (((g + 3) % 10) + 1)::float8))
FROM generate_series(1, 4000) g;

CREATE INDEX facts_col ON facts USING sift_col (id, k1, ts, deleted_at, tag, doc)
  WITH (key_order = 'k1, ts', paths = 'doc.m.* float8');

CREATE INDEX preagg_month ON facts USING sift_preagg (k1, date_trunc('month'::text, ts::timestamp without time zone), tag)
  WITH (
    base = facts_col,
    unnest = 'doc.m.*',
    measures = 'avg(value), count(distinct id), count(distinct k1), buckets(value, 6.0, 8.0), per_fact',
    granularity = granule
  ) WHERE deleted_at IS NULL;

CREATE INDEX preagg_day ON facts USING sift_preagg (k1, ts, tag)
  WITH (
    base = facts_col,
    unnest = 'doc.m.*',
    measures = 'avg(value), count(distinct id), count(distinct k1), buckets(value, 6.0, 8.0), per_fact',
    granularity = granule
  ) WHERE deleted_at IS NULL;

ANALYZE facts;

DO $$
DECLARE
  q_mid text := $q$
    WITH periods(per, d1, d2) AS (
      VALUES ('w1', date '2026-01-10', date '2026-01-25'),
             ('w2', date '2026-02-10', date '2026-02-25'),
             ('w3', date '2026-03-10', date '2026-03-25'),
             ('w4', date '2026-04-10', date '2026-04-25')
    )
    SELECT p.per, kv.key,
           avg((kv.value #>> '{}')::float8) AS v,
           count(DISTINCT f.id) AS cid,
           count(DISTINCT f.id) FILTER (WHERE (kv.value #>> '{}')::float8 >= 8.0) AS cid_hi
    FROM periods p
    JOIN facts f ON f.ts >= p.d1 AND f.ts <= p.d2 AND f.deleted_at IS NULL
    CROSS JOIN LATERAL jsonb_each(f.doc->'m') kv
    GROUP BY 1, 2
  $q$;
  q_full text := $q$
    WITH periods(per, d1, d2) AS (
      VALUES ('w1', date '2026-01-01', date '2026-01-31'),
             ('w2', date '2026-02-01', date '2026-02-28'),
             ('w3', date '2026-03-01', date '2026-03-31'),
             ('w4', date '2026-04-01', date '2026-04-30')
    )
    SELECT p.per, kv.key,
           avg((kv.value #>> '{}')::float8) AS v,
           count(DISTINCT f.id) AS cid,
           count(DISTINCT f.id) FILTER (WHERE (kv.value #>> '{}')::float8 >= 8.0) AS cid_hi
    FROM periods p
    JOIN facts f ON f.ts >= p.d1 AND f.ts <= p.d2 AND f.deleted_at IS NULL
    CROSS JOIN LATERAL jsonb_each(f.doc->'m') kv
    GROUP BY 1, 2
  $q$;
  month_used bool;
  day_used bool;
  month_refused_shape bool;
  d1 int;
  d2 int;
  i int;
  q text;
BEGIN
  FOR i IN 1..2 LOOP
    q := CASE WHEN i = 1 THEN q_mid ELSE q_full END;

    PERFORM set_config('sift.enable_agg', 'off', true);
    PERFORM set_config('sift.enable_scan', 'off', true);
    PERFORM set_config('sift.enable_col_scan', 'off', true);
    EXECUTE 'DROP TABLE IF EXISTS _vr_off';
    EXECUTE 'CREATE TEMP TABLE _vr_off AS ' || q;

    PERFORM set_config('sift.enable_agg', 'on', true);
    PERFORM set_config('sift.enable_scan', 'on', true);
    PERFORM set_config('sift.enable_col_scan', 'on', true);
    EXECUTE 'DROP TABLE IF EXISTS _vr_on';
    EXECUTE 'CREATE TEMP TABLE _vr_on AS ' || q;

    SELECT count(*) INTO d1 FROM (
      SELECT per, key, round(v::numeric, 8), cid, cid_hi FROM _vr_off
      EXCEPT ALL
      SELECT per, key, round(v::numeric, 8), cid, cid_hi FROM _vr_on
    ) x;
    SELECT count(*) INTO d2 FROM (
      SELECT per, key, round(v::numeric, 8), cid, cid_hi FROM _vr_on
      EXCEPT ALL
      SELECT per, key, round(v::numeric, 8), cid, cid_hi FROM _vr_off
    ) x;
    IF d1 + d2 <> 0 THEN
      RAISE EXCEPTION 'case % parity mismatch: off-on=%, on-off=%', i, d1, d2;
    END IF;

    SELECT bool_or(used) FILTER (WHERE candidate_index = 'preagg_month'),
           bool_or(used) FILTER (WHERE candidate_index = 'preagg_day'),
           bool_or(slug = 'derived_shape') FILTER (WHERE candidate_index = 'preagg_month')
    INTO month_used, day_used, month_refused_shape
    FROM sift.explain_why(q);

    IF i = 1 THEN
      IF COALESCE(month_used, false) OR NOT COALESCE(day_used, false) OR NOT COALESCE(month_refused_shape, false) THEN
        RAISE EXCEPTION 'mid-month VALUES failed: month_used=%, month_refused_shape=%, day_used=%',
          month_used, month_refused_shape, day_used;
      END IF;
    ELSE
      IF NOT COALESCE(month_used, false) THEN
        RAISE EXCEPTION 'whole-month VALUES failed: month_used=%, month_refused_shape=%, day_used=%',
          month_used, month_refused_shape, day_used;
      END IF;
    END IF;
  END LOOP;
  DROP TABLE _vr_off;
  DROP TABLE _vr_on;
END $$;

DROP TABLE facts CASCADE;
