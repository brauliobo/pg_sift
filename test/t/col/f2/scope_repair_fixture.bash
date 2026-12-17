# Shared generic fixture for RC13 P0 scope repair-plan TAP tests:
# 64 logical partitions, 512 granules (>= 256), 4 dims + bucketed map measures,
# 12 months, direct 1-hop + indirect 2-hop scopes on the same base index,
# and 1 high-coverage scope (~65% of granules).

scope_repair_setup() {
	local node=$1
	sql "$node" >/dev/null 2>&1 <<'SQL' || bail "scope_repair_setup failed"
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_limits = 'f2_granule_rows=64';

CREATE TABLE facts (
	id int NOT NULL,
	member_id int NOT NULL,
	event_date date NOT NULL,
	d1 text NOT NULL,
	d2 text NOT NULL,
	d3 int NOT NULL,
	d4 int NOT NULL,
	score int NOT NULL,
	attrs jsonb NOT NULL
) WITH (autovacuum_enabled = false);

CREATE INDEX facts_base ON facts USING sift_col (id, member_id, event_date, d1, d2, d3, d4, score, attrs)
	WITH (key_order = 'member_id, event_date', paths = 'attrs.* float8',
	      preagg = 'off', track_changes = 'ctid');

-- 64 logical partitions: 8 members per partition (member_id 1..512).
SELECT sift._test_f2_split_many('facts_base', 1, NULL, 63, 8);

-- 512 members * 64 rows = 32,768 rows -> 512 granules (8 granules/partition), spanning 12 months.
INSERT INTO facts
SELECT
	(m - 1) * 64 + r AS id,
	m AS member_id,
	DATE '2025-01-01' + ((r - 1) % 12) * 28 AS event_date,
	'a' || ((r - 1) % 4) AS d1,
	'b' || (((r - 1) / 4) % 5) AS d2,
	((r - 1) / 2) % 6 AS d3,
	((r - 1) / 8) % 3 AS d4,
	((r - 1) % 5) + 1 AS score,
	jsonb_build_object('k1', ((r - 1) % 10) + 1, 'k2', (((r - 1) * 3) % 10) + 1) AS attrs
FROM generate_series(1, 512) m,
     generate_series(1, 64) r;

SELECT bool_or(sift._test_f2_slab_flush('facts_base', part_id, key_lo))
FROM sift._test_f2_partitions('facts_base') WHERE has_slab;

SELECT bool_and(c.done)
FROM sift._test_f2_partitions('facts_base') part
CROSS JOIN LATERAL (
	SELECT array_agg(p.part_gen ORDER BY p.part_gen)::bigint[] AS ids
	FROM sift._test_f2_parts('facts_base', part.part_id, part.key_lo) p
) g
CROSS JOIN LATERAL sift._test_f2_compact('facts_base', part.part_id, part.key_lo, g.ids) c;

-- Direct 1-hop pairs: scope_id=1 covers 336/512 members (42/64 partitions = 65.6% of granules).
CREATE TABLE direct_pairs (
	member_id int NOT NULL,
	scope_id int NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO direct_pairs SELECT m, 1 FROM generate_series(1, 336) m;
INSERT INTO direct_pairs SELECT m, 2 + ((m - 1) % 15) FROM generate_series(1, 512) m;
CREATE UNIQUE INDEX direct_pairs_pk ON direct_pairs (scope_id, member_id);
CREATE INDEX direct_pairs_by_mem ON direct_pairs (member_id, scope_id);

-- Indirect 2-hop pairs on the same base table: mid_links + upper_links.
CREATE TABLE mid_links (
	mid_id int NOT NULL,
	member_id int NOT NULL,
	PRIMARY KEY (mid_id, member_id)
) WITH (autovacuum_enabled = false);
INSERT INTO mid_links SELECT 1 + ((m - 1) / 8), m FROM generate_series(1, 512) m;
CREATE INDEX mid_links_by_mem ON mid_links (member_id, mid_id);

CREATE TABLE upper_links (
	id int PRIMARY KEY,
	upper_scope_id int NOT NULL,
	member_id int,
	mid_id int
) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX upper_links_direct ON upper_links (member_id, upper_scope_id);
CREATE UNIQUE INDEX upper_links_mid ON upper_links (mid_id, upper_scope_id);
-- upper_scope_id=1 covers mid_id 1..42 (336 members, 65.6% of granules) via 2-hop.
INSERT INTO upper_links SELECT mid, 1, NULL, mid FROM generate_series(1, 42) mid;
INSERT INTO upper_links SELECT 100 + mid, 2 + (mid % 7), NULL, mid FROM generate_series(1, 64) mid;
INSERT INTO upper_links SELECT 1000 + m, 2 + (m % 7), m, NULL FROM generate_series(1, 16) m;

CREATE VIEW indirect_pairs AS
	SELECT u.member_id, u.upper_scope_id
	FROM upper_links u WHERE u.member_id IS NOT NULL
	UNION
	SELECT ml.member_id, u.upper_scope_id
	FROM upper_links u JOIN mid_links ml ON ml.mid_id = u.mid_id;

VACUUM (FREEZE, ANALYZE) direct_pairs, mid_links, upper_links;
ANALYZE facts;

CREATE INDEX facts_scope_direct ON facts USING sift_scope (member_id, event_date)
	WITH (base = 'facts_base',
	      pairs = 'direct_pairs(member_id, scope_id) using direct_pairs_pk',
	      dims = 'd1, d2, d3, d4',
	      measures = 'score, attrs.*: [3, 7]',
	      refresh = 'manual');

CREATE INDEX facts_scope_indirect ON facts USING sift_scope (member_id, event_date)
	WITH (base = 'facts_base',
	      pairs = 'upper_links(member_id, upper_scope_id) using upper_links_direct | upper_links(mid_id, upper_scope_id) using upper_links_mid via mid_links(mid_id, member_id) using mid_links_pkey',
	      dims = 'd1, d2, d3, d4',
	      measures = 'score, attrs.*: [3, 7]',
	      refresh = 'manual');
SQL
}

scope_repair_verify_direct() {
	local node=$1 scope_id=$2
	sql "$node" <<SQL
SET sift.agg_force = on;
CREATE TEMP TABLE s_dim AS
	SELECT f.d1, f.d2, count(*) AS cnt, sum(f.score) AS total,
	       count(*) FILTER (WHERE (f.attrs->>'k1')::float8 >= 7) AS hi_k1
	FROM facts f JOIN direct_pairs p USING (member_id)
	WHERE p.scope_id = ${scope_id}
	GROUP BY f.d1, f.d2;
CREATE TEMP TABLE s_mo AS
	SELECT date_trunc('month', f.event_date) AS mo, count(*) AS cnt, sum(f.score) AS total,
	       sum((f.attrs->>'k2')::float8) AS sum_k2
	FROM facts f JOIN direct_pairs p USING (member_id)
	WHERE p.scope_id = ${scope_id}
	GROUP BY 1;
SET sift.enable_agg = off;
SET sift.enable_scan = off;
CREATE TEMP TABLE h_dim AS
	SELECT f.d1, f.d2, count(*) AS cnt, sum(f.score) AS total,
	       count(*) FILTER (WHERE (f.attrs->>'k1')::float8 >= 7) AS hi_k1
	FROM facts f JOIN direct_pairs p USING (member_id)
	WHERE p.scope_id = ${scope_id}
	GROUP BY f.d1, f.d2;
CREATE TEMP TABLE h_mo AS
	SELECT date_trunc('month', f.event_date) AS mo, count(*) AS cnt, sum(f.score) AS total,
	       sum((f.attrs->>'k2')::float8) AS sum_k2
	FROM facts f JOIN direct_pairs p USING (member_id)
	WHERE p.scope_id = ${scope_id}
	GROUP BY 1;
RESET sift.enable_agg;
RESET sift.enable_scan;
SELECT format('parity|%s|%s|%s',
	NOT EXISTS (TABLE s_dim EXCEPT ALL TABLE h_dim) AND NOT EXISTS (TABLE h_dim EXCEPT ALL TABLE s_dim),
	NOT EXISTS (TABLE s_mo EXCEPT ALL TABLE h_mo) AND NOT EXISTS (TABLE h_mo EXCEPT ALL TABLE s_mo),
	(SELECT count(*) FROM sift.check('facts_scope_direct')));
SQL
}

scope_repair_verify_indirect() {
	local node=$1 upper_id=$2
	sql "$node" <<SQL
SET sift.agg_force = on;
CREATE TEMP TABLE s_ind AS
	SELECT f.d1, f.d3, count(*) AS cnt, sum(f.score) AS total,
	       count(*) FILTER (WHERE (f.attrs->>'k1')::float8 >= 7) AS hi_k1
	FROM facts f JOIN indirect_pairs p USING (member_id)
	WHERE p.upper_scope_id = ${upper_id}
	GROUP BY f.d1, f.d3;
SET sift.enable_agg = off;
SET sift.enable_scan = off;
CREATE TEMP TABLE h_ind AS
	SELECT f.d1, f.d3, count(*) AS cnt, sum(f.score) AS total,
	       count(*) FILTER (WHERE (f.attrs->>'k1')::float8 >= 7) AS hi_k1
	FROM facts f JOIN indirect_pairs p USING (member_id)
	WHERE p.upper_scope_id = ${upper_id}
	GROUP BY f.d1, f.d3;
RESET sift.enable_agg;
RESET sift.enable_scan;
SELECT format('parity|%s|%s',
	NOT EXISTS (TABLE s_ind EXCEPT ALL TABLE h_ind) AND NOT EXISTS (TABLE h_ind EXCEPT ALL TABLE s_ind),
	(SELECT count(*) FROM sift.check('facts_scope_indirect')));
SQL
}
