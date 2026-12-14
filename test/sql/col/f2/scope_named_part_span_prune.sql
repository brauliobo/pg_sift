\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
\ir test/common/sql/col/f2/derived.sql
SET sift.async_maintenance = off;
SET sift.agg_force = on;
SET sift.test_limits = 'f2_granule_rows=128';

CREATE TABLE dim_pairs (member int, owner_id int, PRIMARY KEY (member, owner_id));
INSERT INTO dim_pairs VALUES (0, 1), (1, 1), (2, 2), (3, 2);

CREATE TABLE facts (id int PRIMARY KEY, day date, member int, category int, amount int, excluded_at timestamp);
CREATE INDEX facts_base ON facts USING sift_col (id, day, member, category, amount, excluded_at)
	WITH (key_order = 'id', time_slice = '1 month', track_changes = 'ctid', preagg = 'off');

SELECT sift._test_f2_split('facts_base', 1, NULL, 513) > 1;

INSERT INTO facts
SELECT i,
	CASE WHEN i <= 512 THEN date '2024-06-01' ELSE date '2026-06-01' END,
	i % 4, i % 3, i, NULL
FROM generate_series(1, 1024) i;

SELECT bool_and(sift._test_f2_slab_flush('facts_base', part_id, key_lo))
FROM sift._test_f2_partitions('facts_base')
WHERE has_slab;

ANALYZE facts;
ANALYZE dim_pairs;

CREATE INDEX facts_scope ON facts USING sift_scope (member, day)
	WITH (pairs = 'dim_pairs(member, owner_id)', dims = 'category', measures = 'amount')
	WHERE excluded_at IS NULL;

SELECT 'parts', count(*) = 2, min(key_lo) = 513, bool_and(nparts > 0 AND NOT has_slab)
FROM sift._test_f2_partitions('facts_base');

-- Compact only the 2026 partition past SIFT_BRIDGE_MAX_HOPS without refreshing facts_scope.
DO $$
DECLARE
	p record;
	gens bigint[];
BEGIN
	SELECT part_id, key_lo INTO STRICT p
	FROM sift._test_f2_partitions('facts_base')
	WHERE key_lo = 513;

	FOR i IN 1..5 LOOP
		SELECT array_agg(part_gen ORDER BY part_gen) INTO gens
		FROM sift._test_f2_parts('facts_base', p.part_id, p.key_lo);
		PERFORM sift._test_f2_compact('facts_base', p.part_id, p.key_lo, gens);
	END LOOP;
END $$;

CREATE FUNCTION pg_temp.check_span(label text, q text) RETURNS TABLE (
	step text, parity bool, source text, reason text
) LANGUAGE plpgsql AS $$
DECLARE plan jsonb := pg_temp.derived_plan(q, true, false);
BEGIN
	RETURN QUERY SELECT label, pg_temp.derived_same(q),
		plan->>'Scope Source', plan->>'Scope Fallback';
END $$;

SELECT $$SELECT category, count(*), sum(amount) FROM facts
	WHERE excluded_at IS NULL
	AND member IN (SELECT member FROM dim_pairs WHERE owner_id = 1)
	AND day >= date '2024-06-01' AND day < date '2024-07-01'
	GROUP BY category$$ AS q_2024_key \gset

SELECT $$SELECT p.owner_id, f.category, count(*), sum(f.amount)
	FROM facts f JOIN dim_pairs p ON p.member = f.member
	WHERE f.excluded_at IS NULL
	AND f.day >= date '2024-06-01' AND f.day < date '2024-07-01'
	GROUP BY p.owner_id, f.category$$ AS q_2024_all \gset

SELECT $$SELECT category, count(*), sum(amount) FROM facts
	WHERE excluded_at IS NULL
	AND member IN (SELECT member FROM dim_pairs WHERE owner_id = 1)
	AND day >= date '2026-06-01' AND day < date '2026-07-01'
	GROUP BY category$$ AS q_2026_key \gset

SELECT $$SELECT category, count(*), sum(amount) FROM facts
	WHERE excluded_at IS NULL
	AND member IN (SELECT member FROM dim_pairs WHERE owner_id = 1)
	GROUP BY category$$ AS q_unbounded \gset

-- Cold 2024 queries stay on the stored summary despite missing bridge in disjoint 2026 partition.
SELECT * FROM pg_temp.check_span('cold_2024_key', :'q_2024_key');
SELECT * FROM pg_temp.check_span('cold_2024_all', :'q_2024_all');

-- Hot 2026 and unbounded queries fall back cleanly with exact parity.
SELECT * FROM pg_temp.check_span('hot_2026_key', :'q_2026_key');
SELECT * FROM pg_temp.check_span('unbounded', :'q_unbounded');

-- Moving a 2026 row into 2024 via col_delta sets SIFT_CDLA_DIRTY_TIME; stay conservative.
UPDATE facts SET day = date '2024-06-15' WHERE id = 513;
SELECT * FROM pg_temp.check_span('dirty_time_2024', :'q_2024_key');

DROP TABLE facts, dim_pairs;
DROP EXTENSION pg_sift_test, pg_sift;
