\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.async_maintenance = off;
SET sift.agg_force = on;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;

CREATE TABLE sp_pairs(member int NOT NULL, grp int NOT NULL, PRIMARY KEY(member, grp));
INSERT INTO sp_pairs SELECT m, m % 64 FROM generate_series(0, 127) m;

CREATE TABLE sp_facts_d AS
SELECT i AS id,
       i % 128 AS member,
       date '2024-01-01' + CASE WHEN i % 19 = 0 THEN 15 ELSE (i * 7) % 365 END AS day,
       i % 7 AS kind,
       CASE WHEN i % 11 = 0 THEN NULL ELSE (i % 97) - 30 END AS amount,
       CASE WHEN i % 13 = 0 THEN NULL ELSE ((i % 23) - 5)::float8 / 2.0 END AS score,
       (i % 17 = 0) AS deleted
FROM generate_series(1, 2048) i;
CREATE TABLE sp_facts_s AS TABLE sp_facts_d;
VACUUM (FREEZE, ANALYZE) sp_facts_d, sp_facts_s, sp_pairs;

CREATE INDEX sp_col_d ON sp_facts_d USING sift_col(id, member, day, kind, amount, score, deleted)
    WITH (key_order = 'member, day', preagg = 'off', track_changes = 'ctid');
CREATE INDEX sp_col_s ON sp_facts_s USING sift_col(id, member, day, kind, amount, score, deleted)
    WITH (key_order = 'member, day', preagg = 'off', track_changes = 'ctid');

SET sift.test_scope_force_dense = on;
CREATE INDEX sp_scope_dense ON sp_facts_d USING sift_scope(member, day)
    WITH (base = 'sp_col_d', pairs = 'sp_pairs(member, grp) using sp_pairs_pkey',
          dims = 'kind', measures = 'amount, score: [6, 8]', refresh = 'manual')
    WHERE NOT deleted;

SET sift.test_scope_force_dense = off;
CREATE INDEX sp_scope_sparse ON sp_facts_s USING sift_scope(member, day)
    WITH (base = 'sp_col_s', pairs = 'sp_pairs(member, grp) using sp_pairs_pkey',
          dims = 'kind', measures = 'amount, score: [6, 8]', refresh = 'manual')
    WHERE NOT deleted;

SELECT 'size_smaller',
       (SELECT bytes FROM sift.scope_stats('sp_scope_sparse')) <
       (SELECT bytes FROM sift.scope_stats('sp_scope_dense'));

SELECT 'check_init',
       (SELECT count(*) FROM sift.check('sp_scope_dense', true)),
       (SELECT count(*) FROM sift.check('sp_scope_sparse', true));

CREATE FUNCTION pg_temp.check_parity(tag text, tmpl text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
    q_d      text := replace(tmpl, '__TBL__', 'sp_facts_d');
    q_s      text := replace(tmpl, '__TBL__', 'sp_facts_s');
    d_dense  int;
    d_sparse int;
    d_both   int;
BEGIN
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    EXECUTE 'CREATE TEMP TABLE _p_heap AS ' || q_d;

    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    EXECUTE 'CREATE TEMP TABLE _p_dense AS ' || q_d;
    EXECUTE 'CREATE TEMP TABLE _p_sparse AS ' || q_s;

    SELECT count(*) INTO d_dense  FROM ((TABLE _p_heap EXCEPT ALL TABLE _p_dense)  UNION ALL (TABLE _p_dense  EXCEPT ALL TABLE _p_heap)) x;
    SELECT count(*) INTO d_sparse FROM ((TABLE _p_heap EXCEPT ALL TABLE _p_sparse) UNION ALL (TABLE _p_sparse EXCEPT ALL TABLE _p_heap)) x;
    SELECT count(*) INTO d_both   FROM ((TABLE _p_dense EXCEPT ALL TABLE _p_sparse) UNION ALL (TABLE _p_sparse EXCEPT ALL TABLE _p_dense)) x;
    DROP TABLE _p_heap, _p_dense, _p_sparse;
    RETURN format('%s|%s|%s|%s', tag, d_dense, d_sparse, d_both);
END $$;

SELECT pg_temp.check_parity('init_all', $q$
    SELECT count(*) c0, count(amount) c1, sum(amount) s1, min(amount) mn1, max(amount) mx1,
           count(score) c2, sum(score)::numeric(12,2) s2, min(score) mn2, max(score) mx2,
           count(*) FILTER (WHERE score >= 6) b1, min(day) dmin, max(day) dmax
    FROM __TBL__ JOIN sp_pairs USING (member)
    WHERE grp = 3 AND NOT deleted
$q$);

SELECT pg_temp.check_parity('init_dim', $q$
    SELECT kind, count(*) c0, count(amount) c1, sum(amount) s1, min(amount) mn1, max(amount) mx1,
           count(*) FILTER (WHERE score >= 6) b1
    FROM __TBL__ JOIN sp_pairs USING (member)
    WHERE grp = 3 AND NOT deleted
    GROUP BY kind ORDER BY kind
$q$);

SELECT pg_temp.check_parity('init_dayrange', $q$
    SELECT count(*) c0, count(amount) c1, sum(amount) s1, min(amount) mn1, max(amount) mx1,
           min(day) dmin, max(day) dmax
    FROM __TBL__ JOIN sp_pairs USING (member)
    WHERE grp = 3 AND NOT deleted
      AND day >= date '2024-02-10' AND day <= date '2024-05-20'
$q$);

SELECT pg_temp.check_parity('init_perday', $q$
    SELECT day, count(*) c0, count(amount) c1, sum(amount) s1, min(amount) mn1, max(amount) mx1
    FROM __TBL__ JOIN sp_pairs USING (member)
    WHERE grp = 3 AND NOT deleted
      AND day >= date '2024-01-10' AND day <= date '2024-04-10'
    GROUP BY day ORDER BY day
$q$);

SELECT pg_temp.check_parity('init_month', $q$
    SELECT date_trunc('month', day) mo, count(*) c0, sum(amount) s1, min(amount) mn1, max(amount) mx1
    FROM __TBL__ JOIN sp_pairs USING (member)
    WHERE grp = 3 AND NOT deleted
    GROUP BY 1 ORDER BY 1
$q$);

SELECT pg_temp.check_parity('init_topk', $q$
    SELECT id, day, amount
    FROM __TBL__ JOIN sp_pairs USING (member)
    WHERE grp = 3 AND NOT deleted
    ORDER BY day DESC, id DESC LIMIT 10
$q$);

-- Incremental mutations: delete extrema & singleton days, update, insert new days
DELETE FROM sp_facts_d WHERE member IN (3, 67) AND id % 5 = 0;
DELETE FROM sp_facts_s WHERE member IN (3, 67) AND id % 5 = 0;
UPDATE sp_facts_d SET amount = 999, score = 9.5 WHERE member = 3 AND id = (SELECT min(id) FROM sp_facts_d WHERE member = 3);
UPDATE sp_facts_s SET amount = 999, score = 9.5 WHERE member = 3 AND id = (SELECT min(id) FROM sp_facts_s WHERE member = 3);
INSERT INTO sp_facts_d VALUES
    (30001, 3, date '2024-03-14', 2, -50, 7.0, false),
    (30002, 67, date '2024-03-14', 4, NULL, NULL, false),
    (30003, 3, date '2024-06-22', 1, 42, 2.5, true);
INSERT INTO sp_facts_s VALUES
    (30001, 3, date '2024-03-14', 2, -50, 7.0, false),
    (30002, 67, date '2024-03-14', 4, NULL, NULL, false),
    (30003, 3, date '2024-06-22', 1, 42, 2.5, true);

SELECT status FROM sift.maintain('sp_col_d') \g /dev/null
SELECT status FROM sift.maintain('sp_col_s') \g /dev/null
SET sift.test_scope_force_dense = on;
SELECT status FROM sift.maintain('sp_scope_dense') \g /dev/null
SET sift.test_scope_force_dense = off;
SELECT status FROM sift.maintain('sp_scope_sparse') \g /dev/null

SELECT 'check_after',
       (SELECT count(*) FROM sift.check('sp_scope_dense', true)),
       (SELECT count(*) FROM sift.check('sp_scope_sparse', true));

SELECT pg_temp.check_parity('after_all', $q$
    SELECT count(*) c0, count(amount) c1, sum(amount) s1, min(amount) mn1, max(amount) mx1,
           count(score) c2, sum(score)::numeric(12,2) s2, min(score) mn2, max(score) mx2,
           count(*) FILTER (WHERE score >= 6) b1, min(day) dmin, max(day) dmax
    FROM __TBL__ JOIN sp_pairs USING (member)
    WHERE grp = 3 AND NOT deleted
$q$);

SELECT pg_temp.check_parity('after_dayrange', $q$
    SELECT count(*) c0, count(amount) c1, sum(amount) s1, min(amount) mn1, max(amount) mx1,
           min(day) dmin, max(day) dmax
    FROM __TBL__ JOIN sp_pairs USING (member)
    WHERE grp = 3 AND NOT deleted
      AND day >= date '2024-02-10' AND day <= date '2024-05-20'
$q$);

SELECT pg_temp.check_parity('after_perday', $q$
    SELECT day, count(*) c0, count(amount) c1, sum(amount) s1, min(amount) mn1, max(amount) mx1
    FROM __TBL__ JOIN sp_pairs USING (member)
    WHERE grp = 3 AND NOT deleted
      AND day >= date '2024-01-10' AND day <= date '2024-04-10'
    GROUP BY day ORDER BY day
$q$);

SELECT pg_temp.check_parity('after_topk', $q$
    SELECT id, day, amount
    FROM __TBL__ JOIN sp_pairs USING (member)
    WHERE grp = 3 AND NOT deleted
    ORDER BY day DESC, id DESC LIMIT 10
$q$);

-- Non-midnight timestamp parity
CREATE TABLE sp_ts_d(id int, member int NOT NULL, ts timestamp NOT NULL, v int);
INSERT INTO sp_ts_d SELECT i, i % 32, timestamp '2024-01-01 00:00:00' + (i * 37) * interval '13 minutes',
    CASE WHEN i % 7 = 0 THEN NULL ELSE i % 53 END
FROM generate_series(1, 512) i;
CREATE TABLE sp_ts_s AS TABLE sp_ts_d;
VACUUM (FREEZE, ANALYZE) sp_ts_d, sp_ts_s;
CREATE INDEX sp_ts_col_d ON sp_ts_d USING sift_col(id, member, ts, v)
    WITH (key_order = 'member, ts', preagg = 'off', track_changes = 'ctid');
CREATE INDEX sp_ts_col_s ON sp_ts_s USING sift_col(id, member, ts, v)
    WITH (key_order = 'member, ts', preagg = 'off', track_changes = 'ctid');
SET sift.test_scope_force_dense = on;
CREATE INDEX sp_ts_dense ON sp_ts_d USING sift_scope(member, ts)
    WITH (base = 'sp_ts_col_d', pairs = 'sp_pairs(member, grp) using sp_pairs_pkey', measures = 'v', refresh = 'manual');
SET sift.test_scope_force_dense = off;
CREATE INDEX sp_ts_sparse ON sp_ts_s USING sift_scope(member, ts)
    WITH (base = 'sp_ts_col_s', pairs = 'sp_pairs(member, grp) using sp_pairs_pkey', measures = 'v', refresh = 'manual');

SELECT 'ts_size_smaller',
       (SELECT bytes FROM sift.scope_stats('sp_ts_sparse')) <
       (SELECT bytes FROM sift.scope_stats('sp_ts_dense'));

SELECT 'ts_check',
       (SELECT count(*) FROM sift.check('sp_ts_dense', true)),
       (SELECT count(*) FROM sift.check('sp_ts_sparse', true));

CREATE FUNCTION pg_temp.check_ts_parity(tag text, tmpl text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
    q_d      text := replace(tmpl, '__TBL__', 'sp_ts_d');
    q_s      text := replace(tmpl, '__TBL__', 'sp_ts_s');
    d_dense  int;
    d_sparse int;
    d_both   int;
BEGIN
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    EXECUTE 'CREATE TEMP TABLE _p_heap AS ' || q_d;

    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    EXECUTE 'CREATE TEMP TABLE _p_dense AS ' || q_d;
    EXECUTE 'CREATE TEMP TABLE _p_sparse AS ' || q_s;

    SELECT count(*) INTO d_dense  FROM ((TABLE _p_heap EXCEPT ALL TABLE _p_dense)  UNION ALL (TABLE _p_dense  EXCEPT ALL TABLE _p_heap)) x;
    SELECT count(*) INTO d_sparse FROM ((TABLE _p_heap EXCEPT ALL TABLE _p_sparse) UNION ALL (TABLE _p_sparse EXCEPT ALL TABLE _p_heap)) x;
    SELECT count(*) INTO d_both   FROM ((TABLE _p_dense EXCEPT ALL TABLE _p_sparse) UNION ALL (TABLE _p_sparse EXCEPT ALL TABLE _p_dense)) x;
    DROP TABLE _p_heap, _p_dense, _p_sparse;
    RETURN format('%s|%s|%s|%s', tag, d_dense, d_sparse, d_both);
END $$;

SELECT pg_temp.check_ts_parity('ts_dayrange', $q$
    SELECT count(*) c0, count(v) c1, sum(v) s1, min(v) mn1, max(v) mx1, min(ts) tmin, max(ts) tmax
    FROM __TBL__ JOIN sp_pairs USING (member)
    WHERE grp = 5 AND ts >= timestamp '2024-01-05 00:00:00' AND ts < timestamp '2024-03-10 00:00:00'
$q$);

DROP FUNCTION pg_temp.check_ts_parity(text, text);
DROP FUNCTION pg_temp.check_parity(text, text);
DROP TABLE sp_ts_d, sp_ts_s, sp_facts_d, sp_facts_s, sp_pairs CASCADE;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
