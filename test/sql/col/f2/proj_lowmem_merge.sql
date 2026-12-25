-- Building a sift_proj under tight maintenance_work_mem must spill sorted runs
-- and merge them into one sorted derived part per base part, never shattering
-- into overlapping SIFT_DERIVED_MULTI_GEN parts.
\set ON_ERROR_STOP on
CREATE EXTENSION IF NOT EXISTS pg_sift;

CREATE TABLE facts (
    id bigint PRIMARY KEY,
    entity_id int NOT NULL,
    k1 int NOT NULL,
    val int NOT NULL,
    ts date NOT NULL,
    tag text NOT NULL,
    pad text NOT NULL
);

-- 60000 wide rows ensure the projection merge exceeds maintenance_work_mem = 512kB and exercises the low-memory merge path.
INSERT INTO facts (id, entity_id, k1, val, ts, tag, pad)
SELECT g,
       ((g - 1) % 500) + 1,
       (g % 5) + 1,
       (g % 1000),
       DATE '2024-01-01' + ((g - 1) % 365),
       't' || (g % 20),
       md5(g::text) || md5((g * 3)::text) || md5((g * 7)::text)
FROM generate_series(1, 60000) g; -- 60k wide rows exceed maintenance_work_mem=512kB to spill sorted runs

SET client_min_messages = warning;
CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, k1, val, ts, tag, pad)
    WITH (key_order = 'entity_id, ts');
RESET client_min_messages;

VACUUM ANALYZE facts;
SELECT status FROM sift.maintain('facts_col');

SET maintenance_work_mem = '512kB';
CREATE INDEX proj_a ON facts USING sift_proj (val DESC, ts DESC, id) INCLUDE (entity_id, k1, tag, pad)
    WITH (base = 'facts_col');
RESET maintenance_work_mem;

SELECT * FROM sift.check('proj_a');

SELECT (SELECT parts FROM sift.space('proj_a')) = (SELECT parts FROM sift.space('facts_col')) AS one_part_per_base;

SELECT id, entity_id, val, ts, tag
FROM facts
ORDER BY val DESC, ts DESC, id
LIMIT 5;

DO $$
DECLARE
    plan_json jsonb;
    parts_used int;
BEGIN
    EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON) SELECT id, entity_id, val, ts, tag FROM facts ORDER BY val DESC, ts DESC, id LIMIT 20'
        INTO plan_json;
    parts_used := COALESCE((plan_json->0->'Plan'->'Plans'->0->>'Projection Parts Used')::int, -1);
    IF parts_used <= 0 THEN
        RAISE EXCEPTION 'expected projection parts used > 0, got %', parts_used;
    END IF;
    RAISE NOTICE 'projection parts used > 0: ok';
END $$;

DROP TABLE facts;
DROP EXTENSION pg_sift;
