-- One shape of scripts/bench/preagg-cell-cost.sh: psql -v codes=N -v runs=R -v dims='entity, region'
\set ON_ERROR_STOP on
\set QUIET on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET sift.async_maintenance = off;
SET sift.test_create_format1 = off;
SET sift.test_limits = 'f2_granule_rows=128';
SET maintenance_work_mem = '64MB';
\set rows 4096
\set span 4096
\set regions :codes
\ir ../../test/common/sql/col/f2/map_batches.sql
CREATE TABLE plain (LIKE events INCLUDING INDEXES);
INSERT INTO plain SELECT * FROM events ORDER BY id;
VACUUM (FREEZE, ANALYZE) plain;
CREATE INDEX events_pa ON events USING sift_preagg(:dims)
    WITH (unnest = 'scores.*', granularity = 'granule', refresh = 'manual',
          measures = 'avg(value), count(value), count(distinct id), count(distinct entity), buckets(value, 6, 8)');
CREATE FUNCTION pg_temp.ms(q text) RETURNS float8 LANGUAGE plpgsql AS $$
DECLARE p jsonb;
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) ' || q INTO p;
	RETURN (p->0->>'Execution Time')::float8;
END $$;
-- Stored (every granule from the summary) and raw (the same rows without one) alternate, so host load hits both alike;
-- the minimum of the runs is the work of the read.
CREATE FUNCTION pg_temp.pair_ms(q text, runs int, OUT stored float8, OUT raw float8) LANGUAGE plpgsql AS $$
BEGIN
	stored := 'infinity';
	raw := 'infinity';
	FOR i IN 1..runs LOOP
		PERFORM set_config('sift.agg_force', 'on', true);
		stored := least(stored, pg_temp.ms(q));
		PERFORM set_config('sift.agg_force', 'off', true);
		raw := least(raw, pg_temp.ms(replace(q, 'FROM events ', 'FROM plain ')));
	END LOOP;
END $$;
-- The cells a summary read decodes: all of a row-layout summary, the cells of the SoA blocks it reads of the other.
CREATE FUNCTION pg_temp.decoded(q text) RETURNS float8 LANGUAGE plpgsql AS $$
BEGIN
	PERFORM sift._test_f2_preagg_soa_stats(true);
	PERFORM set_config('sift.agg_force', 'on', true);
	PERFORM pg_temp.ms(q);
	PERFORM set_config('sift.agg_force', 'off', true);
	RETURN (SELECT CASE WHEN i.soa_bytes = 0 THEN i.total_cells ELSE i.total_cells::float8 * s.blocks_read / i.total_blocks END
	        FROM sift._test_f2_preagg_soa_stats() s, sift._test_f2_preagg_soa_info('events_pa') i);
END $$;
CREATE TEMP TABLE queries(name text, q text, mrows int8, elems int8);
INSERT INTO queries VALUES
	('count', $$SELECT entity, m.key, count(*) FROM events CROSS JOIN LATERAL jsonb_each_text(scores) m GROUP BY 1, 2$$,
	 (SELECT count(*) FROM events), (SELECT count(*) + sum((SELECT count(*) FROM jsonb_object_keys(scores))) FROM events)),
	('full', $$SELECT entity, m.key, count(*), count(DISTINCT id), count(DISTINCT entity),
	           count(DISTINCT id) FILTER (WHERE m.value::float8 < 6), round(avg(m.value::float8)::numeric, 6)
	           FROM events CROSS JOIN LATERAL jsonb_each_text(scores) m GROUP BY 1, 2$$,
	 (SELECT count(*) FROM events), (SELECT count(*) + sum((SELECT count(*) FROM jsonb_object_keys(scores))) FROM events)),
	('filtered', $$SELECT entity, m.key, count(*), count(DISTINCT id), count(DISTINCT entity),
	           count(DISTINCT id) FILTER (WHERE m.value::float8 < 6), round(avg(m.value::float8)::numeric, 6)
	           FROM events CROSS JOIN LATERAL jsonb_each_text(scores) m WHERE region = 'AB' GROUP BY 1, 2$$,
	 (SELECT count(*) FROM events WHERE region = 'AB'),
	 (SELECT count(*) + sum((SELECT count(*) FROM jsonb_object_keys(scores))) FROM events WHERE region = 'AB'));
SELECT :'dims', :codes, name,
       (SELECT sum(granules) FROM sift.parts('events_col')),
       pg_temp.decoded(q),
       (SELECT count(*) FROM events),
       mrows,
       elems,
       t.stored, t.raw
FROM queries, LATERAL pg_temp.pair_ms(q, :runs) t;
DROP TABLE events, plain;
