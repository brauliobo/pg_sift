-- GROUP BY ... LIMIT K locks the hash table at K groups (spec.lock_k), so
-- scan_cost must not inflate with work_mem and generic aggregates must not be
-- refused on the uncapped group count.
\set ON_ERROR_STOP on
CREATE EXTENSION IF NOT EXISTS pg_sift;
LOAD 'pg_sift';
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET sift.explain_refusals = on;

DROP TABLE IF EXISTS lock_k_facts CASCADE;

CREATE TABLE lock_k_facts (
    id   int NOT NULL,
    k1   int NOT NULL,
    dim1 text NOT NULL,
    val  float8 NOT NULL,
    pad  text NOT NULL
);

INSERT INTO lock_k_facts (id, k1, dim1, val, pad)
SELECT
    g,
    1 + ((g - 1) % 50000),
    't' || (g % 5),
    (g % 100)::float8 / 10.0,
    repeat('x', 100)
FROM generate_series(1, 100000) AS g; -- 100k rows push uncapped group count well above LIMIT K so lock_k gating is exercised

CREATE INDEX lock_k_facts_col ON lock_k_facts USING sift_col (id, k1, dim1, val);

VACUUM ANALYZE lock_k_facts;

DO $$
DECLARE
    q_spill text := $q$
        SELECT k1, count(*) AS cnt
        FROM lock_k_facts
        GROUP BY k1
        LIMIT 10
    $q$;
    q_gen text := $q$
        SELECT k1, count(*) AS cnt, array_agg(dim1) AS dims
        FROM lock_k_facts
        GROUP BY k1
        LIMIT 10
    $q$;
    sc_64mb  numeric;
    sc_2mb   numeric;
    p_gen    jsonb;
    sift_gen boolean;
    why_gen  text;
    cnt_off  int;
    cnt_on   int;
BEGIN
    SET LOCAL work_mem = '64MB';
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    EXECUTE format('SELECT count(*) FROM (%s) t', q_spill) INTO cnt_off;
    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    EXECUTE format('SELECT count(*) FROM (%s) t', q_spill) INTO cnt_on;
    IF cnt_off <> 10 OR cnt_on <> 10 THEN
        RAISE EXCEPTION 'Row count mismatch: off=% on=%', cnt_off, cnt_on;
    END IF;

    SET LOCAL work_mem = '64MB';
    SELECT scan_cost::numeric INTO sc_64mb FROM sift.explain_why(q_spill) WHERE arm = 'single' LIMIT 1;

    SET LOCAL work_mem = '2MB';
    SELECT scan_cost::numeric INTO sc_2mb FROM sift.explain_why(q_spill) WHERE arm = 'single' LIMIT 1;

    IF sc_2mb > sc_64mb * 1.5 OR sc_2mb < sc_64mb * 0.5 THEN
        RAISE EXCEPTION 'lock_k scan_cost depends on work_mem: 2MB=% 64MB=%', round(sc_2mb, 1), round(sc_64mb, 1);
    END IF;

    SET LOCAL work_mem = '1MB';
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) ' || q_gen INTO p_gen;
    sift_gen := position('Sift Aggregate' IN p_gen::text) > 0;
    SELECT string_agg(format('arm=%s used=%s slug=%s', arm, used, slug), '; ')
    INTO why_gen
    FROM sift.explain_why(q_gen);

    IF NOT sift_gen THEN
        RAISE EXCEPTION 'array_agg with LIMIT refused under small work_mem: %', why_gen;
    END IF;

    RAISE NOTICE 'lock_k scan_cost: 64MB=% 2MB=% ratio=%', round(sc_64mb, 1), round(sc_2mb, 1), round(sc_2mb / GREATEST(sc_64mb, 1), 2);
    RAISE NOTICE 'lock_k array_agg: sift=%', sift_gen;
END;
$$;

DROP TABLE lock_k_facts;
DROP EXTENSION pg_sift;
