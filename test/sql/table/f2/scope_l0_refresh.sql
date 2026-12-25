-- A sift_scope on a sift_table refreshes settled parts and membership even
-- when the base table has an unflushed L0 slab, clearing derived_lag.

CREATE TABLE mem1 (
    id serial PRIMARY KEY,
    entity_id int NOT NULL,
    grp_id int NOT NULL,
    deleted_at timestamptz
);
CREATE UNIQUE INDEX mem1_active_pairs ON mem1 (grp_id, entity_id) WHERE deleted_at IS NULL;

INSERT INTO mem1 (entity_id, grp_id)
SELECT e, ((e - 1) / 10) + 1 FROM generate_series(1, 500) e;

CREATE TABLE facts (
    id bigint NOT NULL,
    entity_id int NOT NULL,
    k1 int NOT NULL,
    val int NOT NULL,
    ts date NOT NULL,
    deleted_at timestamptz
) USING sift_table;

INSERT INTO facts (id, entity_id, k1, val, ts)
SELECT g, ((g - 1) % 500) + 1, (g % 5) + 1, (g % 100), DATE '2024-01-01' + ((g - 1) % 365)
FROM generate_series(1, 20000) g;

SELECT status FROM sift.maintain('facts');

CREATE INDEX scope_a ON facts USING sift_scope (entity_id, ts)
    WITH (
        pairs = 'mem1(entity_id, grp_id) using mem1_active_pairs',
        dims = 'k1',
        measures = 'val'
    ) WHERE deleted_at IS NULL;

-- Insert 1 row into facts (creating an L0 slab) and 1 membership change in mem1.
INSERT INTO facts (id, entity_id, k1, val, ts) VALUES (99999, 1, 1, 50, DATE '2025-01-01');
INSERT INTO mem1 (entity_id, grp_id) VALUES (11, 1);

SELECT count(*) AS lag_before FROM sift.health('scope_a') WHERE check_name = 'derived_lag';
SELECT status FROM sift.maintain('scope_a');
SELECT count(*) AS lag_after FROM sift.health('scope_a') WHERE check_name = 'derived_lag';

DROP TABLE facts;
DROP TABLE mem1;
