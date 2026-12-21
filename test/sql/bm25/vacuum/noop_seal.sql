-- A no-op VACUUM on a clean table must not seal an empty open write buffer.
CREATE EXTENSION IF NOT EXISTS pg_walinspect;

CREATE TABLE noop_vac (
    id int PRIMARY KEY,
    body text NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO noop_vac
SELECT g, 'alpha beta gamma ' || (g % 50)::text || ' delta ' || (g % 13)::text
FROM generate_series(1, 2000) g;

CREATE INDEX noop_vac_idx ON noop_vac USING sift (body);

-- Trigger an open write buffer via a single update, then settle it.
UPDATE noop_vac SET body = body || ' omega' WHERE id = 1;
VACUUM noop_vac;
SELECT count(*) >= 0 AS maintained FROM sift.maintain('noop_vac_idx');
VACUUM noop_vac;

SELECT gen AS gen0 FROM sift.segments('noop_vac_idx') WHERE kind = 'buffer' \gset
SELECT pg_current_wal_lsn() AS lsn0 \gset
VACUUM noop_vac;
SELECT gen AS gen1 FROM sift.segments('noop_vac_idx') WHERE kind = 'buffer' \gset
SELECT pg_current_wal_lsn() AS lsn1 \gset
VACUUM noop_vac;
SELECT gen AS gen2 FROM sift.segments('noop_vac_idx') WHERE kind = 'buffer' \gset
SELECT pg_current_wal_lsn() AS lsn2 \gset

SELECT
    :'gen1'::bigint = :'gen0'::bigint AS gen_unchanged_1,
    :'gen2'::bigint = :'gen0'::bigint AS gen_unchanged_2,
    (SELECT count(*) FROM pg_get_wal_block_info(:'lsn0'::pg_lsn, :'lsn1'::pg_lsn, false)
      WHERE reldatabase = (SELECT oid FROM pg_database WHERE datname = current_database())
        AND relfilenode = pg_relation_filenode('noop_vac_idx')) = 0 AS no_idx_wal_1,
    (SELECT count(*) FROM pg_get_wal_block_info(:'lsn1'::pg_lsn, :'lsn2'::pg_lsn, false)
      WHERE reldatabase = (SELECT oid FROM pg_database WHERE datname = current_database())
        AND relfilenode = pg_relation_filenode('noop_vac_idx')) = 0 AS no_idx_wal_2;

SELECT count(*) AS check_problems FROM sift.check('noop_vac_idx');
DROP TABLE noop_vac;
DROP EXTENSION pg_walinspect;
