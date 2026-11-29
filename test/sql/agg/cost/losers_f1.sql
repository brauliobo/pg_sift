-- Format 1: the statements of agg/cost/losers on a Format 1 index. The planner compares walking the entity's global order with a b-tree walk and PostgreSQL's sort.
-- Short limits keep the native plan. Larger limits can take the global order.
CREATE EXTENSION pg_sift;
SET sift.test_create_format1 = on;
SET max_parallel_workers_per_gather = 0;
-- one build process and the statistics of every row: the plans of the lists near a tie follow neither how workers split the rows of the build nor the rows ANALYZE samples
SET max_parallel_maintenance_workers = 0;
SET default_statistics_target = 10000;
SET client_min_messages = warning;
SET sift.async_maintenance = off;
CREATE TABLE events (id int PRIMARY KEY, entity int NOT NULL, d date NOT NULL, kind int NOT NULL, amount int NOT NULL) WITH (autovacuum_enabled = false);
-- 500 entities of 160 to 20,000 rows: the number of an entity is the cube of a uniform value
INSERT INTO events SELECT g, 1 + (500 * power((hashint4(g) & 2147483647) / 2147483648.0, 3))::int, date '2020-01-01' + (hashint4(g + 1) & 2147483647) % 2000, (hashint4(g + 2) & 2147483647) % 20, g % 1000
-- 200,000 rows: lists of entities from 160 to 20,000 rows, the sizes where the b-tree plan and the Top-N scan trade places
FROM generate_series(1, 200000) g;
CREATE INDEX events_entity_d ON events (entity, d);
CREATE INDEX events_col ON events USING sift_col (id, entity, d, kind, amount) WITH (key_columns = 'entity', key_order = 'entity, d');
VACUUM (FREEZE, ANALYZE) events;

CREATE FUNCTION plan(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE line text;
BEGIN
	FOR line IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		IF line ~ 'Custom Scan \(Sift (Aggregate|Ordered Scan|Streaming Aggregate|Two-Level Aggregate|Top-N|Window|Distinct On|Join Filter|Hash Join|As-Of Join|Join Key Aggregate|Scope Scan|Scope Summary)\)' THEN RETURN 'sift'; END IF;
	END LOOP;
	RETURN 'native';
END $$;

SELECT entity, size, lim, plan(format('SELECT id, d, amount FROM events WHERE entity = %s ORDER BY d DESC, id LIMIT %s', entity, lim)) AS plan
FROM (SELECT entity, count(*) AS size FROM events WHERE entity IN (1, 2, 10, 40, 120, 300) GROUP BY entity) e, (VALUES (20), (200), (1000)) l(lim)
ORDER BY entity, lim;

SELECT q, plan(q) AS plan FROM (VALUES
	('SELECT id, d, amount FROM events ORDER BY amount DESC, id LIMIT 10'),
	('SELECT id, d, amount FROM events ORDER BY d DESC, id LIMIT 200'),
	('SELECT id, d, amount FROM events WHERE kind = 3 ORDER BY amount DESC, id LIMIT 50'),
	('SELECT id, d, amount FROM events WHERE entity < 50 ORDER BY amount DESC, id LIMIT 100'),
	('SELECT id, d, amount FROM events ORDER BY amount DESC, id LIMIT 100 OFFSET 5000')) s(q);

DROP FUNCTION plan(text);
DROP TABLE events;
DROP EXTENSION pg_sift;
