\set ECHO none
-- Shared by the agg/e2e_* tests (\ir test/common/sql/agg/e2e_suite_base.sql): the compact synthetic schema of the end-to-end OLAP suite and its checks.
-- facts (2000 rows, a sift_col index with a scope and a BM25 index), facts_part (64 range partitions of 20 rows with a sift_col index each), the dimensions,
-- bridge_links and events (sift_col) and wide_hits (a 64-column sift_table), all in the schema e2e_agg (a test ends with DROP SCHEMA e2e_agg CASCADE). Default cost mode
-- (sift.agg_force = off): every check runs the planner's own choice.
-- parity(q, force): 'same' when the rows of q with sift.enable_agg on (sift.agg_force on with force, off without: the Sift paths the cost model leaves out at this
-- size run only forced) and off agree as multisets (EXCEPT ALL both ways), else the count of rows that differ. Both settings return to the caller's after the call.
-- search_parity(q): the same with sift.enable_scan, sift.enable_agg, enable_bitmapscan and enable_indexscan all on (the BM25 and hybrid nodes) and all off (the search
-- operator on a sequential scan of the heap: no index of facts answers the reference).
-- spills(q): the forced Sift node of q spills under the session's work_mem (EXPLAIN ANALYZE).
-- nrows(q): the number of rows of q (a parity of no rows proves nothing). pushed(q): the plan of q with sift.enable_agg on has a Sift aggregate, hybrid or BM25 node.
-- why(q): the sorted distinct refusal slugs of sift.explain_why.
CREATE EXTENSION pg_sift_helpers;
CREATE SCHEMA e2e_agg;
SET search_path = e2e_agg, public;
SET client_min_messages = warning;
SET sift.async_maintenance = off;
SET sift.agg_force = off;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET extra_float_digits = 0;

CREATE TABLE dim_regions (id int PRIMARY KEY, country_code text NOT NULL, continent text NOT NULL);
INSERT INTO dim_regions SELECT i, 'C' || i, (ARRAY['north', 'south', 'east', 'west'])[i % 4 + 1] FROM generate_series(1, 8) i;
CREATE TABLE dim_tiers (id int PRIMARY KEY, segment text NOT NULL, multiplier numeric(4,2) NOT NULL);
INSERT INTO dim_tiers SELECT i, (ARRAY['lo', 'ok', 'hi', 'ok'])[i], 1 + i / 4.0 FROM generate_series(1, 4) i;
CREATE TABLE dim_categories (id int PRIMARY KEY, name text NOT NULL, brand text NOT NULL);
INSERT INTO dim_categories SELECT i, 'cat' || i, 'brand' || i % 5 FROM generate_series(1, 20) i;
CREATE TABLE dim_accounts (id int PRIMARY KEY, tier_id int NOT NULL, region_id int NOT NULL, status text NOT NULL);
INSERT INTO dim_accounts SELECT i, i % 4 + 1, i % 8 + 1, CASE WHEN i % 7 = 0 THEN 'closed' ELSE 'open' END FROM generate_series(1, 104) i;
CREATE INDEX dim_accounts_col ON dim_accounts USING sift_col (id, tier_id, region_id, status);
CREATE TABLE scope_pairs (scope_key int NOT NULL, member_id int NOT NULL, PRIMARY KEY (member_id, scope_key));
INSERT INTO scope_pairs SELECT i % 10, i FROM generate_series(1, 100) i;
INSERT INTO scope_pairs SELECT 10, i FROM generate_series(3, 100, 9) i;

CREATE TABLE facts (id int PRIMARY KEY, entity_id int NOT NULL, prod_id int NOT NULL, category_id int NOT NULL, region_id int NOT NULL,
	occurred_at timestamp NOT NULL, settled_at timestamp, amount numeric(12,2) NOT NULL, discount numeric(4,2) NOT NULL, tax numeric(6,2) NOT NULL,
	qty int NOT NULL, score float8, latency_ms int NOT NULL, is_valid bool NOT NULL, is_refund bool NOT NULL, channel text NOT NULL, status smallint NOT NULL,
	tier text NOT NULL, country text NOT NULL, city text, code text NOT NULL, body text NOT NULL, attrs jsonb NOT NULL);
INSERT INTO facts SELECT i, i % 100 + 1, i % 40 + 1, i % 20 + 1, i % 8 + 1,
	timestamp '2024-01-01' + (i * 7919 % 2000) * interval '293 minutes', CASE WHEN i % 9 <> 0 THEN timestamp '2024-01-02' + i * interval '293 minutes' END,
	(i * 37 % 1000) / 4.0, (i % 10) / 100.0, (i * 13 % 500) / 10.0, i % 9 + 1, CASE WHEN i % 23 <> 0 THEN (i * 31 % 997) / 10.0 END, i * 17 % 400,
	i % 13 <> 0, i % 17 = 0, (ARRAY['web', 'store', 'phone'])[i % 3 + 1], (i % 5)::smallint, (ARRAY['lo', 'ok', 'hi'])[(i / 3) % 3 + 1],
	'C' || (i % 8 + 1), CASE WHEN i % 11 <> 0 THEN 'city' || i % 30 END, 'pre' || lpad((i % 50)::text, 3, '0'),
	concat_ws(' ', CASE WHEN i % 4 = 0 THEN 'alpha' END, CASE WHEN i % 7 = 0 THEN 'beta' END, 'word' || i % 19),
	jsonb_build_object('seg', 's' || i % 6, 'n', i % 50, 'flag', i % 4 = 0)
		|| CASE WHEN i % 10 = 0 THEN jsonb_build_object('items', jsonb_build_array(jsonb_build_object('type', 't' || i % 3, 'v', i % 7))) ELSE '{}' END
FROM generate_series(1, 2000) i;
CREATE INDEX facts_btree ON facts (entity_id, occurred_at);
CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, prod_id, category_id, region_id, occurred_at, settled_at, amount, discount, tax, qty, score,
	latency_ms, is_valid, is_refund, channel, status, tier, country, city, code, attrs)
	WITH (key_order = 'occurred_at', scope = 'pairs: entity_id -> scope_pairs(member_id, scope_key)');
CREATE INDEX facts_bm ON facts USING sift (body);

CREATE TABLE facts_part (LIKE facts) PARTITION BY RANGE (id);
DO $$ BEGIN FOR p IN 0..63 LOOP
	EXECUTE format('CREATE TABLE facts_part_%s PARTITION OF facts_part FOR VALUES FROM (%s) TO (%s)', p, p * 20 + 1, p * 20 + 21);
END LOOP; END $$;
INSERT INTO facts_part SELECT * FROM facts WHERE id <= 1280;
CREATE INDEX facts_part_col ON facts_part USING sift_col (id, entity_id, prod_id, category_id, region_id, occurred_at, amount, qty, score, channel, status, attrs);

CREATE TABLE bridge_links (id int PRIMARY KEY, entity_id int NOT NULL, target_id int NOT NULL);
INSERT INTO bridge_links SELECT i, i % 100 + 1, (i * 37 + i / 7) % 100 + 1 FROM generate_series(1, 500) i;
CREATE INDEX bridge_links_col ON bridge_links USING sift_col (id, entity_id, target_id);
CREATE TABLE facts_tbl (LIKE facts) USING sift_table;
INSERT INTO facts_tbl SELECT * FROM facts;
CREATE TABLE dim_periods (id int PRIMARY KEY, prod_id int NOT NULL, valid_from timestamp NOT NULL, valid_to timestamp NOT NULL, rate numeric(4,2) NOT NULL);
INSERT INTO dim_periods SELECT i, i % 40 + 1, timestamp '2024-01-01' + (i / 40) * interval '61 days', timestamp '2024-01-01' + (i / 40 + 1) * interval '61 days', 1 + i % 7 / 10.0
FROM generate_series(239, 0, -1) i;
CREATE TABLE quotes (prod_id int NOT NULL, occurred_at timestamp NOT NULL, unit_val numeric(6,2) NOT NULL, active bool NOT NULL, PRIMARY KEY (prod_id, occurred_at));
INSERT INTO quotes SELECT i % 40 + 1, timestamp '2023-12-20' + i * interval '1 day 3 hours', 1 + i % 13 / 4.0, i % 5 <> 0 FROM generate_series(0, 399) i;
CREATE TABLE tag_mappings (dim_id int NOT NULL, code text, norm_label text NOT NULL);
INSERT INTO tag_mappings SELECT i % 8 + 1, CASE WHEN i % 9 = 0 THEN NULL WHEN i % 2 = 0 THEN 'city' || i % 30 ELSE 't' || i % 3 END, 'label' || i % 4 FROM generate_series(0, 59) i;
CREATE TABLE events (id int PRIMARY KEY, entity_id int NOT NULL, batch_id int NOT NULL, occurred_at timestamp NOT NULL, kind text NOT NULL, score float8,
	latency_ms int NOT NULL, weight numeric(8,3) NOT NULL, tag text, tenant_uuid uuid NOT NULL, user_uuid uuid NOT NULL, attrs jsonb NOT NULL);
INSERT INTO events SELECT i, i % 100 + 1, i / 50, timestamp '2024-01-01' + i * interval '17 minutes', CASE WHEN i % 41 = 0 THEN 'bad' ELSE 'k' || i % 4 END,
	CASE WHEN i % 13 <> 0 THEN (i * 7 % 1000) / 8.0 END, i * 29 % 500, (i * 11 % 997) / 7.0, CASE WHEN i % 6 <> 0 THEN 'tag' || i % 9 END, md5('t' || i % 5)::uuid, md5('u' || i % 70)::uuid,
	jsonb_build_object('seg', 's' || i % 3, 'n', CASE WHEN i % 41 = 0 THEN to_jsonb('not a number'::text) ELSE to_jsonb(i % 11) END)
FROM generate_series(1, 1500) i;
CREATE INDEX events_col ON events USING sift_col (id, entity_id, batch_id, occurred_at, kind, score, latency_ms, weight, tag, tenant_uuid, user_uuid, attrs);
DO $$ BEGIN
	EXECUTE (SELECT format('CREATE TABLE wide_hits (id int NOT NULL, %s) USING sift_table', string_agg(format('c%s int NOT NULL', c), ', ' ORDER BY c)) FROM generate_series(1, 63) c);
	EXECUTE (SELECT format('INSERT INTO wide_hits SELECT i, %s FROM generate_series(1, 800) i', string_agg(format('(i * %s) %% 97', c), ', ' ORDER BY c))
		FROM generate_series(1, 63) c);
END $$;
VACUUM (FREEZE, ANALYZE) dim_regions, dim_tiers, dim_categories, dim_accounts, scope_pairs, facts, facts_part, bridge_links, facts_tbl, dim_periods, quotes,
	tag_mappings, events, wide_hits;

CREATE FUNCTION verdict(d bigint) RETURNS text LANGUAGE sql AS $$ SELECT CASE WHEN d = 0 THEN 'same' ELSE 'DIFF ' || d END $$;
CREATE FUNCTION parity(q text, force bool DEFAULT false) RETURNS text LANGUAGE plpgsql SET sift.agg_force = off SET sift.enable_agg FROM CURRENT AS $$
BEGIN
	RETURN verdict(sift_helpers.agg_check(q, force));
END $$;
CREATE FUNCTION search_parity(q text) RETURNS text LANGUAGE plpgsql SET sift.enable_scan FROM CURRENT SET sift.enable_agg FROM CURRENT
SET enable_bitmapscan FROM CURRENT SET enable_indexscan FROM CURRENT AS $$
DECLARE d bigint;
BEGIN
	PERFORM set_config(s, 'off', true) FROM unnest(ARRAY['sift.enable_scan', 'sift.enable_agg', 'enable_bitmapscan', 'enable_indexscan']) s;
	EXECUTE format('CREATE TEMP TABLE r_off ON COMMIT DROP AS %s', q);
	PERFORM set_config(s, 'on', true) FROM unnest(ARRAY['sift.enable_scan', 'sift.enable_agg', 'enable_bitmapscan', 'enable_indexscan']) s;
	EXECUTE format('CREATE TEMP TABLE r_on ON COMMIT DROP AS %s', q);
	d := sift_helpers.table_diff('r_on', 'r_off');
	DROP TABLE r_on, r_off;
	RETURN verdict(d);
END $$;
CREATE FUNCTION spills(q text) RETURNS bool LANGUAGE plpgsql SET sift.agg_force = on AS $$
BEGIN
	RETURN sift_helpers.plan_text(q, true) ~ '[1-9][0-9]* spills? \(';
END $$;
CREATE FUNCTION nrows(q text) RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE n bigint;
BEGIN
	EXECUTE format('SELECT count(*) FROM (%s) x', q) INTO n;
	RETURN n;
END $$;
CREATE FUNCTION pushed(q text) RETURNS bool LANGUAGE sql AS $$
	SELECT sift_helpers.plan_has_agg(q) OR sift_helpers.plan_text(q) ~ 'Custom Scan \(Sift (Hybrid (Scan|Aggregate)|BM25 (Search|Count))\)' $$;
CREATE FUNCTION why(q text) RETURNS text LANGUAGE sql AS $$
	SELECT coalesce(string_agg(DISTINCT slug, ',' ORDER BY slug), '-') FROM sift.explain_why(q) WHERE NOT used AND slug IS NOT NULL $$;
\set ECHO all
