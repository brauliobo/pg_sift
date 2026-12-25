-- Regression: heap reread during unnest must copy tts_tid so hqual ctid ranges keep updated rows.
SET client_min_messages = warning;
CREATE EXTENSION IF NOT EXISTS pg_sift;
RESET client_min_messages;

CREATE TABLE unnest_ctid_t (
    id int PRIMARY KEY,
    items jsonb NOT NULL
);

INSERT INTO unnest_ctid_t
SELECT i,
       jsonb_build_array(
           jsonb_build_object('category', CASE WHEN i % 2 = 0 THEN 'a' ELSE 'b' END, 'qty', 1),
           jsonb_build_object('category', 'c', 'qty', 2)
       )
FROM generate_series(1, 100) i;

SET client_min_messages = warning;
CREATE INDEX unnest_ctid_t_col ON unnest_ctid_t USING sift_col (id, items)
    WITH (paths = 'items[].category text, items[].qty int4');
RESET client_min_messages;

-- Updating items triggers GROUP_REPLACE and heap reread during unnest.
UPDATE unnest_ctid_t
SET items = jsonb_build_array(
        jsonb_build_object('category', 'a', 'qty', 3),
        jsonb_build_object('category', 'b', 'qty', 4),
        jsonb_build_object('category', 'c', 'qty', 5)
    )
WHERE id % 10 = 0;

SET enable_tidscan = off;

SET sift.enable_col_scan = on;
SET sift.enable_agg = on;
SELECT 'on' AS mode, count(*), sum(i.qty)
FROM unnest_ctid_t o
CROSS JOIN LATERAL jsonb_to_recordset(o.items) AS i(category text, qty int)
WHERE o.ctid >= '(0,1)' AND o.ctid < '(1000,1)';

SET sift.enable_col_scan = off;
SET sift.enable_agg = off;
SELECT 'off' AS mode, count(*), sum(i.qty)
FROM unnest_ctid_t o
CROSS JOIN LATERAL jsonb_to_recordset(o.items) AS i(category text, qty int)
WHERE o.ctid >= '(0,1)' AND o.ctid < '(1000,1)';

DROP TABLE unnest_ctid_t;
DROP EXTENSION pg_sift;
