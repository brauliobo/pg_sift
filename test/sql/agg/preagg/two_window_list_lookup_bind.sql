-- Two-level multi-window unnest aggregates whose summary is lookup-mapped
-- (list_lookup preagg bind): calendar-month and 62-day multi-window arms must
-- bind a complete SiftAggScanSrc (including store ops) when inspecting the
-- deferred probed lookup plan, and return exact parity with stock PostgreSQL.
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
SET jit = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET work_mem = '32MB';
SET maintenance_work_mem = '64MB';
SET enable_seqscan = off;

CREATE SCHEMA two_window_list_lookup_bind;
SET search_path = two_window_list_lookup_bind, public;

CREATE TABLE dim_entity (
    id int PRIMARY KEY,
    kind text NOT NULL
);
INSERT INTO dim_entity
SELECT i, 'k' || (i % 4)
FROM generate_series(1, 64) i;
CREATE INDEX dim_entity_col ON dim_entity USING sift_col (id, kind) WITH (track_changes = id);

CREATE TABLE dim_group_members (
    gid int NOT NULL,
    entity_id int NOT NULL,
    inactive timestamp,
    PRIMARY KEY (gid, entity_id)
);
INSERT INTO dim_group_members
SELECT 1 + (i % 4), i, NULL
FROM generate_series(1, 64) i;

CREATE TABLE dim_rules (
    id int PRIMARY KEY,
    flags int[],
    kind text NOT NULL,
    tag text NOT NULL,
    code text NOT NULL,
    label text,
    band text
);
INSERT INTO dim_rules
SELECT i, NULL::int[], 'k' || (i % 4), 't' || ((i / 4) % 128), 'c' || ((i / 512) % 32),
       'lbl' || ((i / 4) % 4), 'bnd' || ((i / 512) % 4)
FROM generate_series(0, 16383) i;
CREATE UNIQUE INDEX dim_rules_expr_uniq
    ON dim_rules (COALESCE(flags, '{}'::int[]), kind, tag, code);
CREATE INDEX dim_rules_journal
    ON dim_rules USING sift_col (id) WITH (track_changes = id);

CREATE TABLE facts (
    id bigint PRIMARY KEY,
    entity_id int NOT NULL,
    event_date date NOT NULL,
    inactive timestamp,
    doc jsonb NOT NULL
);
INSERT INTO facts
SELECT
    i,
    1 + (i % 64),
    (date '2025-05-01' + ((i * 7) % 520))::date,
    NULL,
    jsonb_build_object(
        'items',
        jsonb_build_array(
            jsonb_build_object(
                'tag', 't' || (i % 8),
                'code', 'c' || (i % 8),
                'flag', CASE WHEN i % 3 = 0 THEN 'pos' WHEN i % 3 = 1 THEN 'neg' ELSE 'neu' END,
                'val', CASE WHEN i % 17 = 0 THEN NULL ELSE (4 + (i % 7))::float8 END
            ),
            jsonb_build_object(
                'tag', 't' || ((i + 1) % 8),
                'code', 'c' || ((i + 2) % 8),
                'flag', 'pos',
                'val', (5 + ((i + 3) % 6))::float8
            )
        )
    ) || CASE WHEN i % 512 = 0 THEN '{"fixed":true}' ELSE '{}' END::jsonb
FROM generate_series(1, 2048) i;

CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, event_date, inactive, doc)
WITH (
    key_order = 'entity_id, event_date',
    paths = 'doc.fixed astext, doc.items[]{tag astext, code astext, flag astext, val float8}',
    preagg = 'off'
);

CREATE INDEX facts_items_pair_preagg ON facts
    USING sift_preagg (entity_id, date_trunc('month'::text, event_date::timestamp))
WITH (
    base = facts_col,
    unnest = 'doc.items',
    dims = 'label, band',
    measures = 'avg(val), count(val), buckets(val, 6.0, 8.0), per_fact',
    element_enum = flag,
    list_lookup = 'entity_id -> dim_entity(id, kind) | dim_rules(kind, tag=tag, code=code) -> (label, band) where COALESCE(flags, ''{}''::int[]) = ''{}''::int[] AND label IS NOT NULL bypass doc.fixed',
    granularity = part
) WHERE inactive IS NULL;

ANALYZE dim_entity;
ANALYZE dim_group_members;
ANALYZE dim_rules;
ANALYZE facts;

-- Case 1: Calendar-month multi-window (2026-08-01..2026-08-31 vs 2025-08-01..2025-08-31)
CREATE TEMP TABLE cal_keys_sift AS
WITH entities AS MATERIALIZED (
    SELECT e.id, e.kind
    FROM dim_entity e
    WHERE e.id IN (
        SELECT m.entity_id FROM dim_group_members m WHERE m.inactive IS NULL AND m.gid = 1
    )
),
periods AS (
    SELECT * FROM (VALUES
        ('current', daterange('2026-08-01', '2026-08-31', '[]')),
        ('previous', daterange('2025-08-01', '2025-08-31', '[]'))
    ) AS p(period, rng)
),
scoped_facts AS NOT MATERIALIZED (
    SELECT f.id, f.entity_id, f.doc, 'current'::text AS bucket_period, e.kind
    FROM facts f INNER JOIN entities e ON e.id = f.entity_id
    WHERE f.inactive IS NULL AND f.event_date >= '2026-08-01' AND f.event_date <= '2026-08-31'
    UNION ALL
    SELECT f.id, f.entity_id, f.doc, 'previous'::text AS bucket_period, e.kind
    FROM facts f INNER JOIN entities e ON e.id = f.entity_id
    WHERE f.inactive IS NULL AND f.event_date >= '2025-08-01' AND f.event_date <= '2025-08-31'
),
mapped_rows AS NOT MATERIALIZED (
    SELECT f.id, f.entity_id, f.bucket_period, m.label, m.band, m.flag, m.val
    FROM scoped_facts f
    INNER JOIN LATERAL (
        SELECT CASE WHEN jsonb_exists(f.doc, 'fixed') THEN it.src_label ELSE r.label END AS label,
               CASE WHEN jsonb_exists(f.doc, 'fixed') THEN it.src_band ELSE r.band END AS band,
               it.flag, it.val
        FROM LATERAL (
            SELECT tag AS src_label, code AS src_band, flag, val
            FROM jsonb_to_recordset(f.doc['items']) AS x(tag text, code text, flag text, val float8)
            WHERE x.val IS NOT NULL
        ) AS it
        LEFT JOIN LATERAL (
            SELECT dr.label, dr.band FROM dim_rules dr
            WHERE COALESCE(dr.flags, '{}'::int[]) = '{}'::int[]
              AND dr.label IS NOT NULL
              AND dr.kind = f.kind
              AND dr.tag = it.src_label
              AND dr.code = it.src_band
              AND NOT jsonb_exists(f.doc, 'fixed')
            LIMIT 1
        ) AS r ON true
    ) AS m ON true
),
per_fact AS (
    SELECT id, entity_id, bucket_period, label, band, avg(val) AS val,
           count(id) FILTER (WHERE flag = 'pos') AS pos_cnt, count(id) AS item_cnt
    FROM mapped_rows WHERE label IS NOT NULL
    GROUP BY id, entity_id, bucket_period, label, band
    UNION ALL
    SELECT id, entity_id, bucket_period, label, NULL::text AS band, avg(val) AS val,
           count(id) FILTER (WHERE flag = 'pos') AS pos_cnt, count(id) AS item_cnt
    FROM mapped_rows WHERE label IS NOT NULL
    GROUP BY id, entity_id, bucket_period, label
    UNION ALL
    SELECT id, entity_id, bucket_period, NULL::text AS label, NULL::text AS band, avg(val) AS val,
           count(id) FILTER (WHERE flag = 'pos') AS pos_cnt, count(id) AS item_cnt
    FROM mapped_rows
    GROUP BY id, entity_id, bucket_period
)
SELECT coalesce(pf.label, 'overall') AS label, pf.band, p.period
FROM periods p LEFT JOIN per_fact pf ON p.period = pf.bucket_period
GROUP BY coalesce(pf.label, 'overall'), pf.band, p.period;

-- Case 2: 62-day multi-window (2026-07-15..2026-09-14 vs 2026-05-14..2026-07-14)
CREATE TEMP TABLE w62_keys_sift AS
WITH entities AS MATERIALIZED (
    SELECT e.id, e.kind
    FROM dim_entity e
    WHERE e.id IN (
        SELECT m.entity_id FROM dim_group_members m WHERE m.inactive IS NULL AND m.gid = 1
    )
),
periods AS (
    SELECT * FROM (VALUES
        ('current', daterange('2026-07-15', '2026-09-14', '[]')),
        ('previous', daterange('2026-05-14', '2026-07-14', '[]'))
    ) AS p(period, rng)
),
scoped_facts AS NOT MATERIALIZED (
    SELECT f.id, f.entity_id, f.doc, 'current'::text AS bucket_period, e.kind
    FROM facts f INNER JOIN entities e ON e.id = f.entity_id
    WHERE f.inactive IS NULL AND f.event_date >= '2026-07-15' AND f.event_date <= '2026-09-14'
    UNION ALL
    SELECT f.id, f.entity_id, f.doc, 'previous'::text AS bucket_period, e.kind
    FROM facts f INNER JOIN entities e ON e.id = f.entity_id
    WHERE f.inactive IS NULL AND f.event_date >= '2026-05-14' AND f.event_date <= '2026-07-14'
),
mapped_rows AS NOT MATERIALIZED (
    SELECT f.id, f.entity_id, f.bucket_period, m.label, m.band, m.flag, m.val
    FROM scoped_facts f
    INNER JOIN LATERAL (
        SELECT CASE WHEN jsonb_exists(f.doc, 'fixed') THEN it.src_label ELSE r.label END AS label,
               CASE WHEN jsonb_exists(f.doc, 'fixed') THEN it.src_band ELSE r.band END AS band,
               it.flag, it.val
        FROM LATERAL (
            SELECT tag AS src_label, code AS src_band, flag, val
            FROM jsonb_to_recordset(f.doc['items']) AS x(tag text, code text, flag text, val float8)
            WHERE x.val IS NOT NULL
        ) AS it
        LEFT JOIN LATERAL (
            SELECT dr.label, dr.band FROM dim_rules dr
            WHERE COALESCE(dr.flags, '{}'::int[]) = '{}'::int[]
              AND dr.label IS NOT NULL
              AND dr.kind = f.kind
              AND dr.tag = it.src_label
              AND dr.code = it.src_band
              AND NOT jsonb_exists(f.doc, 'fixed')
            LIMIT 1
        ) AS r ON true
    ) AS m ON true
),
per_fact AS (
    SELECT id, entity_id, bucket_period, label, band, avg(val) AS val,
           count(id) FILTER (WHERE flag = 'pos') AS pos_cnt, count(id) AS item_cnt
    FROM mapped_rows WHERE label IS NOT NULL
    GROUP BY id, entity_id, bucket_period, label, band
    UNION ALL
    SELECT id, entity_id, bucket_period, label, NULL::text AS band, avg(val) AS val,
           count(id) FILTER (WHERE flag = 'pos') AS pos_cnt, count(id) AS item_cnt
    FROM mapped_rows WHERE label IS NOT NULL
    GROUP BY id, entity_id, bucket_period, label
    UNION ALL
    SELECT id, entity_id, bucket_period, NULL::text AS label, NULL::text AS band, avg(val) AS val,
           count(id) FILTER (WHERE flag = 'pos') AS pos_cnt, count(id) AS item_cnt
    FROM mapped_rows
    GROUP BY id, entity_id, bucket_period
)
SELECT coalesce(pf.label, 'overall') AS label, pf.band, p.period
FROM periods p LEFT JOIN per_fact pf ON p.period = pf.bucket_period
GROUP BY coalesce(pf.label, 'overall'), pf.band, p.period;

-- Stock PostgreSQL baselines
SET sift.enable_scan = off;
SET sift.enable_agg = off;

CREATE TEMP TABLE cal_keys_pg AS
WITH entities AS MATERIALIZED (
    SELECT e.id, e.kind
    FROM dim_entity e
    WHERE e.id IN (
        SELECT m.entity_id FROM dim_group_members m WHERE m.inactive IS NULL AND m.gid = 1
    )
),
periods AS (
    SELECT * FROM (VALUES
        ('current', daterange('2026-08-01', '2026-08-31', '[]')),
        ('previous', daterange('2025-08-01', '2025-08-31', '[]'))
    ) AS p(period, rng)
),
scoped_facts AS NOT MATERIALIZED (
    SELECT f.id, f.entity_id, f.doc, 'current'::text AS bucket_period, e.kind
    FROM facts f INNER JOIN entities e ON e.id = f.entity_id
    WHERE f.inactive IS NULL AND f.event_date >= '2026-08-01' AND f.event_date <= '2026-08-31'
    UNION ALL
    SELECT f.id, f.entity_id, f.doc, 'previous'::text AS bucket_period, e.kind
    FROM facts f INNER JOIN entities e ON e.id = f.entity_id
    WHERE f.inactive IS NULL AND f.event_date >= '2025-08-01' AND f.event_date <= '2025-08-31'
),
mapped_rows AS NOT MATERIALIZED (
    SELECT f.id, f.entity_id, f.bucket_period, m.label, m.band, m.flag, m.val
    FROM scoped_facts f
    INNER JOIN LATERAL (
        SELECT CASE WHEN jsonb_exists(f.doc, 'fixed') THEN it.src_label ELSE r.label END AS label,
               CASE WHEN jsonb_exists(f.doc, 'fixed') THEN it.src_band ELSE r.band END AS band,
               it.flag, it.val
        FROM LATERAL (
            SELECT tag AS src_label, code AS src_band, flag, val
            FROM jsonb_to_recordset(f.doc['items']) AS x(tag text, code text, flag text, val float8)
            WHERE x.val IS NOT NULL
        ) AS it
        LEFT JOIN LATERAL (
            SELECT dr.label, dr.band FROM dim_rules dr
            WHERE COALESCE(dr.flags, '{}'::int[]) = '{}'::int[]
              AND dr.label IS NOT NULL
              AND dr.kind = f.kind
              AND dr.tag = it.src_label
              AND dr.code = it.src_band
              AND NOT jsonb_exists(f.doc, 'fixed')
            LIMIT 1
        ) AS r ON true
    ) AS m ON true
),
per_fact AS (
    SELECT id, entity_id, bucket_period, label, band, avg(val) AS val,
           count(id) FILTER (WHERE flag = 'pos') AS pos_cnt, count(id) AS item_cnt
    FROM mapped_rows WHERE label IS NOT NULL
    GROUP BY id, entity_id, bucket_period, label, band
    UNION ALL
    SELECT id, entity_id, bucket_period, label, NULL::text AS band, avg(val) AS val,
           count(id) FILTER (WHERE flag = 'pos') AS pos_cnt, count(id) AS item_cnt
    FROM mapped_rows WHERE label IS NOT NULL
    GROUP BY id, entity_id, bucket_period, label
    UNION ALL
    SELECT id, entity_id, bucket_period, NULL::text AS label, NULL::text AS band, avg(val) AS val,
           count(id) FILTER (WHERE flag = 'pos') AS pos_cnt, count(id) AS item_cnt
    FROM mapped_rows
    GROUP BY id, entity_id, bucket_period
)
SELECT coalesce(pf.label, 'overall') AS label, pf.band, p.period
FROM periods p LEFT JOIN per_fact pf ON p.period = pf.bucket_period
GROUP BY coalesce(pf.label, 'overall'), pf.band, p.period;

CREATE TEMP TABLE w62_keys_pg AS
WITH entities AS MATERIALIZED (
    SELECT e.id, e.kind
    FROM dim_entity e
    WHERE e.id IN (
        SELECT m.entity_id FROM dim_group_members m WHERE m.inactive IS NULL AND m.gid = 1
    )
),
periods AS (
    SELECT * FROM (VALUES
        ('current', daterange('2026-07-15', '2026-09-14', '[]')),
        ('previous', daterange('2026-05-14', '2026-07-14', '[]'))
    ) AS p(period, rng)
),
scoped_facts AS NOT MATERIALIZED (
    SELECT f.id, f.entity_id, f.doc, 'current'::text AS bucket_period, e.kind
    FROM facts f INNER JOIN entities e ON e.id = f.entity_id
    WHERE f.inactive IS NULL AND f.event_date >= '2026-07-15' AND f.event_date <= '2026-09-14'
    UNION ALL
    SELECT f.id, f.entity_id, f.doc, 'previous'::text AS bucket_period, e.kind
    FROM facts f INNER JOIN entities e ON e.id = f.entity_id
    WHERE f.inactive IS NULL AND f.event_date >= '2026-05-14' AND f.event_date <= '2026-07-14'
),
mapped_rows AS NOT MATERIALIZED (
    SELECT f.id, f.entity_id, f.bucket_period, m.label, m.band, m.flag, m.val
    FROM scoped_facts f
    INNER JOIN LATERAL (
        SELECT CASE WHEN jsonb_exists(f.doc, 'fixed') THEN it.src_label ELSE r.label END AS label,
               CASE WHEN jsonb_exists(f.doc, 'fixed') THEN it.src_band ELSE r.band END AS band,
               it.flag, it.val
        FROM LATERAL (
            SELECT tag AS src_label, code AS src_band, flag, val
            FROM jsonb_to_recordset(f.doc['items']) AS x(tag text, code text, flag text, val float8)
            WHERE x.val IS NOT NULL
        ) AS it
        LEFT JOIN LATERAL (
            SELECT dr.label, dr.band FROM dim_rules dr
            WHERE COALESCE(dr.flags, '{}'::int[]) = '{}'::int[]
              AND dr.label IS NOT NULL
              AND dr.kind = f.kind
              AND dr.tag = it.src_label
              AND dr.code = it.src_band
              AND NOT jsonb_exists(f.doc, 'fixed')
            LIMIT 1
        ) AS r ON true
    ) AS m ON true
),
per_fact AS (
    SELECT id, entity_id, bucket_period, label, band, avg(val) AS val,
           count(id) FILTER (WHERE flag = 'pos') AS pos_cnt, count(id) AS item_cnt
    FROM mapped_rows WHERE label IS NOT NULL
    GROUP BY id, entity_id, bucket_period, label, band
    UNION ALL
    SELECT id, entity_id, bucket_period, label, NULL::text AS band, avg(val) AS val,
           count(id) FILTER (WHERE flag = 'pos') AS pos_cnt, count(id) AS item_cnt
    FROM mapped_rows WHERE label IS NOT NULL
    GROUP BY id, entity_id, bucket_period, label
    UNION ALL
    SELECT id, entity_id, bucket_period, NULL::text AS label, NULL::text AS band, avg(val) AS val,
           count(id) FILTER (WHERE flag = 'pos') AS pos_cnt, count(id) AS item_cnt
    FROM mapped_rows
    GROUP BY id, entity_id, bucket_period
)
SELECT coalesce(pf.label, 'overall') AS label, pf.band, p.period
FROM periods p LEFT JOIN per_fact pf ON p.period = pf.bucket_period
GROUP BY coalesce(pf.label, 'overall'), pf.band, p.period;

RESET sift.enable_scan;
RESET sift.enable_agg;

SELECT count(*) AS cal_rows FROM cal_keys_sift;
SELECT 'cal_only_sift' AS side, s.* FROM (SELECT * FROM cal_keys_sift EXCEPT ALL SELECT * FROM cal_keys_pg) s
UNION ALL
SELECT 'cal_only_pg' AS side, p.* FROM (SELECT * FROM cal_keys_pg EXCEPT ALL SELECT * FROM cal_keys_sift) p;

SELECT count(*) AS w62_rows FROM w62_keys_sift;
SELECT 'w62_only_sift' AS side, s.* FROM (SELECT * FROM w62_keys_sift EXCEPT ALL SELECT * FROM w62_keys_pg) s
UNION ALL
SELECT 'w62_only_pg' AS side, p.* FROM (SELECT * FROM w62_keys_pg EXCEPT ALL SELECT * FROM w62_keys_sift) p;

DROP SCHEMA two_window_list_lookup_bind CASCADE;
