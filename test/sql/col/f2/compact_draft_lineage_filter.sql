-- Regression test: F2 compaction full/hybrid transform-draft capture,
-- legacy lineage, row-drop/freeze filtering, epoch bucket ensure,
-- and transform-resolve chain packing.

\set ON_ERROR_STOP on
\timing off

CREATE EXTENSION IF NOT EXISTS pg_sift;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE facts (
    id      integer NOT NULL,
    bucket  integer NOT NULL,
    dt      date NOT NULL,
    tag     text COLLATE "C" NOT NULL,
    val     integer NOT NULL
);

INSERT INTO facts (id, bucket, dt, tag, val)
SELECT
    g,
    g % 7,
    date '2025-01-01' + (g % 90),
    't_' || (g % 19)::text,
    (g % 53) + 1
FROM generate_series(1, 2000) AS g;

VACUUM (FREEZE, ANALYZE) facts;

CREATE INDEX facts_col_idx ON facts USING sift_col (id, bucket, dt, tag, val)
    WITH (key_order = 'id', preagg = 'off', track_changes = 'ctid');
CREATE INDEX facts_pa_part ON facts USING sift_preagg (bucket, tag) INCLUDE (val)
    WITH (granularity = 'part', refresh = 'manual');
CREATE INDEX facts_pa_gran ON facts USING sift_preagg (bucket, tag) INCLUDE (val)
    WITH (granularity = 'granule', refresh = 'manual');

-- Batch 1: append new string dictionary entries + compact + refresh
INSERT INTO facts (id, bucket, dt, tag, val)
SELECT
    2000 + g,
    g % 7,
    date '2025-02-01' + (g % 60),
    't_new_' || (g % 13)::text,
    (g % 41) + 5
FROM generate_series(1, 1500) AS g;

-- Rolled-back inserts to exercise aborted-row dropping in compaction row filters
BEGIN;
INSERT INTO facts (id, bucket, dt, tag, val)
SELECT 90000 + g, g % 7, date '2025-03-01', 't_abort_' || (g % 5)::text, 999
FROM generate_series(1, 300) AS g;
ROLLBACK;

-- Deletes (DV excision) and updates (col_delta folding) across existing rows
DELETE FROM facts WHERE id % 9 = 0;
UPDATE facts SET val = val + 11, tag = 't_upd_' || (id % 5)::text WHERE id % 11 = 0;

VACUUM (ANALYZE) facts;
SELECT sift.maintain('facts_col_idx');
SELECT sift.maintain('facts_pa_part');
SELECT sift.maintain('facts_pa_gran');

-- Batch 2: second compaction hop to exercise multi-hop transform_resolve + dict composition
INSERT INTO facts (id, bucket, dt, tag, val)
SELECT
    4000 + g,
    g % 7,
    date '2025-04-01' + (g % 45),
    't_hop2_' || (g % 11)::text,
    (g % 37) + 2
FROM generate_series(1, 1200) AS g;

DELETE FROM facts WHERE id BETWEEN 500 AND 800;
UPDATE facts SET val = val + 3 WHERE id BETWEEN 2100 AND 2400;

VACUUM (ANALYZE) facts;
SELECT sift.maintain('facts_col_idx');
SELECT sift.maintain('facts_pa_part');
SELECT sift.maintain('facts_pa_gran');

-- Structural index verification
SELECT sift.col_verify('facts_col_idx', true);

DO $$
DECLARE
    q_name   text;
    q_sql    text;
    plan_txt text;
    plan_ln  text;
    n_diff   bigint;
    q_list   text[][] := ARRAY[
        ARRAY['preagg_bucket_tag', $Q$
            SELECT bucket, tag, count(*) AS cnt, sum(val) AS s_val
            FROM facts
            GROUP BY bucket, tag
            ORDER BY 1, 2
        $Q$],
        ARRAY['filtered_date_range', $Q$
            SELECT bucket, count(*) AS cnt, sum(val) AS s_val, min(val) AS mn_val, max(val) AS mx_val
            FROM facts
            WHERE dt >= date '2025-02-01' AND dt < date '2025-04-15'
            GROUP BY bucket
            ORDER BY 1
        $Q$],
        ARRAY['filtered_tag_in', $Q$
            SELECT bucket, tag, count(*) AS cnt, sum(val) AS s_val
            FROM facts
            WHERE tag IN ('t_0', 't_new_1', 't_upd_2', 't_hop2_3')
            GROUP BY bucket, tag
            ORDER BY 1, 2
        $Q$]
    ];
    i int;
BEGIN
    CREATE TEMP TABLE _ref (r text) ON COMMIT DROP;
    CREATE TEMP TABLE _sft (r text) ON COMMIT DROP;

    FOR i IN 1 .. array_length(q_list, 1) LOOP
        q_name := q_list[i][1];
        q_sql  := q_list[i][2];

        TRUNCATE _ref, _sft;

        EXECUTE 'SET LOCAL sift.enable_agg = off';
        EXECUTE 'SET LOCAL sift.enable_scan = off';
        EXECUTE 'SET LOCAL sift.enable_col_scan = off';
        EXECUTE 'INSERT INTO _ref SELECT to_jsonb(t)::text FROM (' || q_sql || ') t';

        EXECUTE 'SET LOCAL sift.enable_agg = on';
        EXECUTE 'SET LOCAL sift.enable_scan = on';
        EXECUTE 'SET LOCAL sift.enable_col_scan = on';

        plan_txt := '';
        FOR plan_ln IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q_sql LOOP
            plan_txt := plan_txt || plan_ln || E'\n';
        END LOOP;
        IF plan_txt !~ 'Custom Scan \(Sift ' THEN
            RAISE EXCEPTION '[compact_draft_lineage_filter:%] expected Sift custom scan in plan:%', q_name, E'\n' || plan_txt;
        END IF;

        EXECUTE 'INSERT INTO _sft SELECT to_jsonb(t)::text FROM (' || q_sql || ') t';

        SELECT count(*) INTO n_diff FROM (
            (SELECT r FROM _ref EXCEPT ALL SELECT r FROM _sft)
            UNION ALL
            (SELECT r FROM _sft EXCEPT ALL SELECT r FROM _ref)
        ) d;

        IF n_diff <> 0 THEN
            RAISE EXCEPTION '[compact_draft_lineage_filter:%] PARITY MISMATCH (% differing rows)', q_name, n_diff;
        END IF;

        RAISE NOTICE '[compact_draft_lineage_filter:%] PASS (% rows)', q_name, (SELECT count(*) FROM _sft);
    END LOOP;
END $$;

DROP TABLE facts;
DROP EXTENSION pg_sift;
