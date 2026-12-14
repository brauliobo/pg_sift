-- Wave 9 Track 2A: T2-1 (multiple correlated EXISTS test_dims beside outer unnest),
-- T2-2 (closing RIGHT JOIN + test_dims + EXISTS), T2-6 (2-lookup EXISTS + safe residuals),
-- T2-7 (LEFT/SEMI/ANTI ON vs WHERE predicate routing).
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET seq_page_cost = 1000;
SET random_page_cost = 1000;

CREATE TABLE w9_dim_a (
    code    text PRIMARY KEY,
    bucket  text NOT NULL,
    active  bool NOT NULL
);
INSERT INTO w9_dim_a VALUES
    ('c0', 'b_alpha', true),
    ('c1', 'b_alpha', true),
    ('c2', 'b_beta',  true),
    ('c3', 'b_gamma', false);

CREATE TABLE w9_dim_b (
    bucket  text PRIMARY KEY,
    tier    text NOT NULL,
    weight  int4 NOT NULL
);
INSERT INTO w9_dim_b VALUES
    ('b_alpha', 't_hi', 10),
    ('b_beta',  't_lo', 5),
    ('b_gamma', 't_hi', 2);

CREATE TABLE w9_dim_r (
    grp_id  int4 PRIMARY KEY,
    label   text NOT NULL,
    lim     int4 NOT NULL
);
INSERT INTO w9_dim_r VALUES
    (1, 'g1', 5),
    (2, 'g2', 10),
    (3, 'g3', 15),
    (4, 'g4', 20),
    (5, 'g5', 25),
    (6, 'g6', 30),
    (7, 'g7_unmatched', 35);

CREATE TABLE w9_dim_l1 (
    id      int4 PRIMARY KEY,
    grp_id  int4 NOT NULL,
    mark    int4 NOT NULL
);
INSERT INTO w9_dim_l1
SELECT g, (g % 6) + 1, (g % 4) + 1 FROM generate_series(1, 30) g;

CREATE TABLE w9_dim_l2 (
    id      int4 PRIMARY KEY,
    grp_id  int4 NOT NULL,
    cap     int4 NOT NULL
);
INSERT INTO w9_dim_l2
SELECT g, (g % 6) + 1, (g % 3) + 1 FROM generate_series(1, 24) g;

CREATE TABLE w9_dim_f (
    grp_id  int4 NOT NULL,
    lim     int4 NOT NULL,
    hi      int4 NOT NULL
);
INSERT INTO w9_dim_f VALUES (1, 10, 20), (2, 12, 22), (3, 18, 28), (4, 5, 15);

CREATE TABLE w9_fact (
    id      int4 PRIMARY KEY,
    grp_id  int4 NOT NULL,
    l1_id   int4 NOT NULL,
    val_num int4 NOT NULL,
    metrics jsonb NOT NULL,
    items   jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO w9_fact
SELECT g,
       (g % 6) + 1,
       (g % 30) + 1,
       (g % 25) + 1,
       jsonb_build_object('m1', (g % 9) + 1, 'm2', ((g * 2) % 9) + 1),
       jsonb_build_array(
           jsonb_build_object('code', 'c' || (g % 4), 'bucket', CASE g % 3 WHEN 0 THEN 'b_alpha' WHEN 1 THEN 'b_beta' ELSE 'b_gamma' END, 'val', (g % 7) + 1),
           jsonb_build_object('code', 'c' || ((g + 1) % 4), 'bucket', CASE (g + 1) % 3 WHEN 0 THEN 'b_alpha' WHEN 1 THEN 'b_beta' ELSE 'b_gamma' END, 'val', ((g + 2) % 7) + 1)
       )
FROM generate_series(1, 1200) g;

CREATE INDEX w9_fact_col ON w9_fact USING sift_col (id, grp_id, l1_id, val_num, metrics, items)
    WITH (paths = 'metrics.* int4, items[].code text, items[].bucket text, items[].val int4');
VACUUM ANALYZE w9_fact, w9_dim_a, w9_dim_b, w9_dim_r, w9_dim_l1, w9_dim_l2, w9_dim_f;

CREATE FUNCTION w9_plan(sql text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE j json;
BEGIN
    EXECUTE 'EXPLAIN (FORMAT JSON) ' || sql INTO j;
    RETURN j::text;
END $$;

CREATE FUNCTION w9_parity(sql text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE n_a int; n_b int;
BEGIN
    SET LOCAL sift.enable_agg = on;
    EXECUTE 'CREATE TEMP TABLE _w9_on ON COMMIT DROP AS ' || sql;
    SET LOCAL sift.enable_agg = off;
    EXECUTE 'CREATE TEMP TABLE _w9_off ON COMMIT DROP AS ' || sql;
    SELECT count(*) INTO n_a FROM (SELECT * FROM _w9_on EXCEPT ALL SELECT * FROM _w9_off) d;
    SELECT count(*) INTO n_b FROM (SELECT * FROM _w9_off EXCEPT ALL SELECT * FROM _w9_on) d;
    DROP TABLE _w9_on, _w9_off;
    IF n_a <> 0 OR n_b <> 0 THEN
        RAISE EXCEPTION 'parity mismatch: on-off=% off-on=%', n_a, n_b;
    END IF;
    RETURN 'OK';
END $$;

-- T2-1: >= 2 correlated EXISTS (jsonb_to_recordset + lookup) beside outer unnest
SELECT (w9_plan(q) ~ 'Sift.*Aggregate') AS pushed, w9_parity(q) AS parity
FROM (VALUES ($$
    SELECT f.grp_id, kv.key AS mkey, count(*) AS cnt, sum(kv.value::int4) AS total
    FROM w9_fact f
    CROSS JOIN LATERAL jsonb_each_text(f.metrics) AS kv(key, value)
    WHERE EXISTS (
        SELECT 1
        FROM jsonb_to_recordset(f.items) AS it(code text, bucket text, val int4)
        LEFT JOIN w9_dim_a a ON a.code = it.code
        WHERE COALESCE(a.bucket, it.bucket) = 'b_alpha' AND it.val >= 2
    )
    AND EXISTS (
        SELECT 1
        FROM jsonb_to_recordset(f.items) AS it2(code text, bucket text, val int4)
        LEFT JOIN w9_dim_b b ON b.bucket = it2.bucket
        WHERE COALESCE(b.tier, 'none') = 't_lo' AND it2.val <= 6
    )
    GROUP BY 1, 2
    ORDER BY 1, 2
$$)) AS t(q);

-- T2-2: Closing RIGHT JOIN + test_dim + EXISTS (1 main RIGHT dim + test_dim)
SELECT (w9_plan(q) ~ 'Sift.*Aggregate') AS pushed, w9_parity(q) AS parity
FROM (VALUES ($$
    SELECT r.label, kv.key AS mkey, count(f.id) AS cnt, coalesce(sum(f.val_num), 0) AS total
    FROM (
        SELECT f.id, f.grp_id, f.val_num, kv.key
        FROM w9_fact f
        CROSS JOIN LATERAL jsonb_each_text(f.metrics) AS kv(key, value)
        WHERE EXISTS (
            SELECT 1
            FROM jsonb_to_recordset(f.items) AS it(code text, bucket text, val int4)
            LEFT JOIN w9_dim_a a ON a.code = it.code
            WHERE a.bucket = 'b_beta' AND it.val >= 3
        )
    ) f(id, grp_id, val_num, key)
    RIGHT JOIN w9_dim_r r ON r.grp_id = f.grp_id
    CROSS JOIN LATERAL (VALUES (COALESCE(f.key, 'none'))) AS kv(key)
    GROUP BY 1, 2
    ORDER BY 1, 2
$$)) AS t(q);

-- T2-2b: Closing RIGHT JOIN + 2 test_dims (verifies closing_right_dim stays stable after appending test_dims)
SELECT (w9_plan(q) ~ 'Sift.*Aggregate') AS pushed, w9_parity(q) AS parity
FROM (VALUES ($$
    SELECT r.label, count(f.id) AS cnt, coalesce(sum(f.val_num), 0) AS total
    FROM (
        SELECT f.id, f.grp_id, f.val_num, kv.key
        FROM w9_fact f
        CROSS JOIN LATERAL jsonb_each_text(f.metrics) AS kv(key, value)
        WHERE EXISTS (
            SELECT 1
            FROM jsonb_to_recordset(f.items) AS it(code text, bucket text, val int4)
            LEFT JOIN w9_dim_a a ON a.code = it.code
            WHERE a.bucket = 'b_alpha' AND it.val >= 2
        )
        AND EXISTS (
            SELECT 1
            FROM jsonb_to_recordset(f.items) AS it2(code text, bucket text, val int4)
            LEFT JOIN w9_dim_b b ON b.bucket = it2.bucket
            WHERE b.tier = 't_lo' AND it2.val <= 6
        )
    ) f(id, grp_id, val_num, key)
    RIGHT JOIN w9_dim_r r ON r.grp_id = f.grp_id
    GROUP BY 1
    ORDER BY 1
$$)) AS t(q);

-- T2-6: 2-lookup EXISTS (chained LEFT lookups + INNER lookup with ON filter) beside outer unnest
SELECT (w9_plan(q) ~ 'Sift.*Aggregate') AS pushed, w9_parity(q) AS parity
FROM (VALUES ($$
    SELECT f.grp_id, kv.key AS mkey, count(*) AS cnt, sum(f.val_num) AS total
    FROM w9_fact f
    CROSS JOIN LATERAL jsonb_each_text(f.metrics) AS kv(key, value)
    WHERE EXISTS (
        SELECT 1
        FROM jsonb_to_recordset(f.items) AS it(code text, bucket text, val int4)
        LEFT JOIN w9_dim_a a ON a.code = it.code AND a.active = true
        LEFT JOIN w9_dim_b b ON b.bucket = COALESCE(a.bucket, it.bucket)
        WHERE COALESCE(b.tier, 'none') = 't_hi' AND b.weight >= 5 AND it.val >= 2
    )
    GROUP BY 1, 2
    ORDER BY 1, 2
$$)) AS t(q);

-- T2-6b: 2-lookup INNER JOIN EXISTS beside outer unnest
SELECT (w9_plan(q) ~ 'Sift.*Aggregate') AS pushed, w9_parity(q) AS parity
FROM (VALUES ($$
    SELECT f.grp_id, kv.key AS mkey, count(*) AS cnt, sum(f.val_num) AS total
    FROM w9_fact f
    CROSS JOIN LATERAL jsonb_each_text(f.metrics) AS kv(key, value)
    WHERE EXISTS (
        SELECT 1
        FROM jsonb_to_recordset(f.items) AS it(code text, bucket text, val int4)
        JOIN w9_dim_a a ON a.code = it.code AND a.active = true
        JOIN w9_dim_b b ON b.bucket = a.bucket
        WHERE b.weight >= 5
    )
    GROUP BY 1, 2
    ORDER BY 1, 2
$$)) AS t(q);

-- T2-7a: LEFT + SEMI + ANTI with ON vs WHERE predicates (pushed into Sift Aggregate)
SELECT (w9_plan(q) ~ 'Sift.*Aggregate') AS pushed, w9_parity(q) AS parity
FROM (VALUES ($$
    SELECT f.grp_id, count(*) AS cnt, sum(COALESCE(l1.mark, 0)) AS msum
    FROM w9_fact f
    LEFT JOIN w9_dim_l1 l1 ON l1.id = f.l1_id AND l1.mark <= f.val_num
    WHERE EXISTS (
        SELECT 1 FROM w9_dim_f df WHERE df.grp_id = f.grp_id AND f.val_num >= df.lim
    )
    AND NOT EXISTS (
        SELECT 1 FROM w9_dim_f df2 WHERE df2.grp_id = f.grp_id AND f.val_num > df2.hi
    )
    AND COALESCE(l1.mark, 0) <= 3
    GROUP BY 1
    ORDER BY 1
$$)) AS t(q);

-- T2-7b: Second LEFT JOIN ON referencing first LEFT JOIN dim + fact must NOT be misrouted as a key of first LEFT JOIN
SELECT w9_parity(q) AS parity
FROM (VALUES ($$
    SELECT f.grp_id, count(*) AS cnt, sum(COALESCE(l1.mark, 0)) AS msum, sum(COALESCE(l2.cap, 0)) AS csum
    FROM w9_fact f
    LEFT JOIN w9_dim_l1 l1 ON l1.id = f.l1_id
    LEFT JOIN w9_dim_l2 l2 ON l2.id = f.l1_id AND l1.mark = f.grp_id
    GROUP BY 1
    ORDER BY 1
$$)) AS t(q);

DROP FUNCTION w9_parity(text);
DROP FUNCTION w9_plan(text);
DROP TABLE w9_fact, w9_dim_f, w9_dim_l2, w9_dim_l1, w9_dim_r, w9_dim_b, w9_dim_a;
