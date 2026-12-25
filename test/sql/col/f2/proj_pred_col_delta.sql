\set ON_ERROR_STOP on
CREATE EXTENSION IF NOT EXISTS pg_sift;

-- Partial sift_proj: col_delta on a predicate-only column must invalidate
-- the projection's view of that part for both directions (leave and enter).
CREATE TABLE pp_facts (
    id bigint NOT NULL,
    entity_id int NOT NULL,
    ts date NOT NULL,
    val int NOT NULL,
    tag text NOT NULL,
    gone_at timestamptz
) USING sift_table;

INSERT INTO pp_facts (id, entity_id, ts, val, tag, gone_at)
SELECT g,
       ((g - 1) % 200) + 1,
       DATE '2024-01-01' + ((g - 1) % 365),
       CASE WHEN g <= 25 THEN 1000 ELSE (g % 100) END,
       't' || (g % 10),
       CASE WHEN g = 25 THEN TIMESTAMPTZ '2025-01-01 00:00:00+00' ELSE NULL END
FROM generate_series(1, 30000) g;

SELECT * FROM sift.maintain('pp_facts');

CREATE INDEX pp_proj ON pp_facts USING sift_proj (val DESC, ts DESC, id) INCLUDE (entity_id, tag)
    WHERE gone_at IS NULL;

-- Leave predicate (NULL -> non-NULL) and enter predicate (non-NULL -> NULL).
UPDATE pp_facts SET gone_at = TIMESTAMPTZ '2025-06-01 00:00:00+00' WHERE id BETWEEN 1 AND 5;
UPDATE pp_facts SET gone_at = NULL WHERE id = 25;

DO $$
DECLARE
    diff_a int;
    diff_b int;
BEGIN
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    SET LOCAL sift.enable_agg = off;
    CREATE TEMP TABLE ref_a ON COMMIT DROP AS
    SELECT id, entity_id, ts, val, tag FROM pp_facts
    WHERE gone_at IS NULL ORDER BY val DESC, ts DESC, id LIMIT 20;
    CREATE TEMP TABLE ref_b ON COMMIT DROP AS
    SELECT id, entity_id, ts, val, tag FROM pp_facts
    WHERE gone_at IS NULL AND val = 1000 ORDER BY val DESC, ts DESC, id;

    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    SET LOCAL sift.enable_agg = on;
    CREATE TEMP TABLE got_a ON COMMIT DROP AS
    SELECT id, entity_id, ts, val, tag FROM pp_facts
    WHERE gone_at IS NULL ORDER BY val DESC, ts DESC, id LIMIT 20;
    CREATE TEMP TABLE got_b ON COMMIT DROP AS
    SELECT id, entity_id, ts, val, tag FROM pp_facts
    WHERE gone_at IS NULL AND val = 1000 ORDER BY val DESC, ts DESC, id;

    SELECT (SELECT count(*) FROM (SELECT * FROM ref_a EXCEPT ALL SELECT * FROM got_a) x)
         + (SELECT count(*) FROM (SELECT * FROM got_a EXCEPT ALL SELECT * FROM ref_a) y)
      INTO diff_a;
    SELECT (SELECT count(*) FROM (SELECT * FROM ref_b EXCEPT ALL SELECT * FROM got_b) x)
         + (SELECT count(*) FROM (SELECT * FROM got_b EXCEPT ALL SELECT * FROM ref_b) y)
      INTO diff_b;
    IF diff_a <> 0 OR diff_b <> 0 THEN
        RAISE EXCEPTION 'partial sift_proj col_delta diff: leave=%, enter=%', diff_a, diff_b;
    END IF;
    RAISE NOTICE 'partial_ok';
END $$;

DROP TABLE pp_facts;

-- Non-partial sift_proj: col_delta on an INCLUDEd (non-key) column must not
-- skip newly matching rows or keep rows that left the filter predicate.
CREATE TABLE pi_facts (
    id bigint NOT NULL,
    entity_id int NOT NULL,
    ts date NOT NULL,
    val int NOT NULL,
    tag text NOT NULL
) USING sift_table;

INSERT INTO pi_facts (id, entity_id, ts, val, tag)
SELECT g,
       ((g - 1) % 200) + 1,
       DATE '2024-01-01' + ((g - 1) % 365),
       CASE WHEN g <= 25 THEN 1000 ELSE (g % 100) END,
       't' || (g % 10)
FROM generate_series(1, 30000) g;

SELECT * FROM sift.maintain('pi_facts');

CREATE INDEX pi_proj ON pi_facts USING sift_proj (val DESC, ts DESC, id) INCLUDE (entity_id, tag);

-- Enter filter (t2/t3/t4 -> t1) and leave filter (t1 -> t9).
UPDATE pi_facts SET tag = 't1' WHERE id IN (2, 3, 4);
UPDATE pi_facts SET tag = 't9' WHERE id IN (1, 11);

DO $$
DECLARE
    diff_lim int;
    diff_all int;
BEGIN
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    SET LOCAL sift.enable_agg = off;
    CREATE TEMP TABLE ref_lim ON COMMIT DROP AS
    SELECT id, entity_id, ts, val, tag FROM pi_facts
    WHERE tag = 't1' ORDER BY val DESC, ts DESC, id LIMIT 20;
    CREATE TEMP TABLE ref_all ON COMMIT DROP AS
    SELECT id, entity_id, ts, val, tag FROM pi_facts
    WHERE val = 1000 AND tag = 't1' ORDER BY val DESC, ts DESC, id;

    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    SET LOCAL sift.enable_agg = on;
    CREATE TEMP TABLE got_lim ON COMMIT DROP AS
    SELECT id, entity_id, ts, val, tag FROM pi_facts
    WHERE tag = 't1' ORDER BY val DESC, ts DESC, id LIMIT 20;
    CREATE TEMP TABLE got_all ON COMMIT DROP AS
    SELECT id, entity_id, ts, val, tag FROM pi_facts
    WHERE val = 1000 AND tag = 't1' ORDER BY val DESC, ts DESC, id;

    SELECT (SELECT count(*) FROM (SELECT * FROM ref_lim EXCEPT ALL SELECT * FROM got_lim) x)
         + (SELECT count(*) FROM (SELECT * FROM got_lim EXCEPT ALL SELECT * FROM ref_lim) y)
      INTO diff_lim;
    SELECT (SELECT count(*) FROM (SELECT * FROM ref_all EXCEPT ALL SELECT * FROM got_all) x)
         + (SELECT count(*) FROM (SELECT * FROM got_all EXCEPT ALL SELECT * FROM ref_all) y)
      INTO diff_all;
    IF diff_lim <> 0 OR diff_all <> 0 THEN
        RAISE EXCEPTION 'include col_delta diff: lim=%, all=%', diff_lim, diff_all;
    END IF;
    RAISE NOTICE 'include_ok';
END $$;

DROP TABLE pi_facts;
DROP EXTENSION pg_sift;
