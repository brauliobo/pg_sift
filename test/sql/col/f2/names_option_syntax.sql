-- The options of a sift_col index follow a column renamed by their syntax (src/col/names_text.c): a name in double quotes ("MixedCase", "my col"), the heads of buckets and
-- skip_index, and not the key of a path (doc.amount stays when the column amount is renamed), a codec or a keyword. A schema renamed is followed by the connect and scope
-- options that qualify a table with it.
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;

CREATE FUNCTION nq_opts(idx regclass) RETURNS SETOF text LANGUAGE sql STABLE AS $$ SELECT o FROM pg_class c, unnest(c.reloptions) o WHERE c.oid = idx ORDER BY 1 $$;

CREATE TABLE nq_events (id int, "MixedCase" int, "my col" int, amount int, zstd int, doc jsonb);
INSERT INTO nq_events SELECT i, i % 5, i % 7, i, i % 3, jsonb_build_object('amount', i, 'items', jsonb_build_array(jsonb_build_object('price', i % 50)))
FROM generate_series(1, 2000) i;
CREATE INDEX nq_col ON nq_events USING sift_col (id, "MixedCase", "my col", amount, zstd, doc)
	WITH (key_cut = '"MixedCase", "my col"', skip_index = 'amount: bloom', compression = 'auto; amount=zstd; zstd=lz4', preagg = 'cube("MixedCase": amount)',
		  sketches = 'kll(amount); hll(id)', buckets = 'doc.items[].price: [10, 30]');
SELECT nq_opts('nq_col');
ALTER TABLE nq_events RENAME COLUMN amount TO total;
ALTER TABLE nq_events RENAME COLUMN "MixedCase" TO "OtherCase";
ALTER TABLE nq_events RENAME COLUMN "my col" TO "your col";
ALTER TABLE nq_events RENAME COLUMN zstd TO codec;
ALTER TABLE nq_events RENAME COLUMN doc TO body;
SELECT nq_opts('nq_col');
SELECT sift.col_verify('nq_col');
SELECT "OtherCase", count(*), sum(total) FROM nq_events WHERE "your col" = 3 GROUP BY 1 ORDER BY 1;
-- names in double quotes are read back by sketches, compression and the head of a bucket leaf ("Body".items[].price)
ALTER TABLE nq_events RENAME COLUMN total TO "Total";
ALTER TABLE nq_events RENAME COLUMN body TO "Body";
SELECT nq_opts('nq_col');
INSERT INTO nq_events SELECT i, i % 5, i % 7, i, i % 3, jsonb_build_object('items', jsonb_build_array(jsonb_build_object('price', i % 50))) FROM generate_series(2001, 2100) i;
SELECT sift.col_verify('nq_col');
SELECT count(*), sum("Total") FROM nq_events WHERE "your col" = 3;

-- a word of the syntax is a column where the syntax puts a column, and a column renamed to a word is written in double quotes
SELECT o, v, f || ' -> ' || t AS rename, sift._names_option(o, v, f, t) AS written FROM (VALUES
	('key_order', 'a desc nulls first, nulls', 'nulls', 'n2'), ('key_order', 'a nulls last', 'last', 'l2'), ('key_order', 'auto: first, b', 'first', 'f2'),
	('skip_index', 'auto: bloom', 'bloom', 'b2'), ('skip_index', 'auto: bloom', 'auto', 'a2'), ('paths', 'auto: doc.k int4', 'auto', 'a2'),
	('compression', 'auto=zstd', 'auto', 'a2'), ('compression', 'auto; a=zstd:9', 'auto', 'a2'), ('compression', 'a:zstd', 'a', 'a2'), ('compression', 'zstd:9', 'zstd', 'z2'),
	('sketches', 'kll(auto)', 'auto', 'a2'), ('sketches', 'kll(kll(k=200)); hll(hll)', 'kll', 'k2'), ('sketches', 'kll(kll(k=200)); hll(hll)', 'hll', 'h2'),
	('preagg', 'cube(auto: none)', 'auto', 'a2'), ('preagg', 'cube(auto: none)', 'none', 'n2'), ('preagg', 'auto', 'auto', 'a2'),
	('order_layout', 'compact', 'compact', 'c2'), ('order_layout', 'whole: a, compact', 'compact', 'c2'), ('order_layout', 'compact: whole', 'whole', 'w2'),
	('key_cut', 'a, b', 'a', 'compact'), ('key_order', 'a, b', 'a', 'first'), ('sketches', 'kll(a)', 'a', 'kll'), ('sketches', 'kll(a)', 'a', 'MixedCase')
) v(o, v, f, t) ORDER BY o, v, rename;

-- ALTER SCHEMA .. RENAME TO: the parent of connect and the pairs of scope are named with the schema
CREATE SCHEMA nq_dims;
CREATE TABLE nq_dims.dim (id int PRIMARY KEY, grp int NOT NULL);
INSERT INTO nq_dims.dim SELECT i, i % 7 FROM generate_series(1, 300) i;
CREATE INDEX nq_dim_col ON nq_dims.dim USING sift_col (id, grp);
CREATE TABLE nq_dims.pairs (member_id int NOT NULL, tenant_id int NOT NULL, PRIMARY KEY (member_id, tenant_id));
INSERT INTO nq_dims.pairs SELECT i, 1 + i % 5 FROM generate_series(1, 300) i;
CREATE INDEX nq_pairs_journal ON nq_dims.pairs USING sift_col (member_id, tenant_id) WITH (track_changes = 'ctid');
CREATE TABLE nq_fact (id int PRIMARY KEY, dim_id int NOT NULL, amount int NOT NULL);
INSERT INTO nq_fact SELECT i, 1 + i % 300, i FROM generate_series(1, 3000) i;
CREATE INDEX nq_fact_conn ON nq_fact USING sift_col (id, dim_id, amount) WITH (connect = 'dim_id -> nq_dims.dim(id)');
CREATE INDEX nq_fact_scope ON nq_fact USING sift_col (id, dim_id, amount)
	WITH (scope = 'tenant_id: dim_id -> nq_dims.pairs(member_id, tenant_id) using pairs_pkey cols(amount)');
SELECT o FROM (SELECT nq_opts('nq_fact_conn') UNION ALL SELECT nq_opts('nq_fact_scope')) u(o) ORDER BY 1;
ALTER SCHEMA nq_dims RENAME TO nq_dims2;
SELECT o FROM (SELECT nq_opts('nq_fact_conn') UNION ALL SELECT nq_opts('nq_fact_scope')) u(o) ORDER BY 1;
SELECT sift.col_verify('nq_fact_conn'), sift.col_verify('nq_fact_scope');

DROP TABLE nq_events, nq_fact;
DROP SCHEMA nq_dims2 CASCADE;
DROP FUNCTION nq_opts(regclass);
