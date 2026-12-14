-- Wave 9 Track 1B (T1-12): Expanded aggregate FILTER (WHERE ...) over stored preagg cells
-- (multiple filtered aggregates, date_trunc('day') dim, uuid dim, bool/text/int dims).
SET client_min_messages = warning;
CREATE EXTENSION IF NOT EXISTS pg_sift;

CREATE TEMP TABLE t1b_flt (
    id       int4 NOT NULL,
    grp_id   int4 NOT NULL,
    tag      text NOT NULL,
    flag     bool NOT NULL,
    ev_date  date NOT NULL,
    uid      uuid NOT NULL,
    val      int4 NOT NULL
);

INSERT INTO t1b_flt
SELECT g,
       (g % 6) + 1,
       (ARRAY['p', 'q', 'r'])[(g % 3) + 1],
       (g % 2 = 0),
       DATE '2025-01-01' + (g % 10),
       ('00000000-0000-0000-0000-00000000000' || ((g % 3) + 1))::uuid,
       (g * 17) % 100
FROM generate_series(1, 4096) g;

CREATE INDEX t1b_flt_col ON t1b_flt
    USING sift_col (grp_id, tag, flag, ev_date, uid, val);

CREATE INDEX t1b_flt_pa ON t1b_flt
    USING sift_preagg (grp_id, tag, flag, date_trunc('day', ev_date::timestamp), uid) INCLUDE (val)
    WITH (measures = 'count(*), sum(val), min(val), max(val)', granularity = 'granule', base = 't1b_flt_col');

VACUUM ANALYZE t1b_flt;

CREATE OR REPLACE FUNCTION pg_temp.check_parity(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE d int;
BEGIN
    EXECUTE 'SET LOCAL sift.enable_agg = on';
    EXECUTE 'SET LOCAL enable_seqscan = off';
    EXECUTE 'CREATE TEMP TABLE _s ON COMMIT DROP AS ' || q;
    EXECUTE 'SET LOCAL sift.enable_agg = off';
    EXECUTE 'CREATE TEMP TABLE _p ON COMMIT DROP AS ' || q;
    SELECT count(*) INTO d FROM (
        (SELECT * FROM _s EXCEPT ALL SELECT * FROM _p)
        UNION ALL
        (SELECT * FROM _p EXCEPT ALL SELECT * FROM _s)
    ) x;
    RETURN CASE WHEN d = 0 THEN 'OK' ELSE 'DIFF(' || d || ')' END;
END $$;

CREATE OR REPLACE FUNCTION pg_temp.plan_json(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE j jsonb;
BEGIN
    EXECUTE 'SET LOCAL sift.enable_agg = on';
    EXECUTE 'SET LOCAL enable_seqscan = off';
    EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON) ' || q INTO j;
    RETURN j::text;
END $$;

-- 12a. Multiple filtered aggregates across text, bool, date_day, and compound predicates
SELECT pg_temp.check_parity($$
    SELECT grp_id,
           count(*) AS c_all,
           count(*) FILTER (WHERE tag = 'p') AS c_p,
           sum(val) FILTER (WHERE flag AND tag IN ('p', 'q')) AS s_flag_pq,
           min(val) FILTER (WHERE ev_date >= DATE '2025-01-05') AS min_late,
           max(val) FILTER (WHERE tag <> 'r' AND ev_date < DATE '2025-01-08') AS max_nr_mid,
           sum(val) FILTER (WHERE ev_date < DATE '2025-01-05' AND NOT flag) AS s_early_nf
    FROM t1b_flt
    GROUP BY 1 ORDER BY 1
$$) AS multi_filter_parity;

SELECT (p ~ 'Sift.*Aggregate') AS uses_sift_agg,
       (p ~ '"Derived Index": "t1b_flt_pa"') AS picks_flt_pa,
       (p ~ '"Answered From Stored Aggregates": [1-9]') AS uses_preagg_filter
FROM (
    SELECT pg_temp.plan_json($$
        SELECT grp_id,
               count(*) AS c_all,
               count(*) FILTER (WHERE tag = 'p') AS c_p,
               sum(val) FILTER (WHERE flag AND tag IN ('p', 'q')) AS s_flag_pq,
               min(val) FILTER (WHERE ev_date >= DATE '2025-01-05') AS min_late,
               max(val) FILTER (WHERE tag <> 'r' AND ev_date < DATE '2025-01-08') AS max_nr_mid,
               sum(val) FILTER (WHERE ev_date < DATE '2025-01-05' AND NOT flag) AS s_early_nf
        FROM t1b_flt
        GROUP BY 1
    $$) AS p
) q;

DROP TABLE t1b_flt;
DROP EXTENSION pg_sift;
