-- Granule-level derived_preagg with high residual raw granules runs in parallel
-- workers instead of being forced serial by the leader-only gate.
-- Also verifies exact parity and coverage counters vs serial, including after
-- deletes and updates in covered granules.

\set QUIET on
SET client_min_messages = warning;

SET jit = off;
SET max_parallel_maintenance_workers = 0;

CREATE TABLE par_dp_facts (
    id int PRIMARY KEY,
    entity_id int NOT NULL,
    ts date NOT NULL,
    doc jsonb NOT NULL
);

INSERT INTO par_dp_facts
SELECT
    g,
    (g % 200) + 1,
    DATE '2025-01-01' + (g % 90),
    jsonb_build_object(
        'm',
        jsonb_build_object(
            'k1', (g % 10)::double precision,
            'k2', ((g + 3) % 10)::double precision,
            'k3', ((g + 7) % 10)::double precision
        )
    )
FROM generate_series(1, 30000) g;

CREATE INDEX par_dp_col ON par_dp_facts USING sift_col (id, entity_id, ts, doc)
    WITH (key_order = 'entity_id, ts', paths = 'doc.m.* float8');
CREATE INDEX par_dp_preagg ON par_dp_facts USING sift_preagg (entity_id, date_trunc('month', ts::timestamp))
    WITH (base = par_dp_col, unnest = 'doc.m.*', measures = 'avg(value), count(distinct id)', granularity = granule);

INSERT INTO par_dp_facts
SELECT
    g,
    (g % 200) + 1,
    DATE '2025-01-01' + (g % 90),
    jsonb_build_object(
        'm',
        jsonb_build_object(
            'k1', (g % 10)::double precision,
            'k2', ((g + 3) % 10)::double precision,
            'k3', ((g + 7) % 10)::double precision
        )
    )
FROM generate_series(30001, 100000) g; -- 70k residual rows after the first 30k covered rows exceed the parallel worker threshold

SELECT sift.maintain('par_dp_col') IS NOT NULL AS maintained;
ANALYZE par_dp_facts;

DO $$
DECLARE
    q text := $q$
        SELECT r.key, avg((r.value #>> '{}')::double precision) AS v, count(*) AS c
        FROM par_dp_facts f
        CROSS JOIN LATERAL jsonb_each(f.doc['m']) AS r(key, value)
        GROUP BY r.key
    $q$;
    p_ser text := '';
    p_par text := '';
    w_plan int;
    w_launch int;
    s_dir int; s_res int;
    p_dir int; p_res int;
    diff_cnt int;
    rec record;
BEGIN
    IF current_setting('server_version_num')::int < 180000 THEN
        RETURN;
    END IF;
    SET LOCAL work_mem = '64MB';
    SET LOCAL parallel_setup_cost = 0;
    SET LOCAL parallel_tuple_cost = 0;
    SET LOCAL min_parallel_table_scan_size = 0;
    SET LOCAL min_parallel_index_scan_size = 0;

    -- Serial reference
    SET LOCAL max_parallel_workers_per_gather = 0;
    EXECUTE 'CREATE TEMP TABLE dp_ser ON COMMIT DROP AS ' || q;
    FOR rec IN EXECUTE 'EXPLAIN (ANALYZE, VERBOSE) ' || q LOOP
        p_ser := p_ser || rec."QUERY PLAN" || E'\n';
    END LOOP;

    -- Parallel run
    SET LOCAL max_parallel_workers_per_gather = 4;
    EXECUTE 'CREATE TEMP TABLE dp_par ON COMMIT DROP AS ' || q;
    FOR rec IN EXECUTE 'EXPLAIN (ANALYZE, VERBOSE) ' || q LOOP
        p_par := p_par || rec."QUERY PLAN" || E'\n';
    END LOOP;

    SELECT count(*) INTO diff_cnt FROM (
        (SELECT to_jsonb(t1)::text FROM dp_ser t1 EXCEPT ALL SELECT to_jsonb(t2)::text FROM dp_par t2)
        UNION ALL
        (SELECT to_jsonb(t2)::text FROM dp_par t2 EXCEPT ALL SELECT to_jsonb(t1)::text FROM dp_ser t1)
    ) d;
    IF diff_cnt <> 0 THEN
        RAISE EXCEPTION 'serial/parallel mismatch: diff=%', diff_cnt;
    END IF;

    w_plan := COALESCE((regexp_match(p_par, 'Workers Planned:\s*([0-9]+)'))[1]::int, 0);
    w_launch := COALESCE((regexp_match(p_par, 'Workers Launched:\s*([0-9]+)'))[1]::int, 0);
    s_dir := COALESCE((regexp_match(p_ser, '([0-9]+) direct granules'))[1]::int, -1);
    s_res := COALESCE((regexp_match(p_ser, '([0-9]+) residual granules'))[1]::int, -1);
    p_dir := COALESCE((regexp_match(p_par, '([0-9]+) direct granules'))[1]::int, -1);
    p_res := COALESCE((regexp_match(p_par, '([0-9]+) residual granules'))[1]::int, -1);

    IF w_plan < 1 OR w_launch < 1 THEN
        RAISE EXCEPTION 'expected parallel workers, got planned=% launched=%:%', w_plan, w_launch, E'\n' || p_par;
    END IF;
    IF s_res <= s_dir THEN
        RAISE EXCEPTION 'setup expected residual > direct, got direct=% residual=%', s_dir, s_res;
    END IF;
    IF p_dir <> s_dir OR p_res <> s_res THEN
        RAISE EXCEPTION 'coverage mismatch: serial(direct=%, residual=%) vs parallel(direct=%, residual=%)',
            s_dir, s_res, p_dir, p_res;
    END IF;
    RAISE NOTICE 'mixed ok: planned>=1 launched>=1 coverage_match=true';
END $$;

-- Deletes and updates in covered granules
DELETE FROM par_dp_facts WHERE id % 100 = 0 AND id <= 30000;
UPDATE par_dp_facts SET doc = jsonb_set(doc, '{m,k1}', '99'::jsonb) WHERE id % 100 = 1 AND id <= 30000;

DO $$
DECLARE
    q text := $q$
        SELECT r.key, avg((r.value #>> '{}')::double precision) AS v, count(*) AS c
        FROM par_dp_facts f
        CROSS JOIN LATERAL jsonb_each(f.doc['m']) AS r(key, value)
        GROUP BY r.key
    $q$;
    diff_cnt int;
BEGIN
    IF current_setting('server_version_num')::int < 180000 THEN
        RETURN;
    END IF;
    SET LOCAL work_mem = '64MB';
    SET LOCAL parallel_setup_cost = 0;
    SET LOCAL parallel_tuple_cost = 0;
    SET LOCAL min_parallel_table_scan_size = 0;
    SET LOCAL min_parallel_index_scan_size = 0;

    SET LOCAL max_parallel_workers_per_gather = 0;
    EXECUTE 'CREATE TEMP TABLE dp_dml_ser ON COMMIT DROP AS ' || q;
    SET LOCAL max_parallel_workers_per_gather = 4;
    EXECUTE 'CREATE TEMP TABLE dp_dml_par ON COMMIT DROP AS ' || q;

    SELECT count(*) INTO diff_cnt FROM (
        (SELECT to_jsonb(t1)::text FROM dp_dml_ser t1 EXCEPT ALL SELECT to_jsonb(t2)::text FROM dp_dml_par t2)
        UNION ALL
        (SELECT to_jsonb(t2)::text FROM dp_dml_par t2 EXCEPT ALL SELECT to_jsonb(t1)::text FROM dp_dml_ser t1)
    ) d;
    IF diff_cnt <> 0 THEN
        RAISE EXCEPTION 'dml serial/parallel mismatch: diff=%', diff_cnt;
    END IF;
    RAISE NOTICE 'dml parity ok';
END $$;

DROP TABLE par_dp_facts CASCADE;

\set QUIET off
SELECT 'ok' AS status;
