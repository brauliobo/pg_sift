-- SEC_SCOPE_LIST_CUBE v2: day-bucketed non-calendar-month rolling windows
-- (2d, 8d, 31d), two-level per_fact aggregates (avg(avg(val)), buckets,
-- element_enum FILTER, count(DISTINCT id), count(DISTINCT member_id)),
-- 3-arm rollup ((grp, sub) / (grp, NULL) / (NULL, NULL)), single-level
-- non-month rolling window, and MVCC DML overlay fallback parity.
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET sift.test_create_format1 = off;
SET TimeZone = 'UTC';

CREATE TABLE bucket_members (
    bucket_id int NOT NULL,
    member_id int NOT NULL,
    removed_at timestamp
) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX bucket_members_active_idx
    ON bucket_members (bucket_id, member_id)
    WHERE removed_at IS NULL;

CREATE TABLE events (
    id int PRIMARY KEY,
    member_id int NOT NULL,
    event_date date NOT NULL,
    removed_at timestamp,
    payload jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO bucket_members (bucket_id, member_id, removed_at)
SELECT 10 + (g % 2), g, NULL FROM generate_series(1, 60) g;

INSERT INTO events (id, member_id, event_date, removed_at, payload)
SELECT
    g,
    1 + (g % 60),
    DATE '2025-11-01' + (g % 60),
    NULL,
    jsonb_build_object(
        'entries', jsonb_build_array(
            jsonb_build_object(
                'grp', 'G' || (g % 4),
                'sub', 'S' || (g % 3),
                'pol', CASE WHEN g % 3 = 0 THEN 'pos' WHEN g % 3 = 1 THEN 'neg' ELSE 'neu' END,
                'val', round((5.0 + (g % 50) / 10.0)::numeric, 1)
            ),
            jsonb_build_object(
                'grp', 'G' || ((g + 1) % 4),
                'sub', 'S' || ((g + 1) % 3),
                'pol', 'pos',
                'val', round((6.0 + (g % 40) / 10.0)::numeric, 1)
            )
        )
    )
FROM generate_series(1, 4000) g;

VACUUM (FREEZE, ANALYZE) bucket_members, events;

CREATE INDEX events_col ON events USING sift_col (
    id, member_id, event_date, removed_at, payload
) WITH (
    key_order = 'member_id, event_date',
    paths = 'payload.entries[]{grp astext, sub astext, pol astext, val float8}',
    preagg = basic
);

CREATE INDEX events_scope_bucket ON events USING sift_scope (member_id, event_date) WITH (
    base = events_col,
    pairs = 'bucket_members(member_id, bucket_id) using bucket_members_active_idx',
    measures = 'payload.entries[].val: [6.0, 8.0]'
) WHERE removed_at IS NULL;

ANALYZE bucket_members, events;

CREATE FUNCTION check_plan(label text, q text, want_summary int, want_stored int)
RETURNS text LANGUAGE plpgsql AS $$
DECLARE
    p jsonb;
    n_sum int;
    n_stored int;
BEGIN
    EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON) ' || q INTO p;
    WITH RECURSIVE nodes(n) AS (
        SELECT p->0->'Plan'
        UNION ALL
        SELECT elem FROM nodes, jsonb_array_elements(COALESCE(n->'Plans', '[]'::jsonb)) elem
    )
    SELECT
        count(*) FILTER (WHERE n->>'Custom Plan Provider' = 'Sift Scope Summary'),
        COALESCE(sum((n->>'Stored Summaries Read')::int), 0)
    INTO n_sum, n_stored
    FROM nodes;
    IF n_sum <> want_summary OR n_stored <> want_stored THEN
        RAISE EXCEPTION '%: got summary=% stored=%, want summary=% stored=%',
            label, n_sum, n_stored, want_summary, want_stored;
    END IF;
    RETURN format('%s: summary=%s stored=%s', label, n_sum, n_stored);
END $$;

CREATE FUNCTION check_parity(label text, q text)
RETURNS text LANGUAGE plpgsql AS $$
DECLARE
    d1 bigint;
    d2 bigint;
BEGIN
    EXECUTE 'CREATE TEMP TABLE _sift_res AS ' || q;
    PERFORM set_config('sift.enable_agg', 'off', true);
    PERFORM set_config('sift.enable_scan', 'off', true);
    PERFORM set_config('sift.enable_col_scan', 'off', true);
    EXECUTE 'CREATE TEMP TABLE _pg_res AS ' || q;
    PERFORM set_config('sift.enable_agg', 'on', true);
    PERFORM set_config('sift.enable_scan', 'on', true);
    PERFORM set_config('sift.enable_col_scan', 'on', true);
    SELECT count(*) INTO d1 FROM (SELECT * FROM _sift_res EXCEPT ALL SELECT * FROM _pg_res) t;
    SELECT count(*) INTO d2 FROM (SELECT * FROM _pg_res EXCEPT ALL SELECT * FROM _sift_res) t;
    DROP TABLE _sift_res, _pg_res;
    IF d1 <> 0 OR d2 <> 0 THEN
        RAISE EXCEPTION '%: PARITY MISMATCH sift-pg=% pg-sift=%', label, d1, d2;
    END IF;
    RETURN label || ': parity OK';
END $$;

-- 1. Two-level per_fact on 31d cross-month rolling window (2025-11-15..2025-12-15)
SELECT check_plan(
    'twolevel_31d',
    $q$
    WITH per_event AS (
        SELECT e.id, e.member_id, en.grp, en.sub,
               avg(en.val) AS ev_val,
               count(e.id) FILTER (WHERE en.pol = 'pos') AS pos_cnt,
               count(e.id) AS entry_cnt
        FROM events e
        CROSS JOIN LATERAL jsonb_to_recordset(e.payload['entries']) AS en(grp text, sub text, pol text, val float8)
        WHERE e.removed_at IS NULL
          AND e.event_date >= DATE '2025-11-15' AND e.event_date <= DATE '2025-12-15'
          AND e.member_id IN (SELECT member_id FROM bucket_members WHERE removed_at IS NULL AND bucket_id IN (10))
          AND en.val IS NOT NULL
        GROUP BY e.id, e.member_id, en.grp, en.sub
    )
    SELECT grp, sub,
           round(avg(ev_val)::numeric, 6) AS avg_val,
           sum(pos_cnt)::bigint AS pos_cnt,
           sum(entry_cnt)::bigint AS entry_cnt,
           count(DISTINCT id) AS ev_cnt,
           count(DISTINCT member_id) AS mem_cnt
    FROM per_event
    GROUP BY grp, sub
    ORDER BY grp, sub
    $q$,
    1, 1
);

SELECT check_parity(
    'twolevel_31d',
    $q$
    WITH per_event AS (
        SELECT e.id, e.member_id, en.grp, en.sub,
               avg(en.val) AS ev_val,
               count(e.id) FILTER (WHERE en.pol = 'pos') AS pos_cnt,
               count(e.id) AS entry_cnt
        FROM events e
        CROSS JOIN LATERAL jsonb_to_recordset(e.payload['entries']) AS en(grp text, sub text, pol text, val float8)
        WHERE e.removed_at IS NULL
          AND e.event_date >= DATE '2025-11-15' AND e.event_date <= DATE '2025-12-15'
          AND e.member_id IN (SELECT member_id FROM bucket_members WHERE removed_at IS NULL AND bucket_id IN (10))
          AND en.val IS NOT NULL
        GROUP BY e.id, e.member_id, en.grp, en.sub
    )
    SELECT grp, sub,
           round(avg(ev_val)::numeric, 6) AS avg_val,
           sum(pos_cnt)::bigint AS pos_cnt,
           sum(entry_cnt)::bigint AS entry_cnt,
           count(DISTINCT id) AS ev_cnt,
           count(DISTINCT member_id) AS mem_cnt
    FROM per_event
    GROUP BY grp, sub
    ORDER BY grp, sub
    $q$
);

-- 2. Short rolling window (8d) + per_fact buckets [6.0, 8.0]
SELECT check_plan(
    'twolevel_8d_buckets',
    $q$
    WITH per_event AS (
        SELECT e.id, e.member_id, en.grp, en.sub,
               avg(en.val) AS ev_val
        FROM events e
        CROSS JOIN LATERAL jsonb_to_recordset(e.payload['entries']) AS en(grp text, sub text, pol text, val float8)
        WHERE e.removed_at IS NULL
          AND e.event_date >= DATE '2025-11-28' AND e.event_date <= DATE '2025-12-05'
          AND e.member_id IN (SELECT member_id FROM bucket_members WHERE removed_at IS NULL AND bucket_id IN (10))
          AND en.val IS NOT NULL
        GROUP BY e.id, e.member_id, en.grp, en.sub
    )
    SELECT grp, sub,
           count(*) FILTER (WHERE ev_val < 6.0) AS low_cnt,
           count(*) FILTER (WHERE ev_val >= 6.0 AND ev_val < 8.0) AS mid_cnt,
           count(*) FILTER (WHERE ev_val >= 8.0) AS high_cnt,
           count(DISTINCT id) AS ev_cnt
    FROM per_event
    GROUP BY grp, sub
    ORDER BY grp, sub
    $q$,
    1, 1
);

SELECT check_parity(
    'twolevel_8d_buckets',
    $q$
    WITH per_event AS (
        SELECT e.id, e.member_id, en.grp, en.sub,
               avg(en.val) AS ev_val
        FROM events e
        CROSS JOIN LATERAL jsonb_to_recordset(e.payload['entries']) AS en(grp text, sub text, pol text, val float8)
        WHERE e.removed_at IS NULL
          AND e.event_date >= DATE '2025-11-28' AND e.event_date <= DATE '2025-12-05'
          AND e.member_id IN (SELECT member_id FROM bucket_members WHERE removed_at IS NULL AND bucket_id IN (10))
          AND en.val IS NOT NULL
        GROUP BY e.id, e.member_id, en.grp, en.sub
    )
    SELECT grp, sub,
           count(*) FILTER (WHERE ev_val < 6.0) AS low_cnt,
           count(*) FILTER (WHERE ev_val >= 6.0 AND ev_val < 8.0) AS mid_cnt,
           count(*) FILTER (WHERE ev_val >= 8.0) AS high_cnt,
           count(DISTINCT id) AS ev_cnt
    FROM per_event
    GROUP BY grp, sub
    ORDER BY grp, sub
    $q$
);

-- 3. 3-arm rollup ((grp, sub) / (grp, NULL) / (NULL, NULL)) on 2d window
SELECT check_plan(
    'twolevel_2d_rollup',
    $q$
    SELECT grp, sub, round(avg(ev_val)::numeric, 6) AS avg_val, count(DISTINCT id) AS ev_cnt
    FROM (
        SELECT e.id, en.grp, en.sub, avg(en.val) AS ev_val
        FROM events e
        CROSS JOIN LATERAL jsonb_to_recordset(e.payload['entries']) AS en(grp text, sub text, pol text, val float8)
        WHERE e.removed_at IS NULL
          AND e.event_date >= DATE '2025-11-20' AND e.event_date <= DATE '2025-11-21'
          AND e.member_id IN (SELECT member_id FROM bucket_members WHERE removed_at IS NULL AND bucket_id IN (10))
          AND en.val IS NOT NULL
        GROUP BY e.id, en.grp, en.sub
    ) a
    GROUP BY grp, sub
    UNION ALL
    SELECT grp, NULL::text AS sub, round(avg(ev_val)::numeric, 6) AS avg_val, count(DISTINCT id) AS ev_cnt
    FROM (
        SELECT e.id, en.grp, avg(en.val) AS ev_val
        FROM events e
        CROSS JOIN LATERAL jsonb_to_recordset(e.payload['entries']) AS en(grp text, sub text, pol text, val float8)
        WHERE e.removed_at IS NULL
          AND e.event_date >= DATE '2025-11-20' AND e.event_date <= DATE '2025-11-21'
          AND e.member_id IN (SELECT member_id FROM bucket_members WHERE removed_at IS NULL AND bucket_id IN (10))
          AND en.val IS NOT NULL
        GROUP BY e.id, en.grp
    ) b
    GROUP BY grp
    UNION ALL
    SELECT NULL::text AS grp, NULL::text AS sub, round(avg(ev_val)::numeric, 6) AS avg_val, count(DISTINCT id) AS ev_cnt
    FROM (
        SELECT e.id, avg(en.val) AS ev_val
        FROM events e
        CROSS JOIN LATERAL jsonb_to_recordset(e.payload['entries']) AS en(grp text, sub text, pol text, val float8)
        WHERE e.removed_at IS NULL
          AND e.event_date >= DATE '2025-11-20' AND e.event_date <= DATE '2025-11-21'
          AND e.member_id IN (SELECT member_id FROM bucket_members WHERE removed_at IS NULL AND bucket_id IN (10))
          AND en.val IS NOT NULL
        GROUP BY e.id
    ) c
    ORDER BY 1 NULLS LAST, 2 NULLS LAST
    $q$,
    3, 3
);

SELECT check_parity(
    'twolevel_2d_rollup',
    $q$
    SELECT grp, sub, round(avg(ev_val)::numeric, 6) AS avg_val, count(DISTINCT id) AS ev_cnt
    FROM (
        SELECT e.id, en.grp, en.sub, avg(en.val) AS ev_val
        FROM events e
        CROSS JOIN LATERAL jsonb_to_recordset(e.payload['entries']) AS en(grp text, sub text, pol text, val float8)
        WHERE e.removed_at IS NULL
          AND e.event_date >= DATE '2025-11-20' AND e.event_date <= DATE '2025-11-21'
          AND e.member_id IN (SELECT member_id FROM bucket_members WHERE removed_at IS NULL AND bucket_id IN (10))
          AND en.val IS NOT NULL
        GROUP BY e.id, en.grp, en.sub
    ) a
    GROUP BY grp, sub
    UNION ALL
    SELECT grp, NULL::text AS sub, round(avg(ev_val)::numeric, 6) AS avg_val, count(DISTINCT id) AS ev_cnt
    FROM (
        SELECT e.id, en.grp, avg(en.val) AS ev_val
        FROM events e
        CROSS JOIN LATERAL jsonb_to_recordset(e.payload['entries']) AS en(grp text, sub text, pol text, val float8)
        WHERE e.removed_at IS NULL
          AND e.event_date >= DATE '2025-11-20' AND e.event_date <= DATE '2025-11-21'
          AND e.member_id IN (SELECT member_id FROM bucket_members WHERE removed_at IS NULL AND bucket_id IN (10))
          AND en.val IS NOT NULL
        GROUP BY e.id, en.grp
    ) b
    GROUP BY grp
    UNION ALL
    SELECT NULL::text AS grp, NULL::text AS sub, round(avg(ev_val)::numeric, 6) AS avg_val, count(DISTINCT id) AS ev_cnt
    FROM (
        SELECT e.id, avg(en.val) AS ev_val
        FROM events e
        CROSS JOIN LATERAL jsonb_to_recordset(e.payload['entries']) AS en(grp text, sub text, pol text, val float8)
        WHERE e.removed_at IS NULL
          AND e.event_date >= DATE '2025-11-20' AND e.event_date <= DATE '2025-11-21'
          AND e.member_id IN (SELECT member_id FROM bucket_members WHERE removed_at IS NULL AND bucket_id IN (10))
          AND en.val IS NOT NULL
        GROUP BY e.id
    ) c
    ORDER BY 1 NULLS LAST, 2 NULLS LAST
    $q$
);

-- 4. Single-level non-calendar-month rolling window hits Sift Scope Summary directly
SELECT check_plan(
    'single_level_rolling',
    $q$
    SELECT en.grp,
           round(avg(en.val)::numeric, 6) AS avg_v,
           count(*) FILTER (WHERE en.pol = 'pos') AS pos_n,
           count(*) AS tot_n
    FROM events e
    CROSS JOIN LATERAL jsonb_to_recordset(e.payload['entries']) AS en(grp text, sub text, pol text, val float8)
    WHERE e.removed_at IS NULL
      AND e.event_date >= DATE '2025-11-10' AND e.event_date <= DATE '2025-12-20'
      AND e.member_id IN (SELECT member_id FROM bucket_members WHERE removed_at IS NULL AND bucket_id IN (10))
    GROUP BY en.grp
    ORDER BY en.grp
    $q$,
    1, 1
);

SELECT check_parity(
    'single_level_rolling',
    $q$
    SELECT en.grp,
           round(avg(en.val)::numeric, 6) AS avg_v,
           count(*) FILTER (WHERE en.pol = 'pos') AS pos_n,
           count(*) AS tot_n
    FROM events e
    CROSS JOIN LATERAL jsonb_to_recordset(e.payload['entries']) AS en(grp text, sub text, pol text, val float8)
    WHERE e.removed_at IS NULL
      AND e.event_date >= DATE '2025-11-10' AND e.event_date <= DATE '2025-12-20'
      AND e.member_id IN (SELECT member_id FROM bucket_members WHERE removed_at IS NULL AND bucket_id IN (10))
    GROUP BY en.grp
    ORDER BY en.grp
    $q$
);

-- 5. MVCC DML overlay safety: unrefreshed INSERT falls back cleanly with 0/0 parity
INSERT INTO events (id, member_id, event_date, removed_at, payload)
VALUES (
    999999, 2, DATE '2025-11-25', NULL,
    '{"entries": [{"grp": "G0", "sub": "S0", "pol": "pos", "val": 9.9}, {"grp": "G0", "sub": "S0", "pol": "neg", "val": 5.1}]}'::jsonb
);

SELECT check_parity(
    'post_insert_overlay_twolevel',
    $q$
    WITH per_event AS (
        SELECT e.id, e.member_id, en.grp, en.sub,
               avg(en.val) AS ev_val,
               count(e.id) FILTER (WHERE en.pol = 'pos') AS pos_cnt,
               count(e.id) AS entry_cnt
        FROM events e
        CROSS JOIN LATERAL jsonb_to_recordset(e.payload['entries']) AS en(grp text, sub text, pol text, val float8)
        WHERE e.removed_at IS NULL
          AND e.event_date >= DATE '2025-11-15' AND e.event_date <= DATE '2025-12-15'
          AND e.member_id IN (SELECT member_id FROM bucket_members WHERE removed_at IS NULL AND bucket_id IN (10))
          AND en.val IS NOT NULL
        GROUP BY e.id, e.member_id, en.grp, en.sub
    )
    SELECT grp, sub,
           round(avg(ev_val)::numeric, 6) AS avg_val,
           sum(pos_cnt)::bigint AS pos_cnt,
           sum(entry_cnt)::bigint AS entry_cnt,
           count(DISTINCT id) AS ev_cnt,
           count(DISTINCT member_id) AS mem_cnt
    FROM per_event
    GROUP BY grp, sub
    ORDER BY grp, sub
    $q$
);

DROP FUNCTION check_plan(text, text, int, int);
DROP FUNCTION check_parity(text, text);
DROP TABLE events, bucket_members;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
