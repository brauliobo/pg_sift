-- A date range that starts and ends inside a month is answered from the month aggregate and, for the days at its ends,
-- from the day aggregate. When the rows are in the order of their dates, the zone map proves one end of the range for
-- most granules, which must not carry over to the shorter ranges the two aggregates are asked for.
SET sift.test_create_format1 = off;
LOAD 'pg_sift';
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;

CREATE TEMP TABLE facts (
    id int PRIMARY KEY,
    entity_id int NOT NULL,
    event_date date NOT NULL,
    amount int NOT NULL,
    items jsonb NOT NULL
);
INSERT INTO facts
SELECT g, 1 + g % 3, DATE '2025-01-01' + g / 200, g % 10,
       jsonb_build_array(jsonb_build_object('kind', 'k' || g % 4, 'val', (g % 10)::float8))
FROM generate_series(0, 39999) g;
CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, event_date, amount, items)
    WITH (key_order = 'event_date', paths = 'items[]{kind astext, val float8}', preagg = 'off');
CREATE INDEX facts_day ON facts USING sift_preagg (entity_id, event_date)
    WITH (base = 'facts_col', measures = 'count(*), sum(amount)', granularity = 'granule');
CREATE INDEX facts_items_day ON facts USING sift_preagg (entity_id, event_date)
    WITH (base = 'facts_col', unnest = 'items', dims = 'kind', measures = 'avg(val), count(val), per_fact', granularity = 'granule');
VACUUM (ANALYZE) facts;

\i test/common/sql/agg/parity_default.sql

CREATE FUNCTION pg_temp.month_day_parity() RETURNS TABLE (dates text, whole_rows text, items text) LANGUAGE plpgsql AS $$
BEGIN
    FOREACH dates IN ARRAY ARRAY[
        $q$event_date BETWEEN DATE '2025-01-10' AND DATE '2025-05-10'$q$,
        $q$event_date BETWEEN DATE '2025-01-25' AND DATE '2025-04-03'$q$,
        $q$event_date >= DATE '2025-01-10' AND event_date < DATE '2025-06-20'$q$,
        $q$entity_id = 2 AND event_date BETWEEN DATE '2025-01-10' AND DATE '2025-05-10'$q$]
    LOOP
        whole_rows := pg_temp.check_parity(format('SELECT entity_id, count(*), sum(amount) FROM facts WHERE %s GROUP BY 1', dates));
        DROP TABLE _s, _p;
        items := pg_temp.check_parity(format('SELECT kind, count(*), sum(n), round(sum(v)::numeric, 4) FROM (
            SELECT f.id, f.entity_id, it.kind, count(it.val) AS n, avg(it.val) AS v
            FROM facts f, LATERAL jsonb_to_recordset(f.items) AS it(kind text, val float8)
            WHERE %s GROUP BY 1, 2, 3) per_fact GROUP BY 1', dates));
        DROP TABLE _s, _p;
        RETURN NEXT;
    END LOOP;
END $$;

-- 1. Months stored for each granule
CREATE INDEX facts_month ON facts USING sift_preagg (entity_id, date_trunc('month', event_date::timestamp))
    WITH (base = 'facts_col', measures = 'count(*), sum(amount)', granularity = 'granule');
CREATE INDEX facts_items_month ON facts USING sift_preagg (entity_id, date_trunc('month', event_date::timestamp))
    WITH (base = 'facts_col', unnest = 'items', dims = 'kind', measures = 'avg(val), count(val), per_fact', granularity = 'granule');
VACUUM (ANALYZE) facts;
SELECT * FROM pg_temp.month_day_parity();

-- 2. Months stored for the whole part
DROP INDEX facts_month, facts_items_month;
CREATE INDEX facts_month ON facts USING sift_preagg (entity_id, date_trunc('month', event_date::timestamp))
    WITH (base = 'facts_col', measures = 'count(*), sum(amount)', granularity = 'part');
CREATE INDEX facts_items_month ON facts USING sift_preagg (entity_id, date_trunc('month', event_date::timestamp))
    WITH (base = 'facts_col', unnest = 'items', dims = 'kind', measures = 'avg(val), count(val), per_fact', granularity = 'part');
VACUUM (ANALYZE) facts;
SELECT * FROM pg_temp.month_day_parity();
