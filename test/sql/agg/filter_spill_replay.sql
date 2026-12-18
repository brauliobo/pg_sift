-- Aggregate FILTER (WHERE ...) with granule proof elision and frozen-group row spill.
-- Verifies exact native parity across both granule orders (partial-first and proven-TRUE-first),
-- low and high work_mem (with a high-memory decode-bytes elision control), non-spillable generic
-- aggregates on sift_col and sift_table, and FILTER-gated non-dict text arguments.
SET client_min_messages = warning;
SELECT NOT EXISTS (SELECT FROM pg_extension WHERE extname = 'pg_sift') AS needs_extension \gset
\if :needs_extension
CREATE EXTENSION pg_sift;
\endif

SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET sift.async_maintenance = off;
SET sift.gpu = off;
SET sift.agg_force = on;
SET hash_mem_multiplier = 1;

-- 1. Partial -> proven-TRUE -> proven-TRUE -> NULL granule order on sift_col.
CREATE TABLE facts_fwd (
    id int NOT NULL,
    category_id int NOT NULL,
    event_date int,
    flag_a int,
    value_num int NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO facts_fwd
SELECT i,
       CASE
           WHEN i < 8192 THEN i % 4096
           WHEN i < 16384 THEN 4096 + (i - 8192) % 4096
           WHEN i < 24576 THEN 8192 + (i - 16384) % 4096
           ELSE 12288 + (i - 24576) % 4096
       END,
       CASE WHEN i < 8192 THEN i % 50 WHEN i < 16384 THEN 200 WHEN i < 24576 THEN 300 ELSE NULL END,
       CASE WHEN i < 8192 THEN CASE WHEN i % 2 = 0 THEN NULL ELSE 0 END WHEN i < 16384 THEN 200 WHEN i < 24576 THEN 300 ELSE NULL END,
       i % 97
FROM generate_series(0, 32767) i;

CREATE INDEX facts_fwd_col ON facts_fwd USING sift_col (id, category_id, event_date, flag_a, value_num)
    WITH (key_order = 'event_date, id', preagg = 'off');
VACUUM (FREEZE, ANALYZE) facts_fwd;

-- 2. Proven-TRUE granule first on sift_col.
CREATE TABLE facts_rev (
    id int NOT NULL,
    category_id int NOT NULL,
    event_date int,
    value_num int NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO facts_rev
SELECT i,
       CASE WHEN i < 8192 THEN i ELSE 8192 + (i - 8192) % 4096 END,
       CASE WHEN i < 8192 THEN 10 ELSE 200 END,
       i % 97
FROM generate_series(0, 16383) i;

CREATE INDEX facts_rev_col ON facts_rev USING sift_col (id, category_id, event_date, value_num)
    WITH (key_order = 'event_date, id', preagg = 'off');
VACUUM (FREEZE, ANALYZE) facts_rev;

-- 3. Generic aggregate (jsonb_agg) on sift_col and sift_table.
CREATE TABLE facts_gen_col (
    id int NOT NULL,
    category_id int NOT NULL,
    event_date int,
    flag_a int,
    value_num int NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO facts_gen_col
SELECT i, 1,
       CASE WHEN i < 8192 THEN i % 50 ELSE 200 END,
       CASE WHEN i < 8192 THEN CASE WHEN i % 2 = 0 THEN NULL ELSE 0 END ELSE 200 END,
       i % 97
FROM generate_series(0, 16383) i;
ANALYZE facts_gen_col;
UPDATE facts_gen_col SET category_id = CASE WHEN id < 8192 THEN id % 4096 ELSE 4096 + (id - 8192) % 4096 END;
CREATE INDEX facts_gen_col_idx ON facts_gen_col USING sift_col (id, category_id, event_date, flag_a, value_num)
    WITH (key_order = 'event_date, id', preagg = 'off');
VACUUM (FREEZE) facts_gen_col;

CREATE TABLE facts_gen_tbl (
    id int NOT NULL,
    category_id int NOT NULL,
    event_date int,
    flag_a int,
    value_num int NOT NULL
) USING sift_table WITH (autovacuum_enabled = false);

INSERT INTO facts_gen_tbl
SELECT i, 1,
       CASE WHEN i < 8192 THEN i % 50 ELSE 200 END,
       CASE WHEN i < 8192 THEN CASE WHEN i % 2 = 0 THEN NULL ELSE 0 END ELSE 200 END,
       i % 97
FROM generate_series(0, 16383) i;
ANALYZE facts_gen_tbl;
UPDATE facts_gen_tbl SET category_id = CASE WHEN id < 8192 THEN id % 4096 ELSE 4096 + (id - 8192) % 4096 END;
VACUUM (FREEZE) facts_gen_tbl;

-- 4. FILTER-gated non-dict text argument on sift_col.
CREATE TABLE facts_txt (
    id int NOT NULL,
    category_id int NOT NULL,
    flag_a int NOT NULL,
    label text NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO facts_txt
SELECT i, 1, CASE WHEN i % 500 = 0 THEN 1 ELSE 0 END, 'payload_' || lpad(i::text, 20, '0')
FROM generate_series(0, 16383) i;
ANALYZE facts_txt;
UPDATE facts_txt SET category_id = id % 4096;
CREATE INDEX facts_txt_col ON facts_txt USING sift_col (id, category_id, flag_a, label)
    WITH (preagg = 'off');
VACUUM (FREEZE) facts_txt;

CREATE FUNCTION pg_temp.check_case(
    case_name text,
    wm text,
    q text,
    want_spill boolean
) RETURNS TABLE(name text, exact boolean, pushed boolean, spilled_ok boolean, decoded bigint)
LANGUAGE plpgsql AS $$
DECLARE
    exp_opts text := CASE WHEN current_setting('server_version_num')::int >= 180000 THEN 'ANALYZE, SIFT, TIMING OFF, FORMAT JSON' ELSE 'ANALYZE, VERBOSE, TIMING OFF, FORMAT JSON' END;
    p jsonb;
    a jsonb;
    diff_n bigint;
    spills bigint;
BEGIN
    PERFORM set_config('work_mem', wm, true);

    SET LOCAL enable_seqscan = on;
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_col_scan = off;
    SET LOCAL sift.enable_scan = off;
    EXECUTE 'CREATE TEMP TABLE expected AS ' || q;

    SET LOCAL enable_seqscan = off;
    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_col_scan = on;
    SET LOCAL sift.enable_scan = on;
    EXECUTE format('EXPLAIN (%s) CREATE TEMP TABLE actual AS %s', exp_opts, q) INTO p;

    SELECT count(*) INTO diff_n FROM (
        (TABLE expected EXCEPT ALL TABLE actual)
        UNION ALL
        (TABLE actual EXCEPT ALL TABLE expected)
    ) d;

    a := jsonb_path_query_first(p, 'strict $.** ? (@."Custom Plan Provider" == "Sift Aggregate" && @."Actual Loops" == 1)');
    spills := coalesce((a #>> '{Sift,I/O and Memory,Spill Count}')::bigint, 0);

    name := case_name;
    exact := diff_n = 0;
    pushed := a IS NOT NULL;
    spilled_ok := CASE WHEN want_spill THEN spills > 0 ELSE spills = 0 END;
    decoded := coalesce((a #>> '{Sift,Decode Bytes,Decoded Bytes}')::bigint, 0);

    DROP TABLE actual, expected;
    RETURN NEXT;
END $$;

CREATE TEMP TABLE results (
    name text PRIMARY KEY,
    exact boolean NOT NULL,
    pushed boolean NOT NULL,
    spilled_ok boolean NOT NULL,
    decoded bigint NOT NULL
);

INSERT INTO results
SELECT * FROM pg_temp.check_case(
    'fwd_spill_512k', '512kB',
    'SELECT category_id, count(*) AS total_n, count(*) FILTER (WHERE event_date >= 100) AS f1_n, sum(value_num) FILTER (WHERE event_date >= 100) AS f1_sum, count(*) FILTER (WHERE flag_a >= 100) AS f2_n FROM facts_fwd GROUP BY category_id',
    true
);

INSERT INTO results
SELECT * FROM pg_temp.check_case(
    'fwd_nospill_32m', '32MB',
    'SELECT category_id, count(*) AS total_n, count(*) FILTER (WHERE event_date >= 100) AS f1_n, sum(value_num) FILTER (WHERE event_date >= 100) AS f1_sum, count(*) FILTER (WHERE flag_a >= 100) AS f2_n FROM facts_fwd GROUP BY category_id',
    false
);

INSERT INTO results
SELECT * FROM pg_temp.check_case(
    'fwd_nospill_unelided_32m', '32MB',
    'SELECT category_id, count(*) AS total_n, count(*) FILTER (WHERE event_date % 2 = 0) AS f1_n, sum(value_num) FILTER (WHERE event_date % 2 = 0) AS f1_sum, count(*) FILTER (WHERE flag_a % 2 = 0) AS f2_n FROM facts_fwd GROUP BY category_id',
    false
);

INSERT INTO results
SELECT * FROM pg_temp.check_case(
    'rev_spill_256k', '256kB',
    'SELECT category_id, count(*) AS total_n, count(*) FILTER (WHERE event_date <= 50) AS f1_n, sum(value_num) FILTER (WHERE event_date <= 50) AS f1_sum FROM facts_rev GROUP BY category_id',
    true
);

INSERT INTO results
SELECT * FROM pg_temp.check_case(
    'gen_col_spill_64k', '64kB',
    'SELECT category_id, count(*) AS total_n, jsonb_array_length(jsonb_agg(value_num) FILTER (WHERE event_date >= 100)) AS f1_len, count(*) FILTER (WHERE flag_a >= 100) AS f2_n FROM facts_gen_col GROUP BY category_id',
    true
);

INSERT INTO results
SELECT * FROM pg_temp.check_case(
    'gen_tbl_spill_64k', '64kB',
    'SELECT category_id, count(*) AS total_n, jsonb_array_length(jsonb_agg(value_num) FILTER (WHERE event_date >= 100)) AS f1_len, count(*) FILTER (WHERE flag_a >= 100) AS f2_n FROM facts_gen_tbl GROUP BY category_id',
    true
);

INSERT INTO results
SELECT * FROM pg_temp.check_case(
    'gated_text_spill_64k', '64kB',
    'SELECT category_id, jsonb_array_length(jsonb_agg(label) FILTER (WHERE flag_a = 1)) AS jlen, count(*) AS n FROM facts_txt GROUP BY category_id',
    true
);

SELECT name, exact, pushed, spilled_ok FROM results ORDER BY name;

SELECT (SELECT decoded FROM results WHERE name = 'fwd_nospill_32m') > 0 AND
       (SELECT decoded FROM results WHERE name = 'fwd_nospill_32m') <
       (SELECT decoded FROM results WHERE name = 'fwd_nospill_unelided_32m') AS nospill_elided_bytes;

DROP TABLE results, facts_txt, facts_gen_tbl, facts_gen_col, facts_rev, facts_fwd;
\if :needs_extension
DROP EXTENSION pg_sift;
\endif
RESET client_min_messages;
