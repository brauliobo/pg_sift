-- Two EXISTS (or IN) over one table, on the same unique key and with different conditions. PostgreSQL 18 merges them into one scan of the table
-- (self-join elimination) that has both conditions, and moves them off the FROM tree the scan reads, so the scan used to apply one of them
-- (`kind = 'k1'` and `kind = 'k4'` on a table that holds one kind per id counted the rows of the first). Such a query keeps the normal plan on
-- PostgreSQL 18.0 to 18.6 (18.7 and PostgreSQL 19 keep the relation as an inner join and the scan reads both conditions: the rows are the same, pushed or not,
-- and agg_semi_same_table_1.out is the output of 18.7); one EXISTS, an anti join and a semi join of two tables are pushed down as before. Every query runs with and without the scan:
-- the rows must be the same.
CREATE EXTENSION pg_sift;
SET enable_indexscan = off; SET enable_indexonlyscan = off; SET enable_bitmapscan = off;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET seq_page_cost = 1000;
SET random_page_cost = 1000;

CREATE TABLE items (id int PRIMARY KEY, kind text, grp int) WITH (autovacuum_enabled = false);
INSERT INTO items SELECT i, 'k' || i % 5, i % 7 FROM generate_series(0, 599) i;
CREATE TABLE others (id int PRIMARY KEY, kind text) WITH (autovacuum_enabled = false);
INSERT INTO others SELECT i, 'k' || i % 3 FROM generate_series(0, 599) i;
CREATE TABLE events (id int PRIMARY KEY, parent_id int, kind text, amount int) WITH (autovacuum_enabled = false);
INSERT INTO events SELECT i, CASE WHEN i % 31 = 0 THEN NULL ELSE i % 700 END, 'k' || i % 5, i % 1000 FROM generate_series(1, 6000) i;
CREATE INDEX events_col ON events USING sift_col (id, parent_id, kind, amount);
VACUUM (FREEZE, ANALYZE) items, others, events;

-- whether the scan answers the query, and the rows it differs by from the plan without it
CREATE FUNCTION check_same(q text) RETURNS TABLE (pushed bool, differences bigint) LANGUAGE plpgsql AS $$
DECLARE l text;
BEGIN
  SET LOCAL sift.enable_agg = off;
  EXECUTE 'CREATE TEMP TABLE r_off ON COMMIT DROP AS ' || q;
  SET LOCAL sift.enable_agg = on;
  EXECUTE 'CREATE TEMP TABLE r_on ON COMMIT DROP AS ' || q;
  SELECT count(*) INTO differences FROM ((TABLE r_off EXCEPT ALL TABLE r_on) UNION ALL (TABLE r_on EXCEPT ALL TABLE r_off)) d;
  pushed := false;
  FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
    pushed := pushed OR l ~ 'Custom Scan \(Sift (Aggregate|Ordered Scan|Streaming Aggregate|Two-Level Aggregate|Top-N|Window|Distinct On|Join Filter|Hash Join|As-Of Join|Join Key Aggregate|Scope Scan|Scope Summary)\)';
  END LOOP;
  DROP TABLE r_off, r_on;
  RETURN NEXT;
END $$;

-- the shapes PostgreSQL 18 merges: a second condition of the same table, a condition on another column, IN lists, in a group, with the table's columns read
SELECT differences, NOT pushed OR current_setting('server_version_num')::int NOT BETWEEN 180000 AND 189999 AS normal_plan_when_merged FROM check_same($q$
  SELECT count(amount) FROM events e WHERE EXISTS (SELECT 1 FROM items i WHERE i.id = e.parent_id AND i.kind = 'k1')
    AND EXISTS (SELECT 1 FROM items i WHERE i.id = e.parent_id AND i.kind = 'k4')$q$);
SELECT differences, NOT pushed OR current_setting('server_version_num')::int NOT BETWEEN 180000 AND 189999 AS normal_plan_when_merged FROM check_same($q$
  SELECT count(amount) FROM events e WHERE EXISTS (SELECT 1 FROM items i WHERE i.id = e.parent_id AND i.kind = 'k1')
    AND EXISTS (SELECT 1 FROM items i WHERE i.id = e.parent_id AND i.id < 300)$q$);
SELECT differences, NOT pushed OR current_setting('server_version_num')::int NOT BETWEEN 180000 AND 189999 AS normal_plan_when_merged FROM check_same($q$
  SELECT count(amount) FROM events e WHERE e.parent_id IN (SELECT id FROM items WHERE kind = 'k1') AND e.parent_id IN (SELECT id FROM items WHERE grp = 2)$q$);
SELECT differences, NOT pushed OR current_setting('server_version_num')::int NOT BETWEEN 180000 AND 189999 AS normal_plan_when_merged FROM check_same($q$
  SELECT e.kind, count(*), sum(amount) FROM events e WHERE EXISTS (SELECT 1 FROM items i WHERE i.id = e.parent_id AND i.grp < 3)
    AND EXISTS (SELECT 1 FROM items i WHERE i.id = e.parent_id AND i.grp > 1) GROUP BY e.kind$q$);
SELECT differences, NOT pushed OR current_setting('server_version_num')::int NOT BETWEEN 180000 AND 189999 AS normal_plan_when_merged FROM check_same($q$
  SELECT count(*) FROM events e WHERE EXISTS (SELECT 1 FROM items i WHERE i.id = e.parent_id AND i.kind = 'k1')
    AND EXISTS (SELECT 1 FROM items i WHERE i.id = e.parent_id AND i.kind <> 'k1')$q$);

-- not merged, and pushed down: one EXISTS, an EXISTS and a NOT EXISTS, two different tables, the same condition twice
SELECT * FROM check_same($q$SELECT count(amount) FROM events e WHERE EXISTS (SELECT 1 FROM items i WHERE i.id = e.parent_id AND i.kind = 'k1')$q$);
SELECT * FROM check_same($q$
  SELECT count(amount) FROM events e WHERE EXISTS (SELECT 1 FROM items i WHERE i.id = e.parent_id AND i.kind = 'k1')
    AND NOT EXISTS (SELECT 1 FROM items i WHERE i.id = e.parent_id AND i.grp = 3)$q$);
SELECT * FROM check_same($q$
  SELECT count(amount) FROM events e WHERE EXISTS (SELECT 1 FROM items i WHERE i.id = e.parent_id AND i.kind = 'k1')
    AND EXISTS (SELECT 1 FROM others o WHERE o.id = e.parent_id AND o.kind = 'k2')$q$);

-- a table merged into the scan of the same table as the OUTER side (IN over the table by its own unique key): the refusal names the merge (from_shape), never an outer join
SELECT bool_or(used OR slug = 'from_shape') AS pushed_or_merged, count(*) FILTER (WHERE slug = 'outer_join') AS outer_join_named
FROM sift.explain_why('SELECT kind, count(*) FROM events WHERE id IN (SELECT id FROM events WHERE amount > 500) GROUP BY kind') WHERE arm = 'single';

DROP TABLE events, items, others;
DROP FUNCTION check_same(text);
DROP EXTENSION pg_sift;
