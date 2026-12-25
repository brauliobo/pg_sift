-- When a Format 2.0 relation has high reusable free space with zero pending
-- blocks, but a live extent pins the file tail (tail_blocks = 0), sift.space()
-- must expose tail_blocks, and sift.space(), sift.status(),
-- sift_internal.shrink_detail(), and sift.health() must report the tail-pinning
-- blocker.

\set ON_ERROR_STOP on
SET client_min_messages = warning;
CREATE EXTENSION IF NOT EXISTS pg_sift;

CREATE TABLE facts (
    id  bigint PRIMARY KEY,
    d1  date NOT NULL,
    c1  text NOT NULL
) USING sift_table;

INSERT INTO facts
SELECT i, DATE '2020-01-01', repeat(md5(i::text), 4)
FROM generate_series(1, 40000) AS i;
VACUUM (TRUNCATE false) facts;

INSERT INTO facts
SELECT 100000 + i, DATE '2020-01-02', repeat(md5(i::text), 4)
FROM generate_series(1, 500) AS i;
VACUUM (TRUNCATE false) facts;

DELETE FROM facts WHERE d1 = DATE '2020-01-01' AND id <= 38000;
VACUUM (TRUNCATE false) facts;
SELECT txid_current() IS NOT NULL AS ticked;
VACUUM (TRUNCATE false) facts;

SELECT sp.reusable_blocks * 2 >= sp.relation_blocks AS high_reusable,
       sp.pending_blocks = 0 AS no_pending,
       sp.tail_blocks = 0 AS zero_tail,
       sp.shrink_blocked_by AS space_blocked,
       st.shrink_blocked_by AS status_blocked,
       sd.block_cause,
       sd.reclaim_blocker
FROM sift.space('facts') sp
CROSS JOIN LATERAL sift.status('facts') st
CROSS JOIN LATERAL sift_internal.shrink_detail('facts') sd;

SELECT severity, check_name,
       detail LIKE '%pinning the tail%' AS explains_pin,
       action_sql LIKE 'SELECT sift.merge(%true);' AS suggests_merge
FROM sift.health('facts')
WHERE check_name = 'tail_shrink_blocked';

DROP TABLE facts;
DROP EXTENSION pg_sift;
