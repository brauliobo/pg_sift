-- A sift_col index on a fact table must not inflate row estimates or force a full lookup scan
-- for a bounded primary-key = ANY(...) page joined to a unique lookup table, whether Sift
-- scan/aggregate GUCs are on or off. Overlapping high-cardinality zones in card_est must also
-- scale by the zone range's table-wide NDV rather than a single granule's row count.
SET client_min_messages = warning;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET work_mem = '32MB';
SET seq_page_cost = 100;
SET random_page_cost = 4;
SET default_statistics_target = 512;

CREATE UNLOGGED TABLE klr_items (id int PRIMARY KEY, bucket int, label text);
CREATE INDEX klr_items_cover ON klr_items (id) INCLUDE (bucket);
CREATE UNLOGGED TABLE klr_nodes (id int PRIMARY KEY, weight int);
CREATE UNLOGGED TABLE klr_events (
	seq int PRIMARY KEY,
	item_id int,
	node_id int,
	flag int,
	reading int,
	payload jsonb
);

INSERT INTO klr_items
SELECT i, i % 7, md5(i::text)
FROM generate_series(1, 8192) i;

INSERT INTO klr_nodes
SELECT i, i % 31
FROM generate_series(1, 1024) i;

INSERT INTO klr_events
SELECT (i::bigint * 15485863 % 2147483647)::int,
	CASE WHEN i <= 256 THEN 8159 WHEN i % 301 <> 0 THEN 1 + i % 8192 END,
	CASE WHEN i % 41 <> 0 THEN 1 + i % 1024 END,
	CASE WHEN i % 23 = 0 THEN 1 END,
	i % 91,
	'[{"val":3},{"val":5}]'::jsonb
FROM generate_series(1, 49152) i;

VACUUM (FREEZE, ANALYZE) klr_events;
VACUUM (FREEZE, ANALYZE) klr_items;
VACUUM (FREEZE, ANALYZE) klr_nodes;

CREATE TEMP TABLE klr_checks (
	stage text,
	label text,
	ids int,
	estimated int,
	returned int,
	visited numeric,
	diff int
);

CREATE TEMP TABLE klr_oracle AS
SELECT ''::text AS label, e.seq, e.item_id, e.node_id, e.flag, e.reading, i.bucket, i.label AS item_label, n.weight, NULL::bigint AS total
FROM klr_events e
JOIN klr_items i ON i.id = e.item_id
LEFT JOIN klr_nodes n ON n.id = e.node_id
WITH NO DATA;

CREATE FUNCTION pg_temp.klr_probe(stage text) RETURNS void LANGUAGE plpgsql AS $$
DECLARE
	allowed int[] := ARRAY(SELECT generate_series(4064, 8159));
	one_keys int[] := ARRAY(SELECT seq FROM klr_events WHERE item_id = 8159 AND flag IS NULL ORDER BY seq LIMIT 240);
	extra_keys int[] := ARRAY(SELECT seq FROM klr_events WHERE item_id = 8158 AND flag IS NULL ORDER BY seq LIMIT 4);
	q text := 'SELECT e.seq, e.item_id, e.node_id, e.flag, e.reading, i.bucket, p.label AS item_label, n.weight, stats.total
		FROM klr_events e
		JOIN klr_items i ON i.id = e.item_id
		LEFT JOIN LATERAL (SELECT * FROM klr_items ip WHERE ip.id = e.item_id) p ON true
		LEFT JOIN LATERAL (SELECT * FROM klr_nodes nr WHERE nr.id = e.node_id) n ON true
		LEFT JOIN LATERAL (SELECT sum(x.val + i.bucket) total FROM jsonb_to_recordset(e.payload) x(val int)) stats ON true
		WHERE e.flag IS NULL AND e.item_id = ANY(%L::int[]) AND e.seq = ANY(%L::int[])';
	c record;
	j jsonb;
	plan jsonb;
BEGIN
	FOR c IN SELECT * FROM (VALUES
		('one_key', one_keys),
		('two_keys', one_keys || extra_keys)
	) v(label, keys) LOOP
		IF stage = 'baseline' THEN
			EXECUTE format('INSERT INTO klr_oracle SELECT %L, t.* FROM (%s) t', c.label, format(q, allowed, c.keys));
		END IF;
		EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE klr_obs AS ' || format(q, allowed, c.keys) INTO j;
		plan := j #> '{0,Plan}';
		INSERT INTO klr_checks
		SELECT stage, c.label,
			(SELECT count(DISTINCT k) FROM unnest(c.keys) u(k)),
			(plan ->> 'Plan Rows')::int,
			(SELECT count(*) FROM klr_obs),
			(SELECT max((v ->> 'Actual Rows')::numeric * (v ->> 'Actual Loops')::numeric)
			 FROM jsonb_path_query(plan, 'strict $.** ? (@."Relation Name" == "klr_items")') v),
			(SELECT count(*) FROM (
				(SELECT seq, item_id, node_id, flag, reading, bucket, item_label, weight, total FROM klr_obs
				 EXCEPT ALL
				 SELECT seq, item_id, node_id, flag, reading, bucket, item_label, weight, total FROM klr_oracle WHERE label = c.label)
				UNION ALL
				(SELECT seq, item_id, node_id, flag, reading, bucket, item_label, weight, total FROM klr_oracle WHERE label = c.label
				 EXCEPT ALL
				 SELECT seq, item_id, node_id, flag, reading, bucket, item_label, weight, total FROM klr_obs)
			) delta);
		DROP TABLE klr_obs;
	END LOOP;
END $$;

SELECT pg_temp.klr_probe('baseline');

SET sift.async_maintenance = off;
CREATE INDEX klr_events_sift ON klr_events USING sift_col (seq, item_id, node_id, flag, reading)
	WITH (key_order = 'item_id,seq', preagg = 'off');

SELECT pg_temp.klr_probe('indexed');

SET sift.enable_agg = off;
SET sift.enable_scan = off;
SET sift.enable_col_scan = off;
SELECT pg_temp.klr_probe('switches_off');

RESET sift.enable_agg;
RESET sift.enable_scan;
RESET sift.enable_col_scan;
RESET sift.async_maintenance;

SELECT stage, label, ids,
	returned = ids AS exact_rows,
	diff = 0 AS exact_match,
	estimated <= ids AS within_key_bound,
	visited IS NOT NULL AND visited <= ids * 2 AS keyed_lookup
FROM klr_checks
ORDER BY CASE stage WHEN 'baseline' THEN 1 WHEN 'indexed' THEN 2 ELSE 3 END, label;

SELECT bool_and(c.estimated = b.estimated) AS matches_baseline_estimate
FROM klr_checks c
JOIN klr_checks b ON b.stage = 'baseline' AND b.label = c.label
WHERE c.stage IN ('indexed', 'switches_off');

-- Also verify overlapping-zone = ANY(...) estimation without a unique index (exercises card_est range_ndv directly)
CREATE FUNCTION pg_temp.klr_explain_json(q text) RETURNS jsonb LANGUAGE plpgsql AS $$
DECLARE j jsonb;
BEGIN
	EXECUTE 'EXPLAIN (FORMAT JSON) ' || q INTO j;
	RETURN j;
END $$;

CREATE UNLOGGED TABLE klr_events_nouniq AS SELECT seq, item_id, flag FROM klr_events;
SET sift.async_maintenance = off;
CREATE INDEX klr_events_nouniq_sift ON klr_events_nouniq USING sift_col (seq, item_id, flag)
	WITH (key_order = 'item_id,seq', preagg = 'off');
RESET sift.async_maintenance;
VACUUM (FREEZE, ANALYZE) klr_events_nouniq;

SELECT (j #> '{0,Plan}' ->> 'Plan Rows')::int <= 240 AS nouniq_within_bound
FROM (
	SELECT pg_temp.klr_explain_json(format(
		'SELECT seq FROM klr_events_nouniq WHERE flag IS NULL AND item_id = ANY(%L::int[]) AND seq = ANY(%L::int[])',
		ARRAY(SELECT generate_series(4064, 8159)),
		ARRAY(SELECT seq FROM klr_events WHERE item_id = 8159 AND flag IS NULL ORDER BY seq LIMIT 240)
	)) AS j
) s;

DROP TABLE klr_events_nouniq, klr_events, klr_items, klr_nodes;
DROP TABLE klr_checks, klr_oracle;
RESET default_statistics_target;
RESET random_page_cost;
RESET seq_page_cost;
RESET work_mem;
RESET max_parallel_maintenance_workers;
RESET max_parallel_workers_per_gather;
RESET jit;
RESET client_min_messages;
