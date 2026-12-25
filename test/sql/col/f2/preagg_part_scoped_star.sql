-- Default granularity='part' plain sift_preagg serves scoped star joins with
-- Scope Route part pruning instead of refusing with [derived_shape].
\set ON_ERROR_STOP on
SET client_min_messages = warning;

CREATE SCHEMA preagg_part_scoped_star_t;
SET search_path = preagg_part_scoped_star_t, public;

CREATE TABLE mem1 (
    scope_id int NOT NULL,
    ent_id   int NOT NULL,
    PRIMARY KEY (scope_id, ent_id)
) WITH (autovacuum_enabled = false);

INSERT INTO mem1
SELECT (e - 1) / 2 + 1, e
FROM generate_series(1, 80) e;

CREATE TABLE facts (
    id     bigserial PRIMARY KEY,
    ent_id int NOT NULL,
    dt     date NOT NULL,
    c1     int NOT NULL,
    c2     int NOT NULL,
    v1     int NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO facts (ent_id, dt, c1, c2, v1)
SELECT
    ((g - 1) / 1000) + 1,
    DATE '2025-01-01' + ((g - 1) % 30),
    ((g - 1) % 4) + 1,
    ((g - 1) % 5) + 1,
    (g % 10) + 1
FROM generate_series(1, 40000) g;

CREATE INDEX facts_col_idx ON facts USING sift_col (ent_id, dt, c1, c2, v1);
SELECT * FROM sift.maintain('preagg_part_scoped_star_t.facts_col_idx') \g /dev/null

INSERT INTO facts (ent_id, dt, c1, c2, v1)
SELECT
    40 + ((g - 1) / 1000) + 1,
    DATE '2025-01-01' + ((g - 1) % 30),
    ((g - 1) % 4) + 1,
    ((g - 1) % 5) + 1,
    (g % 10) + 1
FROM generate_series(1, 40000) g;

SELECT * FROM sift.maintain('preagg_part_scoped_star_t.facts_col_idx') \g /dev/null

CREATE INDEX facts_scope_a ON facts USING sift_scope (ent_id, dt)
    WITH (base = 'facts_col_idx', pairs = 'preagg_part_scoped_star_t.mem1(ent_id, scope_id)', dims = 'c1', measures = 'v1');

CREATE INDEX facts_preagg_a ON facts USING sift_preagg (ent_id, c2)
    WITH (base = 'facts_col_idx', measures = 'count(*), sum(v1)', granularity = 'part');
SELECT * FROM sift.maintain('preagg_part_scoped_star_t.facts_preagg_a') \g /dev/null

ANALYZE facts;
ANALYZE mem1;

DO $$
DECLARE
    n_prob int;
    d1 int;
    d2 int;
    line text;
    plan_text text := '';
    stored_grans int;
    scanned_grans int;
    kept_grans int;
    total_grans int;
BEGIN
    SELECT count(*) INTO n_prob
    FROM (
        SELECT * FROM sift.check('preagg_part_scoped_star_t.facts_col_idx', true)
        UNION ALL
        SELECT * FROM sift.check('preagg_part_scoped_star_t.facts_scope_a', true)
        UNION ALL
        SELECT * FROM sift.check('preagg_part_scoped_star_t.facts_preagg_a', true)
    ) t;
    IF n_prob <> 0 THEN
        RAISE EXCEPTION 'sift.check failed with % problem(s)', n_prob;
    END IF;

    CREATE TEMP TABLE res_on ON COMMIT DROP AS
    SELECT f.c2, count(*) AS cnt, sum(f.v1) AS s1
    FROM facts f
    JOIN mem1 m ON m.ent_id = f.ent_id
    WHERE m.scope_id IN (1, 2, 3, 4, 5, 6, 7, 8, 9, 10)
    GROUP BY f.c2;

    PERFORM set_config('sift.enable_agg', 'off', true);
    CREATE TEMP TABLE res_off ON COMMIT DROP AS
    SELECT f.c2, count(*) AS cnt, sum(f.v1) AS s1
    FROM facts f
    JOIN mem1 m ON m.ent_id = f.ent_id
    WHERE m.scope_id IN (1, 2, 3, 4, 5, 6, 7, 8, 9, 10)
    GROUP BY f.c2;
    PERFORM set_config('sift.enable_agg', 'on', true);

    SELECT count(*) INTO d1 FROM (SELECT * FROM res_on EXCEPT ALL SELECT * FROM res_off) t;
    SELECT count(*) INTO d2 FROM (SELECT * FROM res_off EXCEPT ALL SELECT * FROM res_on) t;
    IF d1 <> 0 OR d2 <> 0 THEN
        RAISE EXCEPTION 'parity mismatch: on-off=%, off-on=%', d1, d2;
    END IF;

    IF current_setting('server_version_num')::int >= 180000 THEN
        FOR line IN
            EXPLAIN (ANALYZE, BUFFERS, SIFT)
            SELECT f.c2, count(*) AS cnt, sum(f.v1) AS s1
            FROM facts f
            JOIN mem1 m ON m.ent_id = f.ent_id
            WHERE m.scope_id IN (1, 2, 3, 4, 5, 6, 7, 8, 9, 10)
            GROUP BY f.c2
        LOOP
            plan_text := plan_text || line || E'\n';
        END LOOP;

        IF plan_text NOT LIKE '%Scope Route: facts_scope_a%' THEN
            RAISE EXCEPTION 'expected Scope Route: facts_scope_a in plan:%', E'\n' || plan_text;
        END IF;
        IF plan_text NOT LIKE '%Derived Index: facts_preagg_a%' THEN
            RAISE EXCEPTION 'expected Derived Index: facts_preagg_a in plan:%', E'\n' || plan_text;
        END IF;
        IF plan_text LIKE '%derived_shape%' THEN
            RAISE EXCEPTION 'unexpected derived_shape refusal in plan:%', E'\n' || plan_text;
        END IF;

        stored_grans := COALESCE((regexp_match(plan_text, '([0-9]+) answered from stored aggregates'))[1]::int, 0);
        scanned_grans := COALESCE((regexp_match(plan_text, 'Granules: [0-9]+ considered, ([0-9]+) scanned'))[1]::int, -1);
        kept_grans := COALESCE((regexp_match(plan_text, 'Scope Granules Kept:[[:space:]]*([0-9]+)'))[1]::int, 0);
        total_grans := COALESCE((regexp_match(plan_text, 'Scope Granules Total:[[:space:]]*([0-9]+)'))[1]::int, 0);

        IF stored_grans < 1 OR scanned_grans <> 0 THEN
            RAISE EXCEPTION 'expected stored preagg with 0 raw scans (stored=%, scanned=%):%',
                stored_grans, scanned_grans, E'\n' || plan_text;
        END IF;
        IF kept_grans <= 0 OR total_grans <= 0 OR stored_grans >= total_grans THEN
            RAISE EXCEPTION 'expected Scope Route part pruning to skip untouched part (stored=%, kept=%, total=%):%',
                stored_grans, kept_grans, total_grans, E'\n' || plan_text;
        END IF;
    END IF;
END $$;

-- Verify parity and part-level preagg reuse on sift_table as well.
CREATE TABLE facts_tbl (
    id     bigint NOT NULL,
    ent_id int NOT NULL,
    dt     date NOT NULL,
    c1     int NOT NULL,
    c2     int NOT NULL,
    v1     int NOT NULL
) USING sift_table WITH (autovacuum_enabled = false);

INSERT INTO facts_tbl
SELECT id, ent_id, dt, c1, c2, v1 FROM facts WHERE ent_id <= 40;
SELECT * FROM sift.maintain('preagg_part_scoped_star_t.facts_tbl') \g /dev/null

INSERT INTO facts_tbl
SELECT id, ent_id, dt, c1, c2, v1 FROM facts WHERE ent_id > 40;
SELECT * FROM sift.maintain('preagg_part_scoped_star_t.facts_tbl') \g /dev/null

CREATE INDEX facts_tbl_scope_a ON facts_tbl USING sift_scope (ent_id, dt)
    WITH (pairs = 'preagg_part_scoped_star_t.mem1(ent_id, scope_id)', dims = 'c1', measures = 'v1');

CREATE INDEX facts_tbl_preagg_a ON facts_tbl USING sift_preagg (ent_id, c2)
    WITH (measures = 'count(*), sum(v1)', granularity = 'part');
SELECT * FROM sift.maintain('preagg_part_scoped_star_t.facts_tbl_preagg_a') \g /dev/null

ANALYZE facts_tbl;

DO $$
DECLARE
    d1 int;
    d2 int;
    line text;
    plan_text text := '';
    stored_grans int;
    scanned_grans int;
BEGIN
    CREATE TEMP TABLE res_tbl_on ON COMMIT DROP AS
    SELECT f.c2, count(*) AS cnt, sum(f.v1) AS s1
    FROM facts_tbl f
    JOIN mem1 m ON m.ent_id = f.ent_id
    WHERE m.scope_id IN (1, 2, 3, 4, 5, 6, 7, 8, 9, 10)
    GROUP BY f.c2;

    PERFORM set_config('sift.enable_agg', 'off', true);
    CREATE TEMP TABLE res_tbl_off ON COMMIT DROP AS
    SELECT f.c2, count(*) AS cnt, sum(f.v1) AS s1
    FROM facts_tbl f
    JOIN mem1 m ON m.ent_id = f.ent_id
    WHERE m.scope_id IN (1, 2, 3, 4, 5, 6, 7, 8, 9, 10)
    GROUP BY f.c2;
    PERFORM set_config('sift.enable_agg', 'on', true);

    SELECT count(*) INTO d1 FROM (SELECT * FROM res_tbl_on EXCEPT ALL SELECT * FROM res_tbl_off) t;
    SELECT count(*) INTO d2 FROM (SELECT * FROM res_tbl_off EXCEPT ALL SELECT * FROM res_tbl_on) t;
    IF d1 <> 0 OR d2 <> 0 THEN
        RAISE EXCEPTION 'sift_table parity mismatch: on-off=%, off-on=%', d1, d2;
    END IF;

    IF current_setting('server_version_num')::int >= 180000 THEN
        FOR line IN
            EXPLAIN (ANALYZE, BUFFERS, SIFT)
            SELECT f.c2, count(*) AS cnt, sum(f.v1) AS s1
            FROM facts_tbl f
            JOIN mem1 m ON m.ent_id = f.ent_id
            WHERE m.scope_id IN (1, 2, 3, 4, 5, 6, 7, 8, 9, 10)
            GROUP BY f.c2
        LOOP
            plan_text := plan_text || line || E'\n';
        END LOOP;

        IF plan_text NOT LIKE '%Derived Index: facts_tbl_preagg_a%' THEN
            RAISE EXCEPTION 'expected Derived Index: facts_tbl_preagg_a in plan:%', E'\n' || plan_text;
        END IF;

        stored_grans := COALESCE((regexp_match(plan_text, '([0-9]+) answered from stored aggregates'))[1]::int, 0);
        scanned_grans := COALESCE((regexp_match(plan_text, 'Granules: [0-9]+ considered, ([0-9]+) scanned'))[1]::int, -1);
        IF stored_grans < 1 OR scanned_grans <> 0 THEN
            RAISE EXCEPTION 'expected sift_table stored preagg with 0 raw scans (stored=%, scanned=%):%',
                stored_grans, scanned_grans, E'\n' || plan_text;
        END IF;
    END IF;
END $$;

DROP SCHEMA preagg_part_scoped_star_t CASCADE;
RESET client_min_messages;
