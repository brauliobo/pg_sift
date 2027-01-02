-- Updating a shredded JSONB array group followed by updating a scalar sibling
-- path on the same JSONB column must keep the array group replacement intact
-- in the column-delta overlay (and across maintain/compaction), and updating
-- a second scalar sibling before or after an array change must preserve the
-- latest value of every leaf.
-- Every check prints t.
-- requires: build col
SET client_min_messages = warning;
DO $$ BEGIN
	IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN
		PERFORM set_config('sift.test_create_format1', 'off', false);
	END IF;
END $$;
SET max_parallel_maintenance_workers = 0;

CREATE TABLE orders (
	id int PRIMARY KEY,
	tenant_id int NOT NULL,
	dt date NOT NULL,
	doc jsonb NOT NULL
) WITH (fillfactor = 80, autovacuum_enabled = false);

INSERT INTO orders
SELECT g, 10, DATE '2025-03-01',
	jsonb_build_object(
		'k', 'dk_' || (g % 4),
		'k2', 's_' || (g % 3),
		'items', jsonb_build_array(
			jsonb_build_object('k1', 'it_' || (g % 5), 'tag', CASE WHEN g % 2 = 0 THEN 'p' ELSE 'n' END, 'val', (1 + (g % 10))::float8),
			jsonb_build_object('k1', 'it_' || ((g + 2) % 5), 'tag', CASE WHEN g % 3 = 0 THEN 'p' ELSE 'n' END, 'val', (1 + ((g + 3) % 10))::float8)
		)
	)
FROM generate_series(1, 200) g;

CREATE INDEX orders_col ON orders USING sift_col (id, tenant_id, dt, doc)
	WITH (key_order = 'tenant_id, dt', paths = 'doc.k astext, doc.k2 astext, doc.items[]{k1 astext, tag astext, val float8}');
CREATE INDEX orders_preagg ON orders USING sift_preagg (tenant_id, dt)
	WITH (base = orders_col, unnest = 'doc.items', dims = 'k1, tag', measures = 'avg(val)', granularity = granule);
ANALYZE orders;

CREATE FUNCTION answer(q text, agg boolean) RETURNS text LANGUAGE plpgsql AS $$
DECLARE r text;
BEGIN
	PERFORM set_config('sift.enable_agg', CASE WHEN agg THEN 'on' ELSE 'off' END, true);
	PERFORM set_config('sift.enable_scan', CASE WHEN agg THEN 'on' ELSE 'off' END, true);
	PERFORM set_config('sift.enable_col_scan', CASE WHEN agg THEN 'on' ELSE 'off' END, true);
	PERFORM set_config('max_parallel_workers_per_gather', '0', true);
	EXECUTE format('SELECT md5(string_agg(r::text, E''\n'' ORDER BY r::text)) FROM (%s) r', q) INTO r;
	RETURN r;
END $$;

CREATE FUNCTION check_step(label text) RETURNS TABLE (step text, items_ok boolean, scalar_ok boolean) LANGUAGE plpgsql AS $$
DECLARE
	q_items text := 'SELECT item->>''k1'' AS ik, item->>''tag'' AS tg, count(*)::bigint AS n, round(avg((item->>''val'')::float8)::numeric, 6) AS avg_v FROM orders, LATERAL jsonb_array_elements(doc->''items'') AS item WHERE tenant_id = 10 AND dt = DATE ''2025-03-01'' GROUP BY 1, 2';
	q_scalar text := 'SELECT doc->>''k'' AS dk, doc->>''k2'' AS dk2, count(*)::bigint AS n FROM orders WHERE tenant_id = 10 AND dt = DATE ''2025-03-01'' GROUP BY 1, 2';
BEGIN
	step := label;
	items_ok := answer(q_items, true) = answer(q_items, false);
	scalar_ok := answer(q_scalar, true) = answer(q_scalar, false);
	RETURN NEXT;
END $$;

SELECT * FROM check_step('initial');

-- Scenario A: array update followed by first-leaf scalar sibling update on the same rows.
UPDATE orders SET doc = jsonb_set(doc, '{items,0,val}', to_jsonb(888.0::float8)) WHERE id IN (1, 2, 3);
SELECT * FROM check_step('after_items_update');
UPDATE orders SET doc = jsonb_set(doc, '{k}', to_jsonb('dk_9'::text)) WHERE id IN (1, 2, 3);
SELECT * FROM check_step('after_first_scalar_sibling_update');

-- Scenario B: second-leaf scalar update before and after an array update on the same rows.
UPDATE orders SET doc = jsonb_set(doc, '{k2}', to_jsonb('s_a'::text)) WHERE id IN (4, 5, 6);
UPDATE orders SET doc = jsonb_set(jsonb_set(doc, '{k2}', to_jsonb('s_b'::text)), '{items,0,val}', to_jsonb(777.0::float8)) WHERE id IN (4, 5, 6);
SELECT * FROM check_step('after_group_replace_over_second_scalar');
UPDATE orders SET doc = jsonb_set(doc, '{k2}', to_jsonb('s_c'::text)) WHERE id IN (4, 5, 6);
SELECT * FROM check_step('after_second_scalar_over_group_replace');

-- Scenario C: same-transaction updates with savepoint rollback.
BEGIN;
UPDATE orders SET doc = jsonb_set(doc, '{items,0,val}', to_jsonb(666.0::float8)) WHERE id IN (7, 8);
SAVEPOINT sp1;
UPDATE orders SET doc = jsonb_set(doc, '{k}', to_jsonb('dk_sp'::text)) WHERE id IN (7, 8);
SELECT * FROM check_step('in_tx_before_rollback_to_sp');
ROLLBACK TO SAVEPOINT sp1;
SELECT * FROM check_step('in_tx_after_rollback_to_sp');
UPDATE orders SET doc = jsonb_set(doc, '{k}', to_jsonb('dk_tx'::text)) WHERE id IN (7, 8);
COMMIT;
SELECT * FROM check_step('after_tx_commit');

-- Scenario D: maintain/compaction and sift.check must preserve all updated leaves.
SELECT sift.maintain('orders_col') IS NOT NULL AS col_maintained;
SELECT sift.maintain('orders_preagg') IS NOT NULL AS preagg_maintained;
SELECT * FROM check_step('after_maintain');
SELECT count(*) = 0 AS col_check_clean FROM sift.check('orders_col', true);
SELECT count(*) = 0 AS preagg_check_clean FROM sift.check('orders_preagg', true);

DROP TABLE orders;
DROP FUNCTION answer(text, boolean), check_step(text);
