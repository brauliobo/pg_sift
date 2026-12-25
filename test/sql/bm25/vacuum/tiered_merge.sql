-- BM25 VACUUM tiered merge: steady small churn must batch similarly-sized
-- segments instead of clamping every merge to (excess + 1) = 2 and rewriting
-- a growing delta segment on every cycle.
SET client_min_messages = warning;

CREATE TABLE vt_docs (
    id bigint PRIMARY KEY,
    body text NOT NULL
) WITH (autovacuum_enabled = off);

INSERT INTO vt_docs (id, body)
SELECT g,
       'tok_' || (g % 2000) || ' w_' || ((g * 7) % 3000) || ' k_' || ((g * 13) % 500) ||
       ' payload_' || ((g * 19) % 200) || ' item_' || g
FROM generate_series(1, 30000) g;

CREATE INDEX vt_docs_idx ON vt_docs USING sift (body);
VACUUM ANALYZE vt_docs;

CREATE TEMP TABLE vt_metrics (
    round int PRIMARY KEY,
    vac_wal_bytes bigint NOT NULL,
    maint_wal_bytes bigint NOT NULL,
    imm_segs int NOT NULL,
    imm_bytes bigint NOT NULL,
    max_gen bigint NOT NULL
);

INSERT INTO vt_metrics
SELECT 0, 0, 0,
       (SELECT count(*) FROM sift.segments('vt_docs_idx') WHERE kind = 'immutable'),
       (SELECT sum(bytes) FROM sift.segments('vt_docs_idx') WHERE kind = 'immutable'),
       (SELECT max(gen) FROM sift.segments('vt_docs_idx'));

\set rounds 16
DO $$
BEGIN
    NULL;
END $$;

INSERT INTO vt_docs (id, body) SELECT 101000 + g, 'tok_' || (g % 2000) || ' w_' || ((g * 11) % 3000) || ' r_1 new_' || g FROM generate_series(1, 300) g;
DELETE FROM vt_docs WHERE id BETWEEN 1 AND 100;
SELECT pg_current_wal_lsn() AS w1 \gset
VACUUM vt_docs;
SELECT pg_wal_lsn_diff(pg_current_wal_lsn(), :'w1') AS vwal, pg_current_wal_lsn() AS w2 \gset
SELECT * FROM sift.maintain('vt_docs_idx') \g /dev/null
SELECT pg_wal_lsn_diff(pg_current_wal_lsn(), :'w2') AS mwal \gset
INSERT INTO vt_metrics SELECT 1, :vwal, :mwal, (SELECT count(*) FROM sift.segments('vt_docs_idx') WHERE kind = 'immutable'), (SELECT sum(bytes) FROM sift.segments('vt_docs_idx') WHERE kind = 'immutable'), (SELECT max(gen) FROM sift.segments('vt_docs_idx'));

INSERT INTO vt_docs (id, body) SELECT 102000 + g, 'tok_' || (g % 2000) || ' w_' || ((g * 11) % 3000) || ' r_2 new_' || g FROM generate_series(1, 300) g;
DELETE FROM vt_docs WHERE id BETWEEN 101 AND 200;
SELECT pg_current_wal_lsn() AS w1 \gset
VACUUM vt_docs;
SELECT pg_wal_lsn_diff(pg_current_wal_lsn(), :'w1') AS vwal, pg_current_wal_lsn() AS w2 \gset
SELECT * FROM sift.maintain('vt_docs_idx') \g /dev/null
SELECT pg_wal_lsn_diff(pg_current_wal_lsn(), :'w2') AS mwal \gset
INSERT INTO vt_metrics SELECT 2, :vwal, :mwal, (SELECT count(*) FROM sift.segments('vt_docs_idx') WHERE kind = 'immutable'), (SELECT sum(bytes) FROM sift.segments('vt_docs_idx') WHERE kind = 'immutable'), (SELECT max(gen) FROM sift.segments('vt_docs_idx'));

INSERT INTO vt_docs (id, body) SELECT 103000 + g, 'tok_' || (g % 2000) || ' w_' || ((g * 11) % 3000) || ' r_3 new_' || g FROM generate_series(1, 300) g;
DELETE FROM vt_docs WHERE id BETWEEN 201 AND 300;
SELECT pg_current_wal_lsn() AS w1 \gset
VACUUM vt_docs;
SELECT pg_wal_lsn_diff(pg_current_wal_lsn(), :'w1') AS vwal, pg_current_wal_lsn() AS w2 \gset
SELECT * FROM sift.maintain('vt_docs_idx') \g /dev/null
SELECT pg_wal_lsn_diff(pg_current_wal_lsn(), :'w2') AS mwal \gset
INSERT INTO vt_metrics SELECT 3, :vwal, :mwal, (SELECT count(*) FROM sift.segments('vt_docs_idx') WHERE kind = 'immutable'), (SELECT sum(bytes) FROM sift.segments('vt_docs_idx') WHERE kind = 'immutable'), (SELECT max(gen) FROM sift.segments('vt_docs_idx'));

INSERT INTO vt_docs (id, body) SELECT 104000 + g, 'tok_' || (g % 2000) || ' w_' || ((g * 11) % 3000) || ' r_4 new_' || g FROM generate_series(1, 300) g;
DELETE FROM vt_docs WHERE id BETWEEN 301 AND 400;
SELECT pg_current_wal_lsn() AS w1 \gset
VACUUM vt_docs;
SELECT pg_wal_lsn_diff(pg_current_wal_lsn(), :'w1') AS vwal, pg_current_wal_lsn() AS w2 \gset
SELECT * FROM sift.maintain('vt_docs_idx') \g /dev/null
SELECT pg_wal_lsn_diff(pg_current_wal_lsn(), :'w2') AS mwal \gset
INSERT INTO vt_metrics SELECT 4, :vwal, :mwal, (SELECT count(*) FROM sift.segments('vt_docs_idx') WHERE kind = 'immutable'), (SELECT sum(bytes) FROM sift.segments('vt_docs_idx') WHERE kind = 'immutable'), (SELECT max(gen) FROM sift.segments('vt_docs_idx'));

INSERT INTO vt_docs (id, body) SELECT 105000 + g, 'tok_' || (g % 2000) || ' w_' || ((g * 11) % 3000) || ' r_5 new_' || g FROM generate_series(1, 300) g;
DELETE FROM vt_docs WHERE id BETWEEN 401 AND 500;
SELECT pg_current_wal_lsn() AS w1 \gset
VACUUM vt_docs;
SELECT pg_wal_lsn_diff(pg_current_wal_lsn(), :'w1') AS vwal, pg_current_wal_lsn() AS w2 \gset
SELECT * FROM sift.maintain('vt_docs_idx') \g /dev/null
SELECT pg_wal_lsn_diff(pg_current_wal_lsn(), :'w2') AS mwal \gset
INSERT INTO vt_metrics SELECT 5, :vwal, :mwal, (SELECT count(*) FROM sift.segments('vt_docs_idx') WHERE kind = 'immutable'), (SELECT sum(bytes) FROM sift.segments('vt_docs_idx') WHERE kind = 'immutable'), (SELECT max(gen) FROM sift.segments('vt_docs_idx'));

INSERT INTO vt_docs (id, body) SELECT 106000 + g, 'tok_' || (g % 2000) || ' w_' || ((g * 11) % 3000) || ' r_6 new_' || g FROM generate_series(1, 300) g;
DELETE FROM vt_docs WHERE id BETWEEN 501 AND 600;
SELECT pg_current_wal_lsn() AS w1 \gset
VACUUM vt_docs;
SELECT pg_wal_lsn_diff(pg_current_wal_lsn(), :'w1') AS vwal, pg_current_wal_lsn() AS w2 \gset
SELECT * FROM sift.maintain('vt_docs_idx') \g /dev/null
SELECT pg_wal_lsn_diff(pg_current_wal_lsn(), :'w2') AS mwal \gset
INSERT INTO vt_metrics SELECT 6, :vwal, :mwal, (SELECT count(*) FROM sift.segments('vt_docs_idx') WHERE kind = 'immutable'), (SELECT sum(bytes) FROM sift.segments('vt_docs_idx') WHERE kind = 'immutable'), (SELECT max(gen) FROM sift.segments('vt_docs_idx'));

INSERT INTO vt_docs (id, body) SELECT 107000 + g, 'tok_' || (g % 2000) || ' w_' || ((g * 11) % 3000) || ' r_7 new_' || g FROM generate_series(1, 300) g;
DELETE FROM vt_docs WHERE id BETWEEN 601 AND 700;
SELECT pg_current_wal_lsn() AS w1 \gset
VACUUM vt_docs;
SELECT pg_wal_lsn_diff(pg_current_wal_lsn(), :'w1') AS vwal, pg_current_wal_lsn() AS w2 \gset
SELECT * FROM sift.maintain('vt_docs_idx') \g /dev/null
SELECT pg_wal_lsn_diff(pg_current_wal_lsn(), :'w2') AS mwal \gset
INSERT INTO vt_metrics SELECT 7, :vwal, :mwal, (SELECT count(*) FROM sift.segments('vt_docs_idx') WHERE kind = 'immutable'), (SELECT sum(bytes) FROM sift.segments('vt_docs_idx') WHERE kind = 'immutable'), (SELECT max(gen) FROM sift.segments('vt_docs_idx'));

INSERT INTO vt_docs (id, body) SELECT 108000 + g, 'tok_' || (g % 2000) || ' w_' || ((g * 11) % 3000) || ' r_8 new_' || g FROM generate_series(1, 300) g;
DELETE FROM vt_docs WHERE id BETWEEN 701 AND 800;
SELECT pg_current_wal_lsn() AS w1 \gset
VACUUM vt_docs;
SELECT pg_wal_lsn_diff(pg_current_wal_lsn(), :'w1') AS vwal, pg_current_wal_lsn() AS w2 \gset
SELECT * FROM sift.maintain('vt_docs_idx') \g /dev/null
SELECT pg_wal_lsn_diff(pg_current_wal_lsn(), :'w2') AS mwal \gset
INSERT INTO vt_metrics SELECT 8, :vwal, :mwal, (SELECT count(*) FROM sift.segments('vt_docs_idx') WHERE kind = 'immutable'), (SELECT sum(bytes) FROM sift.segments('vt_docs_idx') WHERE kind = 'immutable'), (SELECT max(gen) FROM sift.segments('vt_docs_idx'));

INSERT INTO vt_docs (id, body) SELECT 109000 + g, 'tok_' || (g % 2000) || ' w_' || ((g * 11) % 3000) || ' r_9 new_' || g FROM generate_series(1, 300) g;
DELETE FROM vt_docs WHERE id BETWEEN 801 AND 900;
SELECT pg_current_wal_lsn() AS w1 \gset
VACUUM vt_docs;
SELECT pg_wal_lsn_diff(pg_current_wal_lsn(), :'w1') AS vwal, pg_current_wal_lsn() AS w2 \gset
SELECT * FROM sift.maintain('vt_docs_idx') \g /dev/null
SELECT pg_wal_lsn_diff(pg_current_wal_lsn(), :'w2') AS mwal \gset
INSERT INTO vt_metrics SELECT 9, :vwal, :mwal, (SELECT count(*) FROM sift.segments('vt_docs_idx') WHERE kind = 'immutable'), (SELECT sum(bytes) FROM sift.segments('vt_docs_idx') WHERE kind = 'immutable'), (SELECT max(gen) FROM sift.segments('vt_docs_idx'));

INSERT INTO vt_docs (id, body) SELECT 110000 + g, 'tok_' || (g % 2000) || ' w_' || ((g * 11) % 3000) || ' r_10 new_' || g FROM generate_series(1, 300) g;
DELETE FROM vt_docs WHERE id BETWEEN 901 AND 1000;
SELECT pg_current_wal_lsn() AS w1 \gset
VACUUM vt_docs;
SELECT pg_wal_lsn_diff(pg_current_wal_lsn(), :'w1') AS vwal, pg_current_wal_lsn() AS w2 \gset
SELECT * FROM sift.maintain('vt_docs_idx') \g /dev/null
SELECT pg_wal_lsn_diff(pg_current_wal_lsn(), :'w2') AS mwal \gset
INSERT INTO vt_metrics SELECT 10, :vwal, :mwal, (SELECT count(*) FROM sift.segments('vt_docs_idx') WHERE kind = 'immutable'), (SELECT sum(bytes) FROM sift.segments('vt_docs_idx') WHERE kind = 'immutable'), (SELECT max(gen) FROM sift.segments('vt_docs_idx'));

INSERT INTO vt_docs (id, body) SELECT 111000 + g, 'tok_' || (g % 2000) || ' w_' || ((g * 11) % 3000) || ' r_11 new_' || g FROM generate_series(1, 300) g;
DELETE FROM vt_docs WHERE id BETWEEN 1001 AND 1100;
SELECT pg_current_wal_lsn() AS w1 \gset
VACUUM vt_docs;
SELECT pg_wal_lsn_diff(pg_current_wal_lsn(), :'w1') AS vwal, pg_current_wal_lsn() AS w2 \gset
SELECT * FROM sift.maintain('vt_docs_idx') \g /dev/null
SELECT pg_wal_lsn_diff(pg_current_wal_lsn(), :'w2') AS mwal \gset
INSERT INTO vt_metrics SELECT 11, :vwal, :mwal, (SELECT count(*) FROM sift.segments('vt_docs_idx') WHERE kind = 'immutable'), (SELECT sum(bytes) FROM sift.segments('vt_docs_idx') WHERE kind = 'immutable'), (SELECT max(gen) FROM sift.segments('vt_docs_idx'));

INSERT INTO vt_docs (id, body) SELECT 112000 + g, 'tok_' || (g % 2000) || ' w_' || ((g * 11) % 3000) || ' r_12 new_' || g FROM generate_series(1, 300) g;
DELETE FROM vt_docs WHERE id BETWEEN 1101 AND 1200;
SELECT pg_current_wal_lsn() AS w1 \gset
VACUUM vt_docs;
SELECT pg_wal_lsn_diff(pg_current_wal_lsn(), :'w1') AS vwal, pg_current_wal_lsn() AS w2 \gset
SELECT * FROM sift.maintain('vt_docs_idx') \g /dev/null
SELECT pg_wal_lsn_diff(pg_current_wal_lsn(), :'w2') AS mwal \gset
INSERT INTO vt_metrics SELECT 12, :vwal, :mwal, (SELECT count(*) FROM sift.segments('vt_docs_idx') WHERE kind = 'immutable'), (SELECT sum(bytes) FROM sift.segments('vt_docs_idx') WHERE kind = 'immutable'), (SELECT max(gen) FROM sift.segments('vt_docs_idx'));

INSERT INTO vt_docs (id, body) SELECT 113000 + g, 'tok_' || (g % 2000) || ' w_' || ((g * 11) % 3000) || ' r_13 new_' || g FROM generate_series(1, 300) g;
DELETE FROM vt_docs WHERE id BETWEEN 1201 AND 1300;
SELECT pg_current_wal_lsn() AS w1 \gset
VACUUM vt_docs;
SELECT pg_wal_lsn_diff(pg_current_wal_lsn(), :'w1') AS vwal, pg_current_wal_lsn() AS w2 \gset
SELECT * FROM sift.maintain('vt_docs_idx') \g /dev/null
SELECT pg_wal_lsn_diff(pg_current_wal_lsn(), :'w2') AS mwal \gset
INSERT INTO vt_metrics SELECT 13, :vwal, :mwal, (SELECT count(*) FROM sift.segments('vt_docs_idx') WHERE kind = 'immutable'), (SELECT sum(bytes) FROM sift.segments('vt_docs_idx') WHERE kind = 'immutable'), (SELECT max(gen) FROM sift.segments('vt_docs_idx'));

INSERT INTO vt_docs (id, body) SELECT 114000 + g, 'tok_' || (g % 2000) || ' w_' || ((g * 11) % 3000) || ' r_14 new_' || g FROM generate_series(1, 300) g;
DELETE FROM vt_docs WHERE id BETWEEN 1301 AND 1400;
SELECT pg_current_wal_lsn() AS w1 \gset
VACUUM vt_docs;
SELECT pg_wal_lsn_diff(pg_current_wal_lsn(), :'w1') AS vwal, pg_current_wal_lsn() AS w2 \gset
SELECT * FROM sift.maintain('vt_docs_idx') \g /dev/null
SELECT pg_wal_lsn_diff(pg_current_wal_lsn(), :'w2') AS mwal \gset
INSERT INTO vt_metrics SELECT 14, :vwal, :mwal, (SELECT count(*) FROM sift.segments('vt_docs_idx') WHERE kind = 'immutable'), (SELECT sum(bytes) FROM sift.segments('vt_docs_idx') WHERE kind = 'immutable'), (SELECT max(gen) FROM sift.segments('vt_docs_idx'));

INSERT INTO vt_docs (id, body) SELECT 115000 + g, 'tok_' || (g % 2000) || ' w_' || ((g * 11) % 3000) || ' r_15 new_' || g FROM generate_series(1, 300) g;
DELETE FROM vt_docs WHERE id BETWEEN 1401 AND 1500;
SELECT pg_current_wal_lsn() AS w1 \gset
VACUUM vt_docs;
SELECT pg_wal_lsn_diff(pg_current_wal_lsn(), :'w1') AS vwal, pg_current_wal_lsn() AS w2 \gset
SELECT * FROM sift.maintain('vt_docs_idx') \g /dev/null
SELECT pg_wal_lsn_diff(pg_current_wal_lsn(), :'w2') AS mwal \gset
INSERT INTO vt_metrics SELECT 15, :vwal, :mwal, (SELECT count(*) FROM sift.segments('vt_docs_idx') WHERE kind = 'immutable'), (SELECT sum(bytes) FROM sift.segments('vt_docs_idx') WHERE kind = 'immutable'), (SELECT max(gen) FROM sift.segments('vt_docs_idx'));

INSERT INTO vt_docs (id, body) SELECT 116000 + g, 'tok_' || (g % 2000) || ' w_' || ((g * 11) % 3000) || ' r_16 new_' || g FROM generate_series(1, 300) g;
DELETE FROM vt_docs WHERE id BETWEEN 1501 AND 1600;
SELECT pg_current_wal_lsn() AS w1 \gset
VACUUM vt_docs;
SELECT pg_wal_lsn_diff(pg_current_wal_lsn(), :'w1') AS vwal, pg_current_wal_lsn() AS w2 \gset
SELECT * FROM sift.maintain('vt_docs_idx') \g /dev/null
SELECT pg_wal_lsn_diff(pg_current_wal_lsn(), :'w2') AS mwal \gset
INSERT INTO vt_metrics SELECT 16, :vwal, :mwal, (SELECT count(*) FROM sift.segments('vt_docs_idx') WHERE kind = 'immutable'), (SELECT sum(bytes) FROM sift.segments('vt_docs_idx') WHERE kind = 'immutable'), (SELECT max(gen) FROM sift.segments('vt_docs_idx'));

SELECT * FROM sift.verify('vt_docs_idx', true);

BEGIN TRANSACTION ISOLATION LEVEL REPEATABLE READ;
SET LOCAL sift.enable_scan = on;
SET LOCAL enable_seqscan = off;
CREATE TEMP TABLE vt_on ON COMMIT DROP AS SELECT id FROM vt_docs WHERE body @@ 'tok_100';
SET LOCAL sift.enable_scan = off;
SET LOCAL enable_seqscan = on;
CREATE TEMP TABLE vt_off ON COMMIT DROP AS SELECT id FROM vt_docs WHERE body @@ 'tok_100';
SELECT count(*) = (SELECT count(*) FROM vt_off) AS parity_count,
       (SELECT count(*) FROM (
           (SELECT id FROM vt_on EXCEPT ALL SELECT id FROM vt_off)
           UNION ALL
           (SELECT id FROM vt_off EXCEPT ALL SELECT id FROM vt_on)
       ) d) = 0 AS parity_exact
FROM vt_on;
COMMIT;

-- Size-tiered promotion: the large base segment (gen = 1) must not be rewritten
-- to absorb small delta flushes while the delta remains in a lower tier, and
-- cumulative WAL / generation counts must stay bounded instead of growing quadratically.
SELECT EXISTS (
           SELECT 1 FROM sift.segments('vt_docs_idx')
           WHERE kind = 'immutable' AND gen = 1
       ) AS base_untouched,
       m16.imm_segs <= 2 AS segs_bounded,
       (SELECT sum(vac_wal_bytes + maint_wal_bytes) FROM vt_metrics WHERE round >= 1)
           <= GREATEST(m16.imm_bytes - m0.imm_bytes, 1) * 10 AS wal_bounded,
       m16.max_gen - m0.max_gen <= 48 AS gens_bounded
FROM vt_metrics m0, vt_metrics m16
WHERE m0.round = 0 AND m16.round = 16;

DROP TABLE vt_docs;
RESET client_min_messages;
