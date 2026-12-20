-- Parallel aggregate over a partial sift_col index whose indexed col_delta
-- directory is fetched into the worker's part_cx via cdview_read must keep
-- the attached directory buffer alive across MemoryContextReset(m->part_cx).
CREATE EXTENSION IF NOT EXISTS pg_sift;

CREATE TABLE par_cdview_t (
    id bigint PRIMARY KEY,
    dim_id int NOT NULL,
    ts timestamptz NOT NULL,
    val jsonb NOT NULL,
    deleted_at timestamptz
);

SELECT setseed(0.42);
INSERT INTO par_cdview_t (id, dim_id, ts, val, deleted_at)
SELECT
    g,
    1 + (random() * 199)::int,
    TIMESTAMPTZ '2025-01-01 00:00:00+00' + ((random() * 200 * 86400)::int || ' seconds')::interval,
    jsonb_build_object('a', (random() * 100)::int, 'b', 'x'),
    CASE WHEN random() < 0.05 THEN now() ELSE NULL END
FROM generate_series(1, 50000) g;

CREATE INDEX par_cdview_t_idx ON par_cdview_t USING sift_col (dim_id, ts, id, val)
    WHERE deleted_at IS NULL;

DO $$
DECLARE
    r int;
    next_id bigint := 50001;
    max_id bigint;
BEGIN
    FOR r IN 1..10 LOOP
        INSERT INTO par_cdview_t (id, dim_id, ts, val, deleted_at)
        SELECT
            g,
            1 + (random() * 199)::int,
            TIMESTAMPTZ '2025-01-01 00:00:00+00' + ((random() * 200 * 86400)::int || ' seconds')::interval,
            jsonb_build_object('a', (random() * 100)::int, 'b', 'x'),
            NULL
        FROM generate_series(next_id, next_id + 569) g;
        next_id := next_id + 570;

        max_id := next_id - 1;
        UPDATE par_cdview_t
        SET
            val = jsonb_build_object('a', (random() * 100)::int, 'r', r),
            deleted_at = CASE WHEN random() < 0.15 THEN now() ELSE deleted_at END
        WHERE id IN (
            SELECT 1 + (random() * (max_id - 1))::bigint
            FROM generate_series(1, 1300)
        );
        PERFORM sift.maintain('par_cdview_t_idx');
    END LOOP;
END $$;

BEGIN ISOLATION LEVEL REPEATABLE READ;
SET LOCAL max_parallel_workers_per_gather = 4;
SET LOCAL parallel_setup_cost = 0;
SET LOCAL parallel_tuple_cost = 0;
SET LOCAL min_parallel_table_scan_size = 0;
SET LOCAL sift.enable_agg = on;
CREATE TEMP TABLE t_s AS
SELECT dim_id, date_trunc('day', ts)::date AS d, count(DISTINCT id) AS d_cnt, sum((val->>'a')::int) AS s_val
FROM par_cdview_t WHERE deleted_at IS NULL GROUP BY dim_id, d;
SET LOCAL sift.enable_agg = off;
CREATE TEMP TABLE t_p AS
SELECT dim_id, date_trunc('day', ts)::date AS d, count(DISTINCT id) AS d_cnt, sum((val->>'a')::int) AS s_val
FROM par_cdview_t WHERE deleted_at IS NULL GROUP BY dim_id, d;
SELECT count(*) > 0 AS has_groups,
       count(*) FILTER (WHERE s.d_cnt IS DISTINCT FROM p.d_cnt) AS diff_d,
       count(*) FILTER (WHERE s.s_val IS DISTINCT FROM p.s_val) AS diff_s
FROM t_s s FULL JOIN t_p p USING (dim_id, d);
ROLLBACK;

DROP TABLE par_cdview_t;
DROP EXTENSION pg_sift;
