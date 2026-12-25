\set ON_ERROR_STOP 1

SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE mem_sj_preagg (
    scope_id int NOT NULL,
    entity_id int NOT NULL,
    deleted_at timestamptz
);
CREATE INDEX mem_sj_preagg_active ON mem_sj_preagg (scope_id, entity_id) WHERE deleted_at IS NULL;
INSERT INTO mem_sj_preagg SELECT 1, g, NULL FROM generate_series(1, 20) g;
INSERT INTO mem_sj_preagg SELECT 1, g, NULL FROM generate_series(1, 5) g;
INSERT INTO mem_sj_preagg SELECT 2, g, NULL FROM generate_series(15, 35) g;

CREATE TABLE facts_sj_preagg (
    id bigserial PRIMARY KEY,
    entity_id int NOT NULL,
    ts date NOT NULL,
    deleted_at timestamptz,
    k1 text,
    val double precision
);

INSERT INTO facts_sj_preagg (entity_id, ts, k1, val)
SELECT ((g - 1) % 40) + 1,
       date '2026-01-01' + (((g * 7) % 120) || ' days')::interval,
       CASE WHEN g % 10 = 0 THEN NULL ELSE 'g' || (g % 4) END,
       CASE WHEN g % 12 = 0 THEN NULL ELSE ((g % 10) + 1)::float8 END
FROM generate_series(1, 5000) g;

CREATE INDEX facts_sj_preagg_col ON facts_sj_preagg USING sift_col (id, entity_id, ts, deleted_at, k1, val)
    WITH (key_order = 'entity_id, ts');

CREATE INDEX facts_sj_preagg_idx ON facts_sj_preagg USING sift_preagg (entity_id, date_trunc('month'::text, ts::timestamp without time zone), k1)
    WITH (
        base = facts_sj_preagg_col,
        measures = 'count(*), sum(val), avg(val)',
        granularity = granule
    ) WHERE deleted_at IS NULL;

ANALYZE mem_sj_preagg;
ANALYZE facts_sj_preagg;

-- Parity vs heap for IN and EXISTS (semi-join semantics with duplicate rows in mem_sj_preagg)
DO $$
DECLARE
    q_in text := $q$
        SELECT f.k1, count(*) AS c, sum(f.val) AS s, avg(f.val) AS a
        FROM facts_sj_preagg f
        WHERE f.deleted_at IS NULL AND f.ts >= '2026-01-01' AND f.ts <= '2026-03-31'
          AND f.entity_id IN (SELECT entity_id FROM mem_sj_preagg WHERE scope_id = 1 AND deleted_at IS NULL)
        GROUP BY 1
    $q$;
    q_exists text := $q$
        SELECT f.k1, count(*) AS c, sum(f.val) AS s, avg(f.val) AS a
        FROM facts_sj_preagg f
        WHERE f.deleted_at IS NULL AND f.ts >= '2026-01-01' AND f.ts <= '2026-03-31'
          AND EXISTS (
              SELECT 1 FROM mem_sj_preagg m
              WHERE m.entity_id = f.entity_id AND m.scope_id = 1 AND m.deleted_at IS NULL
          )
        GROUP BY 1
    $q$;
    q text;
    tag text;
    d1 int;
    d2 int;
    plan_j jsonb;
BEGIN
    FOREACH tag IN ARRAY ARRAY['in', 'exists'] LOOP
        q := CASE WHEN tag = 'in' THEN q_in ELSE q_exists END;

        PERFORM set_config('sift.enable_agg', 'off', true);
        PERFORM set_config('sift.enable_scan', 'off', true);
        PERFORM set_config('sift.enable_col_scan', 'off', true);
        DROP TABLE IF EXISTS _sj_off;
        EXECUTE 'CREATE TEMP TABLE _sj_off AS ' || q;

        PERFORM set_config('sift.enable_agg', 'on', true);
        PERFORM set_config('sift.enable_scan', 'on', true);
        PERFORM set_config('sift.enable_col_scan', 'on', true);
        DROP TABLE IF EXISTS _sj_on;
        EXECUTE 'CREATE TEMP TABLE _sj_on AS ' || q;

        SELECT count(*) INTO d1 FROM (
            SELECT k1, c, round(s::numeric, 8), round(a::numeric, 8) FROM _sj_off
            EXCEPT ALL
            SELECT k1, c, round(s::numeric, 8), round(a::numeric, 8) FROM _sj_on
        ) x;
        SELECT count(*) INTO d2 FROM (
            SELECT k1, c, round(s::numeric, 8), round(a::numeric, 8) FROM _sj_on
            EXCEPT ALL
            SELECT k1, c, round(s::numeric, 8), round(a::numeric, 8) FROM _sj_off
        ) x;
        IF d1 + d2 <> 0 THEN
            RAISE EXCEPTION '% parity mismatch: off-on=%, on-off=%', tag, d1, d2;
        END IF;

        IF current_setting('server_version_num')::int >= 180000 THEN
            EXECUTE 'EXPLAIN (ANALYZE, SIFT, FORMAT JSON) ' || q INTO plan_j;
            IF position('"Derived Index": "facts_sj_preagg_idx"' in plan_j::text) = 0 THEN
                RAISE EXCEPTION '% did not bind facts_sj_preagg_idx (provider=%)',
                    tag, plan_j->0->'Plan'->>'Custom Plan Provider';
            END IF;
        END IF;

        RAISE NOTICE '% ok', tag;
    END LOOP;
END $$;

DROP TABLE facts_sj_preagg CASCADE;
DROP TABLE mem_sj_preagg CASCADE;
