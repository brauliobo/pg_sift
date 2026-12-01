CREATE EXTENSION pg_sift;

SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET timezone = 'UTC';
\pset format unaligned

CREATE TABLE facts (id int, during daterange, observed tsrange, recorded tstzrange);
CREATE TABLE events (LIKE facts);
CREATE TABLE orders (LIKE facts) USING sift_table;

INSERT INTO facts
SELECT id,
       CASE WHEN id % 11 = 0 THEN NULL WHEN id > 600 AND id % 11 = 1 THEN 'empty'
            WHEN id > 600 AND id % 11 = 2 THEN daterange(NULL, d)
            WHEN id > 600 AND id % 11 = 3 THEN daterange(d, NULL)
            WHEN id > 600 AND id % 11 = 4 THEN daterange('-infinity', 'infinity', '[]')
            ELSE daterange(d, d + 2, b) END,
       CASE WHEN id % 11 = 0 THEN NULL WHEN id > 600 AND id % 11 = 1 THEN 'empty'
            WHEN id > 600 AND id % 11 = 2 THEN tsrange(NULL, d)
            WHEN id > 600 AND id % 11 = 3 THEN tsrange(d, NULL)
            WHEN id > 600 AND id % 11 = 4 THEN tsrange('-infinity', 'infinity', '[]')
            ELSE tsrange(d, d + interval '2 days', b) END,
       CASE WHEN id % 11 = 0 THEN NULL WHEN id > 600 AND id % 11 = 1 THEN 'empty'
            WHEN id > 600 AND id % 11 = 2 THEN tstzrange(NULL, d)
            WHEN id > 600 AND id % 11 = 3 THEN tstzrange(d, NULL)
            WHEN id > 600 AND id % 11 = 4 THEN tstzrange('-infinity', 'infinity', '[]')
            ELSE tstzrange(d, d + interval '2 days', b) END
FROM generate_series(1, 1200) id,
LATERAL (SELECT date '2025-01-01' + id % 4 + CASE WHEN id > 600 THEN 1 ELSE 0 END AS d,
                (ARRAY['[)', '[]', '(]', '()'])[1 + id % 4] AS b) input;

INSERT INTO events SELECT * FROM facts WHERE id <= 600;
CREATE INDEX events_col ON events USING sift_col (id, during, observed, recorded);
INSERT INTO orders SELECT * FROM facts WHERE id <= 600;
VACUUM (FREEZE, ANALYZE) events;
VACUUM (FREEZE, ANALYZE) orders;
ANALYZE facts;

CREATE FUNCTION check_range(predicate text, zone boolean) RETURNS void LANGUAGE plpgsql AS $$
DECLARE
	q text := 'SELECT id, count(*) FROM %I WHERE %s GROUP BY id ORDER BY id';
	heap_filter text := CASE WHEN zone THEN ' AND id <= 600' ELSE '' END;
	plan jsonb;
	ref int[];
	got int[];
	rel text;
BEGIN
	EXECUTE 'SELECT ARRAY(SELECT id FROM (' || format(q, 'facts', '(' || predicate || ')' || heap_filter) || ') r WHERE count = 1)' INTO ref;
	FOREACH rel IN ARRAY ARRAY['events', 'orders'] LOOP
		EXECUTE 'SELECT ARRAY(SELECT id FROM (' || format(q, rel, predicate) || ') r WHERE count = 1)' INTO got;
		IF got IS DISTINCT FROM ref THEN
			RAISE EXCEPTION 'range predicate % differs on %', predicate, rel;
		END IF;
		IF zone THEN
			EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON) ' || format(q, rel, predicate) INTO plan;
			IF NOT jsonb_path_exists(plan, '$.** ? (@."Custom Plan Provider" == "Sift Aggregate")')
			   OR NOT jsonb_path_exists(plan, '$.**."Pruned By Zone Map" ? (@ > 0)') THEN
				RAISE EXCEPTION 'expected zone pruning for % on %: %', predicate, rel, plan;
			END IF;
		END IF;
	END LOOP;
END $$;

SET seq_page_cost = 40;
SELECT count(check_range(predicate, true)) AS pruned_cases
FROM (VALUES
	($$during && daterange('2025-03-01', '2025-03-02')$$),
	($$during @> date '2025-03-01'$$),
	($$during <@ daterange('2025-03-01', '2025-03-02')$$),
	($$lower(during) >= date '2025-03-01'$$),
	($$date '2024-01-01' > upper(during)$$),
	($$observed && tsrange('2025-03-01', '2025-03-02')$$),
	($$observed @> timestamp '2025-03-01'$$),
	($$observed <@ tsrange('2025-03-01', '2025-03-02')$$),
	($$lower(observed) > timestamp '2025-03-01'$$),
	($$upper(observed) < timestamp '2024-01-01'$$),
	($$recorded && tstzrange('2025-03-01', '2025-03-02')$$),
	($$recorded @> timestamptz '2025-03-01'$$),
	($$recorded <@ tstzrange('2025-03-01', '2025-03-02')$$),
	($$lower(recorded) = timestamptz '2025-03-01'$$),
	($$upper(recorded) <= timestamptz '2024-01-01'$$)
) cases(predicate);

INSERT INTO events SELECT * FROM facts WHERE id > 600;
INSERT INTO orders SELECT * FROM facts WHERE id > 600;
VACUUM (FREEZE, ANALYZE) events;
VACUUM (FREEZE, ANALYZE) orders;

SELECT count(check_range(predicate, false)) AS cases
FROM (VALUES
	($$during && daterange('2025-01-02', '2025-01-04', '[]')$$),
	($$during @> date '2025-01-03'$$),
	($$during <@ daterange('2025-01-01', '2025-01-08', '()')$$),
	($$lower(during) = date '2025-01-03'$$),
	($$date '2025-01-04' >= upper(during)$$),
	($$observed && tsrange('2025-01-02', '2025-01-04', '()')$$),
	($$observed @> timestamp '2025-01-03'$$),
	($$observed <@ tsrange('2025-01-01', '2025-01-08', '(]')$$),
	($$lower(observed) >= timestamp '2025-04-01'$$),
	($$upper(observed) < timestamp '2025-01-04'$$),
	($$recorded && tstzrange('2025-01-02', '2025-01-04', '[]')$$),
	($$recorded @> timestamptz '2025-01-03'$$),
	($$recorded <@ tstzrange('2025-01-01', '2025-01-08', '[)')$$),
	($$lower(recorded) <= timestamptz '2025-01-03'$$),
	($$upper(recorded) = timestamptz '2025-01-04'$$),
	($$during && daterange(NULL, NULL)$$),
	($$observed <@ 'empty'::tsrange$$),
	($$observed && 'empty'::tsrange$$),
	($$observed @> timestamp 'infinity'$$),
	($$observed && tsrange('-infinity', 'infinity', '[]')$$),
	($$lower(observed) = timestamp '-infinity'$$),
	($$upper(observed) IS NULL$$),
	($$during IS NULL OR recorded IS NULL$$),
	($$during @> NULL::date$$)
) cases(predicate);
RESET seq_page_cost;

DROP FUNCTION check_range(text, boolean);
DROP TABLE facts, events, orders;
DROP EXTENSION pg_sift;
