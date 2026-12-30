-- Regression test: F1 / BM25 verify driver, immutable-segment shared superblock
-- overlap sweep, and segment shift/shrink relocation under churn + maintenance +
-- heapallindexed verify.

\set ON_ERROR_STOP on
\timing off

CREATE EXTENSION IF NOT EXISTS pg_sift;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE docs (
    id      integer PRIMARY KEY,
    bucket  integer NOT NULL,
    body    text NOT NULL
);

INSERT INTO docs (id, bucket, body)
SELECT
    g,
    g % 5,
    'alpha_' || (g % 17)::text || ' beta_' || (g % 23)::text || ' gamma_' || (g % 7)::text ||
    CASE WHEN g % 3 = 0 THEN ' delta_common' ELSE ' omega_rare_' || (g % 31)::text END
FROM generate_series(1, 2000) AS g;

CREATE INDEX docs_bm25_idx ON docs USING sift (body);

INSERT INTO docs (id, bucket, body)
SELECT
    2000 + g,
    g % 5,
    'alpha_' || (g % 13)::text || ' beta_' || (g % 19)::text || ' delta_common token_b2'
FROM generate_series(1, 1200) AS g;

SELECT busy, dead_rows, promoted, merged, blocks_after < blocks_before AS shorter, status FROM sift.maintain('docs_bm25_idx');

DELETE FROM docs WHERE id % 4 = 0;
UPDATE docs SET body = body || ' updated_tok' WHERE id % 9 = 0;
VACUUM (ANALYZE) docs;

INSERT INTO docs (id, bucket, body)
SELECT
    4000 + g,
    g % 5,
    'alpha_' || (g % 11)::text || ' gamma_' || (g % 7)::text || ' delta_common token_b3'
FROM generate_series(1, 800) AS g;

SELECT busy, dead_rows, promoted, merged, blocks_after < blocks_before AS shorter, status FROM sift.maintain('docs_bm25_idx');
SELECT sift.verify('docs_bm25_idx', true);

DO $$
DECLARE
    seg_cnt   bigint;
    imm_rows  bigint;
    live_cnt  bigint;
    q_cnt_on  bigint;
    q_cnt_off bigint;
BEGIN
    SELECT count(*), coalesce(sum(ndocs - coalesce(dead_docs, 0)), 0)
    INTO seg_cnt, imm_rows
    FROM sift.segments('docs_bm25_idx');

    SELECT count(*) INTO live_cnt FROM docs;

    IF seg_cnt < 1 THEN
        RAISE EXCEPTION 'expected >= 1 segment, got %', seg_cnt;
    END IF;

    IF imm_rows < live_cnt THEN
        RAISE EXCEPTION 'live indexed docs (%) < table rows (%)', imm_rows, live_cnt;
    END IF;

    SET LOCAL sift.enable_scan = on;
    SELECT count(*) INTO q_cnt_on FROM docs WHERE body @@ 'delta_common';

    SET LOCAL sift.enable_scan = off;
    SELECT count(*) INTO q_cnt_off FROM docs WHERE body @@ 'delta_common';

    IF q_cnt_on <> q_cnt_off OR q_cnt_on = 0 THEN
        RAISE EXCEPTION 'count mismatch: on=% off=%', q_cnt_on, q_cnt_off;
    END IF;

    RAISE NOTICE 'PASS (segments=%, live_docs=%, match_cnt=%)',
        seg_cnt, live_cnt, q_cnt_on;
END $$;

DROP TABLE docs;
DROP EXTENSION pg_sift;
