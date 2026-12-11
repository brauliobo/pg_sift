CREATE TABLE events(id int PRIMARY KEY, dim int, v bigint, f float8);
INSERT INTO events SELECT i, 1, CASE WHEN i IN (1, 2) THEN -100 WHEN i IN (3, 4) THEN 100 ELSE i % 17 END,
    CASE WHEN i IN (1, 2) THEN -100 WHEN i IN (3, 4) THEN 100 ELSE i % 17 END
FROM generate_series(1,:n) i;
CREATE INDEX events_col ON events USING sift_col(id, dim, v, f) WITH (key_order = 'id', preagg = 'cube(dim)');
VACUUM (FREEZE, ANALYZE) events;
DELETE FROM events WHERE id IN (1, 3);
VACUUM (INDEX_CLEANUP ON) events;
SELECT * FROM pg_temp.extrema_gate(:n, 'duplicates remain', :'extrema_query');
DELETE FROM events WHERE id = 2;
VACUUM (INDEX_CLEANUP ON) events;
SELECT * FROM pg_temp.extrema_gate(:n, 'minimum exhausted', :'extrema_query');
UPDATE events SET v = 42, f = 42 WHERE id = 5;
INSERT INTO events VALUES (:n + 1, 1, -200, 200);
VACUUM (INDEX_CLEANUP ON) events;
SELECT pg_temp.churn_parity(:'extrema_query') AS mixed_dml_parity;
DROP TABLE events;
