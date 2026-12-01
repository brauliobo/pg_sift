-- 64-bit delta wraparound and signed overflow in delta block bounds (filter_delta and sift_cf_delta_vert):
-- alternating 0 / INT64_MIN, alternating '2000-01-01' / '-infinity'::timestamp, and 3-cycle [-6148914691236517205, 0, 6148914691236517205].
CREATE EXTENSION pg_sift;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE items (
	id int NOT NULL,
	k int8 NOT NULL,
	v int8 NOT NULL,
	ts timestamp NOT NULL
) WITH (autovacuum_enabled = off);

CREATE INDEX items_idx ON items USING sift_col (id, k, v, ts) WITH (key_order = 'id');

INSERT INTO items
SELECT i,
	   CASE WHEN i % 2 = 0 THEN 0::int8 ELSE '-9223372036854775808'::int8 END,
	   CASE i % 3
			WHEN 0 THEN -6148914691236517205::int8
			WHEN 1 THEN 0::int8
			ELSE 6148914691236517205::int8
	   END,
	   CASE WHEN i % 2 = 0 THEN TIMESTAMP '2000-01-01' ELSE '-infinity'::timestamp END
FROM generate_series(0, 4095) i;

VACUUM (ANALYZE) items;

CREATE FUNCTION check_parity(tag text, cond text) RETURNS TABLE(label text, same bool) LANGUAGE plpgsql AS $$
DECLARE
	idx_res text;
	agg_res text;
	seq_res text;
	q text := 'SELECT count(*), coalesce(sum(id), 0) FROM items WHERE ' || cond;
BEGIN
	SET LOCAL enable_seqscan = off;
	SET LOCAL enable_indexscan = off;
	SET LOCAL enable_bitmapscan = on;
	SET LOCAL sift.enable_agg = off;
	EXECUTE q INTO idx_res;

	SET LOCAL sift.enable_agg = on;
	EXECUTE q INTO agg_res;

	SET LOCAL enable_seqscan = on;
	SET LOCAL enable_indexscan = off;
	SET LOCAL enable_bitmapscan = off;
	SET LOCAL sift.enable_agg = off;
	EXECUTE q INTO seq_res;

	RETURN QUERY SELECT tag || '_scan', idx_res IS NOT DISTINCT FROM seq_res;
	RETURN QUERY SELECT tag || '_agg', agg_res IS NOT DISTINCT FROM seq_res;
END $$;

SELECT label, same FROM (
	SELECT * FROM check_parity('k_eq_0', 'k = 0')
	UNION ALL SELECT * FROM check_parity('k_eq_min', 'k = ''-9223372036854775808''::int8')
	UNION ALL SELECT * FROM check_parity('k_lt_0', 'k < 0')
	UNION ALL SELECT * FROM check_parity('k_gt_min', 'k > ''-9223372036854775808''::int8')
	UNION ALL SELECT * FROM check_parity('k_gt_0', 'k > 0')
	UNION ALL SELECT * FROM check_parity('k_in_both', 'k IN (''-9223372036854775808''::int8, 0)')
	UNION ALL SELECT * FROM check_parity('k_in_many', 'k IN (''-9223372036854775808''::int8, 1, 2, 3, 4, 5, 6, 7, 8, 9)')
	UNION ALL SELECT * FROM check_parity('ts_eq_2000', 'ts = TIMESTAMP ''2000-01-01''')
	UNION ALL SELECT * FROM check_parity('ts_eq_neginf', 'ts = ''-infinity''::timestamp')
	UNION ALL SELECT * FROM check_parity('ts_lt_2000', 'ts < TIMESTAMP ''2000-01-01''')
	UNION ALL SELECT * FROM check_parity('ts_gt_neginf', 'ts > ''-infinity''::timestamp')
	UNION ALL SELECT * FROM check_parity('ts_in', 'ts IN (''-infinity''::timestamp, TIMESTAMP ''2020-01-01'')')
	UNION ALL SELECT * FROM check_parity('v_eq_neg', 'v = -6148914691236517205')
	UNION ALL SELECT * FROM check_parity('v_eq_0', 'v = 0')
	UNION ALL SELECT * FROM check_parity('v_eq_pos', 'v = 6148914691236517205')
	UNION ALL SELECT * FROM check_parity('v_lt_0', 'v < 0')
	UNION ALL SELECT * FROM check_parity('v_gt_0', 'v > 0')
	UNION ALL SELECT * FROM check_parity('v_lt_pos', 'v < 6148914691236517205')
	UNION ALL SELECT * FROM check_parity('v_gt_neg', 'v > -6148914691236517205')
	UNION ALL SELECT * FROM check_parity('v_in_ext', 'v IN (-6148914691236517205, 6148914691236517205)')
	UNION ALL SELECT * FROM check_parity('v_in_many', 'v IN (-6148914691236517205, 1, 2, 3, 4, 5, 6, 7, 8, 9)')
) s ORDER BY label;

DROP FUNCTION check_parity(text, text);
DROP TABLE items;
DROP EXTENSION pg_sift;
