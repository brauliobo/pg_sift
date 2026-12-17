# Shared generic fixture for RC13 Bottleneck B scope COW & EM regression tests:
# 64 logical partitions, >= 256 granules, 4 dims + bucketed map measures, 12 months.

scope_cow_extract() {
	local text=$1 pat=$2 key=$3
	awk -v pat="$pat" -v key="$key" '
		$0 ~ pat {
			for (i = 1; i <= NF; i++) {
				if (index($i, key "=") == 1) val = substr($i, length(key) + 2) + 0
			}
		}
		END { print val + 0 }
	' <<<"$text"
}

# Build a 64-partition derived sift_scope fixture on node $1 with table prefix $2.
# $3 = scale factor (1 or 4: multiplies members & keys & cold history).
scope_cow_build_fixture() {
	local node=$1 tag=$2 scale=${3:-1}
	local nparts=64
	local splits=$((nparts - 1))
	local mpp=$((4 * scale))
	local nmem=$((nparts * mpp))
	local nkeys=$((256 * scale))
	local rows=$((36864 * scale))

	sql "$node" 2>&1 <<SQL
SET sift.test_limits = 'f2_granule_rows=64';
CREATE TABLE pairs_${tag} (
	m int NOT NULL,
	k int NOT NULL,
	PRIMARY KEY (m, k)
) WITH (autovacuum_enabled = false);
-- Keep member ranges aligned with key ranges so localized edits stay in 1 key chunk & 1 EM range.
INSERT INTO pairs_${tag}
SELECT m, 1 + ((m - 1) * ${nkeys} / ${nmem})
FROM generate_series(1, ${nmem}) m;
VACUUM (FREEZE, ANALYZE) pairs_${tag};

CREATE TABLE facts_${tag} (
	id      int NOT NULL,
	m       int NOT NULL,
	day     date NOT NULL,
	d1      int NOT NULL,
	d2      int NOT NULL,
	d3      int NOT NULL,
	d4      int NOT NULL,
	val     int NOT NULL,
	metrics jsonb NOT NULL
) WITH (autovacuum_enabled = false);

CREATE INDEX facts_${tag}_base ON facts_${tag}
	USING sift_col (id, m, day, d1, d2, d3, d4, val, metrics)
	WITH (key_order = 'm, day', paths = 'metrics.* float8', preagg = 'basic', track_changes = 'ctid');

SELECT sift._test_f2_split_many('facts_${tag}_base', 1, NULL, ${splits}, ${mpp});

INSERT INTO facts_${tag}
SELECT i,
       1 + ((i - 1) % ${nmem}),
       (DATE '2025-01-01' + (((((i - 1) % ${nmem}) % 6) * 2 + (((i - 1) / ${nmem}) % 2)) * INTERVAL '1 month') + ((i % 27) * INTERVAL '1 day'))::date,
       i % 5,
       i % 3,
       i % 7,
       i % 4,
       (i % 25) + 1,
       jsonb_build_object('a', (i % 10)::float8, 'b', ((i * 3) % 10)::float8)
FROM generate_series(1, ${rows}) i;

SELECT bool_or(sift._test_f2_slab_flush('facts_${tag}_base', part_id, key_lo))
FROM sift._test_f2_partitions('facts_${tag}_base') WHERE has_slab;

SELECT bool_and(c.done)
FROM sift._test_f2_partitions('facts_${tag}_base') part
CROSS JOIN LATERAL (
	SELECT array_agg(p.part_gen ORDER BY p.part_gen)::bigint[] AS ids
	FROM sift._test_f2_parts('facts_${tag}_base', part.part_id, part.key_lo) p
) g
CROSS JOIN LATERAL sift._test_f2_compact('facts_${tag}_base', part.part_id, part.key_lo, g.ids) c;

ANALYZE facts_${tag};

CREATE INDEX facts_${tag}_scope ON facts_${tag}
	USING sift_scope (m, day)
	WITH (base = 'facts_${tag}_base',
	      pairs = 'pairs_${tag}(m, k) using pairs_${tag}_pkey',
	      dims = 'd1, d2, d3, d4',
	      measures = 'val, metrics.*: [3.0, 7.0]',
	      refresh = 'manual');
SQL
}

# Run bidirectional EXCEPT ALL parity (scope vs heap) + sift.check() = 0 on table prefix $2.
scope_cow_check_parity() {
	local node=$1 tag=$2 check_k=${3:-1} check_m=${4:-1}
	sql "$node" 2>&1 <<SQL
CREATE TEMP TABLE sc_s_${tag} AS
SELECT f.d1, count(*) AS cnt, sum(f.val) AS s
FROM facts_${tag} f
WHERE f.m IN (SELECT m FROM pairs_${tag} WHERE k = ${check_k})
GROUP BY f.d1;

CREATE TEMP TABLE sc_em_s_${tag} AS
SELECT f.d1, count(*) AS cnt, sum(f.val) AS s
FROM facts_${tag} f
WHERE f.m = ${check_m} AND f.day >= DATE '2025-01-01' AND f.day < DATE '2026-01-01'
GROUP BY f.d1;

SET LOCAL sift.enable_agg = off;
SET LOCAL sift.enable_scan = off;
SET LOCAL sift.enable_col_scan = off;

CREATE TEMP TABLE sc_h_${tag} AS
SELECT f.d1, count(*) AS cnt, sum(f.val) AS s
FROM facts_${tag} f
WHERE f.m IN (SELECT m FROM pairs_${tag} WHERE k = ${check_k})
GROUP BY f.d1;

CREATE TEMP TABLE sc_em_h_${tag} AS
SELECT f.d1, count(*) AS cnt, sum(f.val) AS s
FROM facts_${tag} f
WHERE f.m = ${check_m} AND f.day >= DATE '2025-01-01' AND f.day < DATE '2026-01-01'
GROUP BY f.d1;

RESET sift.enable_agg;
RESET sift.enable_scan;
RESET sift.enable_col_scan;

SELECT 'parity_${tag}',
       (SELECT count(*) FROM ((TABLE sc_s_${tag} EXCEPT ALL TABLE sc_h_${tag}) UNION ALL (TABLE sc_h_${tag} EXCEPT ALL TABLE sc_s_${tag})) d) = 0,
       (SELECT count(*) FROM ((TABLE sc_em_s_${tag} EXCEPT ALL TABLE sc_em_h_${tag}) UNION ALL (TABLE sc_em_h_${tag} EXCEPT ALL TABLE sc_em_s_${tag})) d) = 0,
       NOT EXISTS (SELECT FROM sift.check('facts_${tag}_scope'));

DROP TABLE sc_s_${tag}, sc_h_${tag}, sc_em_s_${tag}, sc_em_h_${tag};
SQL
}
