-- Format 2.5 Scope Summary: SEC_SCOPE_LIST_CUBE (0x0425) for scoped
-- CROSS JOIN LATERAL jsonb_to_recordset(doc -> 'items') + element_enum
-- queries. Verifies Stored Summary hit (StoredSummariesRead = 1,
-- GranulesScanned = 0), exact PG parity, WHERE/FILTER/GROUP BY month
-- combinations, rolling-day clean fallback, and MVCC DML overlay safety.
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET sift.test_create_format1 = off;
SET TimeZone = 'UTC';

CREATE TABLE mem1 (
    ent_id int NOT NULL,
    g_id int NOT NULL,
    deleted_at timestamptz
) WITH (autovacuum_enabled = false);

INSERT INTO mem1 (ent_id, g_id, deleted_at)
SELECT g, 1 + (g % 4), NULL
FROM generate_series(1, 200) g;

CREATE UNIQUE INDEX mem1_active ON mem1 (g_id, ent_id) WHERE deleted_at IS NULL;

CREATE TABLE facts (
    id int NOT NULL,
    ent_id int NOT NULL,
    dt date NOT NULL,
    deleted_at timestamptz,
    c1 int NOT NULL,
    c2 double precision NOT NULL,
    doc jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO facts (id, ent_id, dt, deleted_at, c1, c2, doc)
SELECT
    g,
    1 + (g % 200),
    DATE '2026-01-01' + (g % 90),
    NULL,
    1 + (g % 4),
    (5 + (g % 5))::float8,
    jsonb_build_object(
        'items',
        jsonb_build_array(
            jsonb_build_object(
                'k1', 'cat' || (g % 4),
                'tag', CASE WHEN g % 3 = 0 THEN 'pos' ELSE 'neg' END,
                'val', (1 + (g % 10))::float8
            ),
            jsonb_build_object(
                'k1', 'cat' || ((g + 1) % 4),
                'tag', CASE WHEN g % 2 = 0 THEN 'pos' ELSE 'neg' END,
                'val', (2 + (g % 8))::float8
            )
        )
    )
FROM generate_series(1, 16000) g;

VACUUM (FREEZE, ANALYZE) mem1, facts;

CREATE INDEX col_idx ON facts USING sift_col (id, ent_id, dt, deleted_at, c1, c2, doc)
WITH (
    key_order = 'ent_id, dt',
    paths = 'doc.items[]{k1 astext, tag astext, val float8}',
    preagg = 'off'
)
WHERE deleted_at IS NULL;

CREATE INDEX scope_a ON facts USING sift_scope (ent_id, dt)
WITH (
    base = col_idx,
    pairs = 'mem1(ent_id, g_id) using mem1_active',
    dims = 'c1',
    measures = 'c2'
)
WHERE deleted_at IS NULL;

-- Helper: check plan counters (ScopeSummary, StoredSummariesRead, GranulesScanned)
CREATE FUNCTION check_lc_plan(label text, q text, want_summary int, want_stored int, want_gran int)
RETURNS text LANGUAGE plpgsql AS $$
DECLARE
    p jsonb;
    n_sum int;
    n_stored int;
    n_gran int;
BEGIN
    EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON) ' || q INTO p;
    WITH RECURSIVE nodes(n) AS (
        SELECT p->0->'Plan'
        UNION ALL
        SELECT elem FROM nodes, jsonb_array_elements(COALESCE(n->'Plans', '[]'::jsonb)) elem
    )
    SELECT
        count(*) FILTER (WHERE n->>'Custom Plan Provider' = 'Sift Scope Summary'),
        COALESCE(sum((n->>'Stored Summaries Read')::int), 0),
        COALESCE(sum(COALESCE((n->'Sift'->'Granules'->>'Scanned')::int, (n->'Granules'->>'Scanned')::int, 0)), 0)
    INTO n_sum, n_stored, n_gran
    FROM nodes;
    IF n_sum <> want_summary OR n_stored <> want_stored OR n_gran <> want_gran THEN
        RAISE EXCEPTION '%: got summary=% stored=% gran=%, want summary=% stored=% gran=%',
            label, n_sum, n_stored, n_gran, want_summary, want_stored, want_gran;
    END IF;
    RETURN format('%s: summary=%s stored=%s gran=%s', label, n_sum, n_stored, n_gran);
END $$;

-- Helper: assert exact parity between Sift and native PG
CREATE FUNCTION check_lc_parity(label text, q text)
RETURNS text LANGUAGE plpgsql AS $$
DECLARE
    d1 bigint;
    d2 bigint;
BEGIN
    EXECUTE 'CREATE TEMP TABLE _sift_res AS ' || q;
    PERFORM set_config('sift.enable_agg', 'off', true);
    EXECUTE 'CREATE TEMP TABLE _pg_res AS ' || q;
    PERFORM set_config('sift.enable_agg', 'on', true);
    SELECT count(*) INTO d1 FROM (SELECT * FROM _sift_res EXCEPT ALL SELECT * FROM _pg_res) t;
    SELECT count(*) INTO d2 FROM (SELECT * FROM _pg_res EXCEPT ALL SELECT * FROM _sift_res) t;
    DROP TABLE _sift_res, _pg_res;
    IF d1 <> 0 OR d2 <> 0 THEN
        RAISE EXCEPTION '%: PARITY MISMATCH sift-pg=% pg-sift=%', label, d1, d2;
    END IF;
    RETURN label || ': parity OK';
END $$;

-- 1. Whole-month scoped unnest + element_enum + avg/count
SELECT check_lc_plan(
    'whole_month_enum',
    $q$
    SELECT it.k1,
           round(avg(it.val)::numeric, 6) AS avg_v,
           count(*) FILTER (WHERE it.tag = 'pos') AS pos_n,
           count(*) AS tot_n
    FROM facts
    CROSS JOIN LATERAL jsonb_to_recordset(facts.doc -> 'items') AS it(k1 text, tag text, val double precision)
    WHERE facts.deleted_at IS NULL
      AND facts.dt >= DATE '2026-01-01' AND facts.dt < DATE '2026-03-01'
      AND facts.ent_id IN (SELECT ent_id FROM mem1 WHERE deleted_at IS NULL AND g_id = 1)
    GROUP BY it.k1
    ORDER BY it.k1
    $q$,
    1, 1, 0
);

SELECT check_lc_parity(
    'whole_month_enum',
    $q$
    SELECT it.k1,
           round(avg(it.val)::numeric, 6) AS avg_v,
           count(*) FILTER (WHERE it.tag = 'pos') AS pos_n,
           count(*) AS tot_n
    FROM facts
    CROSS JOIN LATERAL jsonb_to_recordset(facts.doc -> 'items') AS it(k1 text, tag text, val double precision)
    WHERE facts.deleted_at IS NULL
      AND facts.dt >= DATE '2026-01-01' AND facts.dt < DATE '2026-03-01'
      AND facts.ent_id IN (SELECT ent_id FROM mem1 WHERE deleted_at IS NULL AND g_id = 1)
    GROUP BY it.k1
    ORDER BY it.k1
    $q$
);

-- 2. Monthly breakdown + sum/min/max/count + WHERE on element column
SELECT check_lc_plan(
    'monthly_where_minmax',
    $q$
    SELECT date_trunc('month', facts.dt)::date AS mo,
           it.k1,
           sum(it.val) AS sum_v,
           min(it.val) AS min_v,
           max(it.val) AS max_v,
           count(it.val) AS cnt_v,
           count(*) FILTER (WHERE it.tag <> 'neg') AS non_neg_n
    FROM facts
    CROSS JOIN LATERAL jsonb_to_recordset(facts.doc -> 'items') AS it(k1 text, tag text, val double precision)
    WHERE facts.deleted_at IS NULL
      AND facts.dt >= DATE '2026-01-01' AND facts.dt < DATE '2026-03-01'
      AND facts.ent_id IN (SELECT ent_id FROM mem1 WHERE deleted_at IS NULL AND g_id = 2)
      AND it.k1 = 'cat1'
    GROUP BY date_trunc('month', facts.dt), it.k1
    ORDER BY mo, it.k1
    $q$,
    1, 1, 0
);

SELECT check_lc_parity(
    'monthly_where_minmax',
    $q$
    SELECT date_trunc('month', facts.dt)::date AS mo,
           it.k1,
           sum(it.val) AS sum_v,
           min(it.val) AS min_v,
           max(it.val) AS max_v,
           count(it.val) AS cnt_v,
           count(*) FILTER (WHERE it.tag <> 'neg') AS non_neg_n
    FROM facts
    CROSS JOIN LATERAL jsonb_to_recordset(facts.doc -> 'items') AS it(k1 text, tag text, val double precision)
    WHERE facts.deleted_at IS NULL
      AND facts.dt >= DATE '2026-01-01' AND facts.dt < DATE '2026-03-01'
      AND facts.ent_id IN (SELECT ent_id FROM mem1 WHERE deleted_at IS NULL AND g_id = 2)
      AND it.k1 = 'cat1'
    GROUP BY date_trunc('month', facts.dt), it.k1
    ORDER BY mo, it.k1
    $q$
);

-- 3. Non-month-aligned rolling-day window: clean fallback + exact parity
SELECT check_lc_parity(
    'rolling_day_fallback',
    $q$
    SELECT it.k1,
           round(avg(it.val)::numeric, 6) AS avg_v,
           count(*) FILTER (WHERE it.tag = 'pos') AS pos_n,
           count(*) AS tot_n
    FROM facts
    CROSS JOIN LATERAL jsonb_to_recordset(facts.doc -> 'items') AS it(k1 text, tag text, val double precision)
    WHERE facts.deleted_at IS NULL
      AND facts.dt >= DATE '2026-01-10' AND facts.dt < DATE '2026-02-15'
      AND facts.ent_id IN (SELECT ent_id FROM mem1 WHERE deleted_at IS NULL AND g_id = 1)
    GROUP BY it.k1
    ORDER BY it.k1
    $q$
);

-- 4. MVCC DML overlay safety: INSERT creates unrefreshed overlay -> clean fallback + exact parity
INSERT INTO facts (id, ent_id, dt, deleted_at, c1, c2, doc)
VALUES (
    999999, 4, DATE '2026-01-15', NULL, 1, 9.5,
    '{"items": [{"k1": "cat0", "tag": "pos", "val": 99.0}, {"k1": "cat_new", "tag": "pos", "val": 42.0}]}'::jsonb
);

SELECT check_lc_parity(
    'post_insert_overlay_parity',
    $q$
    SELECT it.k1,
           round(avg(it.val)::numeric, 6) AS avg_v,
           count(*) FILTER (WHERE it.tag = 'pos') AS pos_n,
           count(*) AS tot_n
    FROM facts
    CROSS JOIN LATERAL jsonb_to_recordset(facts.doc -> 'items') AS it(k1 text, tag text, val double precision)
    WHERE facts.deleted_at IS NULL
      AND facts.dt >= DATE '2026-01-01' AND facts.dt < DATE '2026-03-01'
      AND facts.ent_id IN (SELECT ent_id FROM mem1 WHERE deleted_at IS NULL AND g_id = 1)
    GROUP BY it.k1
    ORDER BY it.k1
    $q$
);

DROP FUNCTION check_lc_plan(text, text, int, int, int);
DROP FUNCTION check_lc_parity(text, text);
DROP TABLE facts, mem1 CASCADE;
DROP EXTENSION pg_sift_test, pg_sift CASCADE;
