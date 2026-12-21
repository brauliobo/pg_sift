-- Disjoint col_delta updates outside the query's scope members and time span
-- must be pruned in replace_part() so Sift Scope Summary reports zero corrected
-- rows and keeps delta caches active (no bypass: column_delta), while
-- overlapping deltas are still applied with exact parity.

LOAD 'pg_sift';
SET client_min_messages = warning;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;

CREATE TABLE mem1 (
    id serial PRIMARY KEY,
    entity_id int NOT NULL,
    g_id int NOT NULL,
    deleted_at timestamptz
);
INSERT INTO mem1 (entity_id, g_id, deleted_at)
SELECT g, 10, NULL::timestamptz FROM generate_series(1, 20) g
UNION ALL
SELECT g, 20, NULL::timestamptz FROM generate_series(21, 200) g;
CREATE UNIQUE INDEX mem1_active_pairs ON mem1 (g_id, entity_id) WHERE deleted_at IS NULL;

CREATE TABLE facts (
    id bigint PRIMARY KEY,
    entity_id int NOT NULL,
    ts date NOT NULL,
    deleted_at timestamptz,
    val int NOT NULL
);
INSERT INTO facts (id, entity_id, ts, deleted_at, val)
SELECT
    g,
    ((g - 1) % 200) + 1,
    date '2024-01-01' + ((g * 3) % 1080),
    NULL,
    (g % 100)
FROM generate_series(1, 32000) g;

CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, ts, deleted_at, val)
WITH (key_order = 'entity_id, ts', preagg = 'off');

CREATE INDEX scope_a ON facts USING sift_scope (entity_id, ts)
WITH (
    base = facts_col,
    pairs = 'mem1(entity_id, g_id) using mem1_active_pairs',
    measures = 'val'
) WHERE deleted_at IS NULL;

ANALYZE mem1, facts;

CREATE FUNCTION pg_temp.explain_lines(stmt text) RETURNS SETOF text LANGUAGE plpgsql AS $$
DECLARE r text;
BEGIN
    FOR r IN EXECUTE stmt LOOP
        RETURN NEXT r;
    END LOOP;
END;
$$;

CREATE FUNCTION pg_temp.check_scope_delta(label text, expect_clean boolean) RETURNS void LANGUAGE plpgsql AS $$
DECLARE
    q text := $q$
        SELECT count(*)::bigint AS n_rows, count(DISTINCT f.entity_id)::bigint AS n_ents
        FROM facts f
        WHERE f.deleted_at IS NULL
          AND f.ts >= '2026-08-01'::date AND f.ts <= '2026-08-31'::date
          AND f.entity_id IN (SELECT entity_id FROM mem1 WHERE deleted_at IS NULL AND g_id = 10)
    $q$;
    v_srv int := current_setting('server_version_num')::int;
    plan_txt text;
    cd_rows int;
    has_bypass boolean;
    diff_cnt int;
BEGIN
    EXECUTE format('CREATE TEMP TABLE pg_temp.res_on ON COMMIT DROP AS %s', q);
    PERFORM set_config('sift.enable_agg', 'off', true);
    PERFORM set_config('sift.enable_scan', 'off', true);
    PERFORM set_config('sift.enable_col_scan', 'off', true);
    EXECUTE format('CREATE TEMP TABLE pg_temp.res_off ON COMMIT DROP AS %s', q);
    PERFORM set_config('sift.enable_agg', 'on', true);
    PERFORM set_config('sift.enable_scan', 'on', true);
    PERFORM set_config('sift.enable_col_scan', 'on', true);

    SELECT count(*) INTO diff_cnt FROM (
        (SELECT * FROM pg_temp.res_on EXCEPT ALL SELECT * FROM pg_temp.res_off)
        UNION ALL
        (SELECT * FROM pg_temp.res_off EXCEPT ALL SELECT * FROM pg_temp.res_on)
    ) d;
    IF diff_cnt <> 0 THEN
        RAISE EXCEPTION '[%] PARITY MISMATCH: % differing rows', label, diff_cnt;
    END IF;
    DROP TABLE pg_temp.res_on, pg_temp.res_off;

    IF NOT expect_clean OR v_srv < 180000 THEN
        RETURN;
    END IF;

    EXECUTE 'SELECT string_agg(x, E''\n'') FROM (SELECT * FROM pg_temp.explain_lines(' || quote_literal('EXPLAIN (ANALYZE, BUFFERS, SIFT) ' || q) || ') AS x) t' INTO plan_txt;
    EXECUTE 'SELECT string_agg(x, E''\n'') FROM (SELECT * FROM pg_temp.explain_lines(' || quote_literal('EXPLAIN (ANALYZE, BUFFERS, SIFT) ' || q) || ') AS x) t' INTO plan_txt;

    IF plan_txt NOT LIKE '%Custom Scan (Sift Scope Summary)%' THEN
        RAISE EXCEPTION '[%] EXPECTED Sift Scope Summary', label;
    END IF;
    cd_rows := COALESCE((SELECT (regexp_match(plan_txt, 'Column Delta Rows Corrected: ([0-9]+)'))[1]::int), 0);
    has_bypass := plan_txt LIKE '%bypass: column_delta%';
    IF cd_rows > 0 OR has_bypass THEN
        RAISE EXCEPTION '[%] UNRELATED COL_DELTA POLLUTED SCOPE SUMMARY: cd_rows=%, bypass_col_delta=%',
            label, cd_rows, has_bypass;
    END IF;
END;
$$;

SELECT pg_temp.check_scope_delta('clean_baseline', true);

-- Soft-delete 200 rows in 2024 on unrelated entities (151..200).
UPDATE facts
SET deleted_at = now()
WHERE id IN (
    SELECT id FROM facts
    WHERE entity_id >= 151 AND ts >= '2024-01-01'::date AND ts <= '2024-06-30'::date
    ORDER BY id
    LIMIT 200
);

SELECT pg_temp.check_scope_delta('after_disjoint_2024_soft_deletes', true);

-- Overlapping soft-delete inside g_id=10 and 2026-08 must still preserve parity.
UPDATE facts
SET deleted_at = now()
WHERE id IN (
    SELECT id FROM facts
    WHERE entity_id <= 20 AND ts >= '2026-08-01'::date AND ts <= '2026-08-31'::date
    ORDER BY id
    LIMIT 10
);

SELECT pg_temp.check_scope_delta('after_overlapping_soft_deletes', false);

DROP TABLE facts, mem1;
