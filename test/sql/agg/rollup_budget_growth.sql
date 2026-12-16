-- Verify sparse dimension lookup tables stay bounded across work_mem settings
-- (direct table, materialized CTE, opaque CTE, pressure spill, dense contiguous control, and NULLs).
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET seq_page_cost = 100;
SET random_page_cost = 4;
SET hash_mem_multiplier = 2;

CREATE TEMP TABLE racks (port int, bank text);
CREATE TEMP TABLE pulses (seq int PRIMARY KEY, port int, volts int);
CREATE TEMP TABLE samples (
    stride int, shape text, mem text, n int, groups int, granules int,
    dim_bytes bigint, agg_bytes bigint, spill bigint
);

CREATE FUNCTION pg_temp.run_budget(stride int, shape text)
RETURNS void LANGUAGE plpgsql AS $$
DECLARE
    q text;
    mem text;
    doc jsonb;
    top jsonb;
BEGIN
    IF shape = 'direct' THEN
        q := 'SELECT r.bank, count(DISTINCT p.seq) AS ticks, sum(p.volts) AS energy FROM pulses p JOIN racks r USING (port) GROUP BY 1';
    ELSIF shape = 'buffered' THEN
        q := 'WITH wired AS MATERIALIZED (SELECT * FROM racks ORDER BY port) SELECT r.bank, count(DISTINCT p.seq) AS ticks, sum(p.volts) AS energy FROM pulses p JOIN wired r USING (port) GROUP BY 1';
    ELSIF shape = 'opaque' THEN
        q := 'WITH wired AS MATERIALIZED (SELECT port + 0 AS port, bank FROM racks ORDER BY port) SELECT r.bank, count(DISTINCT p.seq) AS ticks, sum(p.volts) AS energy FROM pulses p JOIN wired r USING (port) GROUP BY 1';
    ELSIF shape = 'pressure' THEN
        q := 'WITH wired AS MATERIALIZED (SELECT * FROM racks ORDER BY port) SELECT r.bank, count(DISTINCT p.volts) AS ticks, sum(p.volts) AS energy FROM pulses p JOIN wired r USING (port) GROUP BY 1';
    ELSIF shape = 'nulls_jump' THEN
        q := 'WITH wired AS MATERIALIZED (SELECT port + 0 AS port, bank FROM racks ORDER BY port NULLS LAST) SELECT r.bank, count(DISTINCT p.seq) AS ticks, sum(p.volts) AS energy FROM pulses p LEFT JOIN wired r USING (port) GROUP BY 1';
    ELSE
        RAISE EXCEPTION 'Unknown shape %', shape;
    END IF;

    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    EXECUTE 'CREATE TEMP TABLE expected AS ' || q;

    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    FOREACH mem IN ARRAY ARRAY['256kB', '64MB', '4000MB'] LOOP
        PERFORM set_config('work_mem', mem, true);
        EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON, TIMING OFF, BUFFERS) CREATE TEMP TABLE measured AS ' || q INTO doc;
        top := doc#>'{0,Plan}';
        IF top->>'Custom Plan Provider' IS DISTINCT FROM 'Sift Aggregate' OR
           EXISTS ((TABLE measured EXCEPT ALL TABLE expected) UNION ALL (TABLE expected EXCEPT ALL TABLE measured)) THEN
            RAISE EXCEPTION 'Parity or acceleration mismatch for %, %, %', stride, shape, mem;
        END IF;
        INSERT INTO samples VALUES (
            stride, shape, mem, (SELECT count(*) FROM racks), (top->>'Actual Rows')::numeric::int,
            (top#>>'{Sift,Granules,Scanned}')::int,
            (top#>>'{Sift,Memory Components,Dimensions Peak}')::bigint,
            (top#>>'{Sift,I/O and Memory,Peak Memory}')::bigint,
            (top#>>'{Sift,I/O and Memory,Spill Bytes}')::bigint
        );
        DROP TABLE measured;
    END LOOP;
    DROP TABLE expected;
END $$;

-- 1. Dense contiguous control (stride = 1)
ALTER TABLE racks ADD PRIMARY KEY (port);
INSERT INTO racks SELECT i, 'node-' || i % 7 FROM generate_series(1, 1024) i;
INSERT INTO pulses SELECT k, 1 + k % 1024, hashint4(k) FROM generate_series(1, 32768) k;
CREATE INDEX pulse_col ON pulses USING sift_col (seq, port, volts) WITH (preagg = 'off');
VACUUM (FREEZE, ANALYZE) racks, pulses;
SELECT pg_temp.run_budget(1, 'buffered') AS ok \gset

-- 2. Sparse integer keys (stride = 6200): direct, materialized CTE, opaque CTE, and pressure spill
DROP INDEX pulse_col;
TRUNCATE racks, pulses;
INSERT INTO racks SELECT i * 6200, 'node-' || i % 7 FROM generate_series(1, 1024) i;
INSERT INTO pulses SELECT k, 6200 * (1 + k % 1024), hashint4(k) FROM generate_series(1, 32768) k;
CREATE INDEX pulse_col ON pulses USING sift_col (seq, port, volts) WITH (preagg = 'off');
VACUUM (FREEZE, ANALYZE) racks, pulses;
SELECT pg_temp.run_budget(6200, 'direct') AS ok \gset
SELECT pg_temp.run_budget(6200, 'buffered') AS ok \gset
SELECT pg_temp.run_budget(6200, 'opaque') AS ok \gset
SELECT pg_temp.run_budget(6200, 'pressure') AS ok \gset

-- 3. Prefix-dense then sparse jump + NULL keys & NULL payload (LEFT JOIN)
DROP INDEX pulse_col;
ALTER TABLE racks DROP CONSTRAINT racks_pkey;
ALTER TABLE racks ALTER COLUMN port DROP NOT NULL;
TRUNCATE racks, pulses;
INSERT INTO racks SELECT i, 'node-' || i % 7 FROM generate_series(1, 128) i;
INSERT INTO racks SELECT 100000 + i * 6200, CASE WHEN i % 17 = 0 THEN NULL ELSE 'node-' || i % 7 END FROM generate_series(1, 895) i;
INSERT INTO racks VALUES (NULL, 'null-port');
INSERT INTO pulses SELECT k,
    CASE WHEN k % 29 = 0 THEN NULL
         WHEN k % 5 = 0 THEN 1 + k % 128
         ELSE 100000 + 6200 * (1 + k % 895) END,
    hashint4(k)
FROM generate_series(1, 16384) k;
CREATE INDEX pulse_col ON pulses USING sift_col (seq, port, volts) WITH (preagg = 'off');
VACUUM (FREEZE, ANALYZE) racks, pulses;
SELECT pg_temp.run_budget(6200, 'nulls_jump') AS ok \gset

SELECT stride, shape,
       count(*) = 3 AS all_mems,
       bool_and(granules >= 1 AND dim_bytes > 0 AND agg_bytes >= dim_bytes) AS live_counters,
       max(dim_bytes) <= 2 * min(dim_bytes) AS dim_bounded
FROM samples
GROUP BY stride, shape
ORDER BY stride, shape;

-- Dense contiguous control stays strictly smaller than sparse hash form; pressure spills at 256kB.
SELECT
    (SELECT max(dim_bytes) FROM samples WHERE stride = 1 AND shape = 'buffered') <
    (SELECT min(dim_bytes) FROM samples WHERE stride = 6200 AND shape = 'direct') AS dense_smaller_than_hash,
    (SELECT max(dim_bytes) FROM samples WHERE stride = 6200 AND shape IN ('buffered', 'opaque', 'pressure')) <=
    2 * (SELECT min(dim_bytes) FROM samples WHERE stride = 6200 AND shape = 'direct') AS cte_matches_direct,
    (SELECT spill > 0 FROM samples WHERE stride = 6200 AND shape = 'pressure' AND mem = '256kB') AS pressure_spills;

DROP FUNCTION pg_temp.run_budget(int, text);
DROP TABLE samples, racks, pulses;
RESET client_min_messages;
RESET max_parallel_workers_per_gather;
RESET max_parallel_maintenance_workers;
RESET jit;
RESET seq_page_cost;
RESET random_page_cost;
RESET hash_mem_multiplier;
