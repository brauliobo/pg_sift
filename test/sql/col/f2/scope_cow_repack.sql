-- Net-zero 1-member churn on a sift_scope index must stay within bounded
-- space amplification after idle sift.maintain(), and sift.space() must
-- report dead COW span bytes as free_blocks rather than used_blocks.

CREATE TABLE sc_cow_mem (
    id serial PRIMARY KEY,
    entity_id int NOT NULL,
    grp_id int NOT NULL,
    deleted_at timestamptz
);
CREATE UNIQUE INDEX sc_cow_mem_active ON sc_cow_mem (grp_id, entity_id) WHERE deleted_at IS NULL;

CREATE TABLE sc_cow_facts (
    id bigint PRIMARY KEY,
    entity_id int NOT NULL,
    k1 int NOT NULL,
    k2 int,
    ts date NOT NULL,
    deleted_at timestamptz,
    tag text,
    m jsonb
);

INSERT INTO sc_cow_mem (entity_id, grp_id)
SELECT e, g FROM generate_series(1, 500) e, generate_series(1, 200) g WHERE (e + g) % 25 = 0;

INSERT INTO sc_cow_facts (id, entity_id, k1, k2, ts, tag, m)
SELECT g,
       ((g - 1) % 500) + 1,
       ((g - 1) % 5) + 1,
       ((g - 1) % 8) + 1,
       DATE '2024-01-01' + ((g - 1) % 500),
       CASE WHEN g % 3 = 0 THEN 'p' WHEN g % 3 = 1 THEN 'q' ELSE 'r' END,
       jsonb_build_object('a', (g % 10) + 1.0, 'b', ((g * 3) % 10) + 1.0)
FROM generate_series(1, 40000) g;

CREATE INDEX sc_cow_facts_col ON sc_cow_facts USING sift_col (id, entity_id, k1, k2, ts, deleted_at, tag, m)
    WITH (key_order = 'entity_id, ts', paths = 'm.* float8', preagg = 'basic');

CREATE INDEX sc_cow_scope ON sc_cow_facts USING sift_scope (entity_id, ts)
    WITH (
        base = 'sc_cow_facts_col',
        pairs = 'sc_cow_mem(entity_id, grp_id) using sc_cow_mem_active',
        dims = 'k1, tag',
        measures = 'k1, k2, m.*: [6.0, 8.0]'
    ) WHERE deleted_at IS NULL;

VACUUM ANALYZE sc_cow_facts, sc_cow_mem;
SELECT status FROM sift.maintain('sc_cow_facts_col');
SELECT status FROM sift.maintain('sc_cow_scope');

CREATE TEMP TABLE sc_cow_metrics (
    stage text,
    rel_blocks bigint,
    used_blocks bigint,
    free_blocks bigint,
    stored_bytes bigint
);

INSERT INTO sc_cow_metrics
SELECT 'initial', s.relation_blocks, s.used_blocks, s.free_blocks, s.bytes
FROM sift.space('sc_cow_scope') s;

DO $$
DECLARE
    r int;
    g int;
    e int;
    ins_id int;
BEGIN
    FOR r IN 1..60 LOOP
        g := ((r - 1) % 200) + 1;
        e := ((r * 7) % 500) + 1;
        IF NOT EXISTS (SELECT 1 FROM sc_cow_mem WHERE grp_id = g AND entity_id = e AND deleted_at IS NULL) THEN
            INSERT INTO sc_cow_mem (entity_id, grp_id) VALUES (e, g) RETURNING id INTO ins_id;
            PERFORM * FROM sift.maintain('sc_cow_scope');
            DELETE FROM sc_cow_mem WHERE id = ins_id;
            PERFORM * FROM sift.maintain('sc_cow_scope');
        END IF;
    END LOOP;
END $$;

SELECT status FROM sift.maintain('sc_cow_scope');
SELECT status FROM sift.maintain('sc_cow_scope');

INSERT INTO sc_cow_metrics
SELECT 'after_churn_idle', s.relation_blocks, s.used_blocks, s.free_blocks, s.bytes
FROM sift.space('sc_cow_scope') s;

SELECT count(*) AS check_problems FROM sift.check('sc_cow_scope');

REINDEX INDEX sc_cow_scope;

INSERT INTO sc_cow_metrics
SELECT 'after_reindex', s.relation_blocks, s.used_blocks, s.free_blocks, s.bytes
FROM sift.space('sc_cow_scope') s;

SELECT
    (SELECT stored_bytes FROM sc_cow_metrics WHERE stage = 'after_churn_idle') * 10
        <= (SELECT stored_bytes FROM sc_cow_metrics WHERE stage = 'after_reindex') * 15 AS bytes_bounded,
    (SELECT rel_blocks FROM sc_cow_metrics WHERE stage = 'after_churn_idle') * 10
        <= (SELECT rel_blocks FROM sc_cow_metrics WHERE stage = 'after_reindex') * 15 AS blocks_bounded,
    (SELECT free_blocks FROM sc_cow_metrics WHERE stage = 'after_churn_idle') > 0 AS dead_reported_free;

DROP TABLE sc_cow_metrics;
DROP INDEX sc_cow_scope;
DROP INDEX sc_cow_facts_col;
DROP TABLE sc_cow_facts;
DROP TABLE sc_cow_mem;
