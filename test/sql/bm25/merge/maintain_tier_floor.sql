-- Maintain-path tier floor: small segments promoted by sift.maintain() must
-- merge among themselves instead of rewriting a larger base segment that also
-- sits below write_buffer_limit * merge_fanin.
SET client_min_messages = warning;

CREATE TABLE mtf_docs (
    id bigint PRIMARY KEY,
    body text NOT NULL
) WITH (autovacuum_enabled = off);

INSERT INTO mtf_docs (id, body)
SELECT g,
       'tok_' || (g % 2000) || ' w_' || ((g * 7) % 3000) || ' k_' || ((g * 13) % 500) ||
       ' payload_' || ((g * 19) % 200) || ' item_' || g
FROM generate_series(1, 50000) g;

CREATE INDEX mtf_docs_idx ON mtf_docs USING sift (body);
VACUUM ANALYZE mtf_docs;

CREATE TEMP TABLE mtf_metrics (
    round int PRIMARY KEY,
    wal_bytes bigint NOT NULL,
    imm_segs int NOT NULL,
    imm_bytes bigint NOT NULL,
    min_gen bigint NOT NULL,
    max_gen bigint NOT NULL
);

INSERT INTO mtf_metrics
SELECT 0, 0,
       (SELECT count(*) FROM sift.segments('mtf_docs_idx') WHERE kind = 'immutable'),
       (SELECT sum(bytes) FROM sift.segments('mtf_docs_idx') WHERE kind = 'immutable'),
       (SELECT min(gen) FROM sift.segments('mtf_docs_idx') WHERE kind = 'immutable'),
       (SELECT max(gen) FROM sift.segments('mtf_docs_idx') WHERE kind = 'immutable');

DO $$
DECLARE
    r int;
    w0 pg_lsn;
    wd bigint;
BEGIN
    FOR r IN 1..12 LOOP
        INSERT INTO mtf_docs (id, body)
        SELECT 200000 + r * 1000 + g,
               'tok_' || (g % 2000) || ' r_' || r || ' item_' || g
        FROM generate_series(1, 100) g;

        w0 := pg_current_wal_lsn();
        PERFORM * FROM sift.maintain('mtf_docs_idx');
        wd := pg_wal_lsn_diff(pg_current_wal_lsn(), w0);

        INSERT INTO mtf_metrics
        SELECT r, wd,
               (SELECT count(*) FROM sift.segments('mtf_docs_idx') WHERE kind = 'immutable'),
               (SELECT sum(bytes) FROM sift.segments('mtf_docs_idx') WHERE kind = 'immutable'),
               (SELECT min(gen) FROM sift.segments('mtf_docs_idx') WHERE kind = 'immutable'),
               (SELECT max(gen) FROM sift.segments('mtf_docs_idx') WHERE kind = 'immutable');
    END LOOP;
END $$;

SELECT sift.verify('mtf_docs_idx', true);

BEGIN TRANSACTION ISOLATION LEVEL REPEATABLE READ;
SET LOCAL sift.enable_scan = on;
SET LOCAL enable_seqscan = off;
CREATE TEMP TABLE mtf_on ON COMMIT DROP AS SELECT id FROM mtf_docs WHERE body @@ 'tok_100';
SET LOCAL sift.enable_scan = off;
SET LOCAL enable_seqscan = on;
CREATE TEMP TABLE mtf_off ON COMMIT DROP AS SELECT id FROM mtf_docs WHERE body @@ 'tok_100';
SELECT count(*) = (SELECT count(*) FROM mtf_off) AS parity_count,
       (SELECT count(*) FROM (
           (SELECT id FROM mtf_on EXCEPT ALL SELECT id FROM mtf_off)
           UNION ALL
           (SELECT id FROM mtf_off EXCEPT ALL SELECT id FROM mtf_on)
       ) d) = 0 AS parity_exact
FROM mtf_on;
COMMIT;

-- Base segment (gen = 1) must stay untouched and cumulative WAL must stay
-- well below rewriting the base segment across 12 small maintain rounds.
SELECT m12.min_gen = m0.min_gen AS base_untouched,
       (SELECT sum(wal_bytes) FROM mtf_metrics WHERE round >= 1)
           <= GREATEST(m12.imm_bytes - m0.imm_bytes, 1) * 15 AS wal_bounded
FROM mtf_metrics m0, mtf_metrics m12
WHERE m0.round = 0 AND m12.round = 12;

DROP TABLE mtf_docs;
RESET client_min_messages;
