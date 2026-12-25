-- Net-zero membership churn advances scope journal stamps during maintain()
-- so VACUUM trims consumed journal records and space reclaim shrinks the
-- journal index back near its baseline.
SET sift.async_maintenance = off;
SET client_min_messages = warning;

CREATE TABLE mem1 (
    id serial PRIMARY KEY,
    entity_id int NOT NULL,
    grp_id int NOT NULL,
    deleted_at timestamptz
);
CREATE UNIQUE INDEX mem1_active_pairs ON mem1 (grp_id, entity_id) WHERE deleted_at IS NULL;

CREATE TABLE facts (
    id bigint PRIMARY KEY,
    entity_id int NOT NULL,
    k1 int NOT NULL,
    val int NOT NULL,
    ts date NOT NULL,
    deleted_at timestamptz
);

INSERT INTO mem1 (entity_id, grp_id)
SELECT e, ((e - 1) / 10) + 1 FROM generate_series(1, 500) e;

INSERT INTO facts (id, entity_id, k1, val, ts)
SELECT g, ((g - 1) % 500) + 1, (g % 5) + 1, (g % 100), DATE '2024-01-01' + ((g - 1) % 365)
FROM generate_series(1, 5000) g;

CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, k1, val, ts, deleted_at)
    WITH (key_order = 'entity_id, ts', preagg = 'basic');

CREATE INDEX scope_a ON facts USING sift_scope (entity_id, ts)
    WITH (
        base = 'facts_col',
        pairs = 'mem1(entity_id, grp_id) using mem1_active_pairs',
        dims = 'k1',
        measures = 'val'
    ) WHERE deleted_at IS NULL;

VACUUM ANALYZE facts, mem1;
SELECT status FROM sift.maintain('facts_col');
SELECT status FROM sift.maintain('scope_a');

CREATE TEMP TABLE jrnl_metrics (
    stage text,
    rel_blocks bigint,
    conn_records bigint
);

INSERT INTO jrnl_metrics
SELECT 'initial', s.relation_blocks,
       (SELECT records FROM sift.col_connection_state('mem1_entity_id_grp_id_sift_journal'))
FROM sift.space('mem1_entity_id_grp_id_sift_journal') s;

-- Net-zero membership churn: insert, soft-delete, hard-delete back to the 500 baseline rows.
DO $$
DECLARE r int;
BEGIN
    FOR r IN 1..20 LOOP
        INSERT INTO mem1 (entity_id, grp_id)
        SELECT ((g * 7 + r) % 500) + 1, ((g + r) % 50) + 1
        FROM generate_series(1, 300) g
        ON CONFLICT DO NOTHING;
        UPDATE mem1 SET deleted_at = now() WHERE id > 500 AND deleted_at IS NULL AND id % 2 = 0;
        DELETE FROM mem1 WHERE id > 500 AND deleted_at IS NOT NULL;
    END LOOP;
    DELETE FROM mem1 WHERE id > 500;
END $$;

-- Run a query before maintain() to exercise the backend-local watermark path as well.
SELECT count(*) > 0 AS query_ok
FROM facts f
WHERE f.deleted_at IS NULL
  AND f.entity_id IN (SELECT m.entity_id FROM mem1 m WHERE m.deleted_at IS NULL AND m.grp_id = 1);

VACUUM mem1;
SELECT status FROM sift.maintain('scope_a');
SELECT status FROM sift.maintain('mem1_entity_id_grp_id_sift_journal');
VACUUM mem1;
SELECT status FROM sift.maintain('mem1_entity_id_grp_id_sift_journal');

INSERT INTO jrnl_metrics
SELECT 'after', s.relation_blocks,
       (SELECT records FROM sift.col_connection_state('mem1_entity_id_grp_id_sift_journal'))
FROM sift.space('mem1_entity_id_grp_id_sift_journal') s;

SELECT a.conn_records = 0 AS records_trimmed,
       a.rel_blocks <= i.rel_blocks * 3 AS blocks_bounded
FROM jrnl_metrics i
JOIN jrnl_metrics a ON i.stage = 'initial' AND a.stage = 'after';

-- Verify subsequent maintain() on scope_a does not rewrite the summary once stamps are caught up.
SELECT status FROM sift.maintain('scope_a');
SELECT status FROM sift.maintain('scope_a');
SELECT max(part_gen) AS gen_before FROM sift.parts('scope_a') \gset
SELECT blocks_before = blocks_after AS second_maintain_noop
FROM sift.maintain('scope_a');
SELECT max(part_gen) = :gen_before AS summary_unchanged FROM sift.parts('scope_a');

DROP TABLE facts, mem1;
