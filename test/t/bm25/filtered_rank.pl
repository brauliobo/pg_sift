use strict;
use warnings FATAL => 'all';
use lib "$ENV{SIFT_REPO}/test/t/lib";
use SiftTest;
use Test::More;

# Fast deterministic gate for selective filter-driven BM25 posting iteration:
#   - SiftFilter (B-tree bitmap pushdown), SiftTidBridge (docs_col), and
#     semijoin-equivalent docs_scope membership (EXISTS + IN)
#   - 0%, 1%, 10%, 100% selectivities across single-term, OR, and AND queries
#   - Distinct-superblock inversion costing (no multi-term double-counting)
#   - Streamed/in-memory page-header peeking and TF-decode skipping
#   - HOT updates with exact bidirectional (id, ctid, score) parity

my $node = sift_node('filtered_rank');
$node->append_conf('postgresql.conf',
	"autovacuum = off\nsift.async_maintenance = off\nmax_parallel_workers_per_gather = 0\nmax_parallel_maintenance_workers = 0\nwork_mem = '16MB'\n"
);
$node->start;
install_sift_test($node, 'filtered_rank needs a testing build');

# 12,000 rows with 500-byte padding -> ~850+ heap pages -> 4+ superblocks.
# grp 0..99 is clustered in heap order (120 rows per group); owner_id matches grp.
$node->safe_psql('postgres', q{
	CREATE TABLE docs (
		id       int PRIMARY KEY,
		grp      int NOT NULL,
		owner_id int NOT NULL,
		tag      int NOT NULL,
		body     text NOT NULL,
		pad      text NOT NULL
	) WITH (autovacuum_enabled = off, fillfactor = 70);

	INSERT INTO docs
	SELECT i,
		   (i - 1) / 120,
		   (i - 1) / 120,
		   i % 17,
		   CASE WHEN i % 2 = 0 THEN repeat('common ', 1 + (i % 3)) ELSE '' END ||
		   CASE WHEN i % 3 = 0 THEN repeat('alpha ', 1 + (i % 2)) ELSE '' END ||
		   CASE WHEN i % 5 = 0 THEN 'beta ' ELSE '' END ||
		   'tok' || (i % 41) || repeat(' filler', 1 + (i % 5)),
		   repeat('x', 420)
	FROM generate_series(1, 12000) i;

	CREATE INDEX docs_bm25 ON docs USING sift (body);
	CREATE INDEX docs_col  ON docs USING sift_col (id, grp, owner_id, tag);
	CREATE INDEX docs_grp  ON docs (grp);

	CREATE TABLE docs_scope (
		scope_id int NOT NULL,
		owner_id int NOT NULL,
		PRIMARY KEY (scope_id, owner_id)
	) WITH (autovacuum_enabled = off);

	-- scope 0: 0%, scope 1: 1% (1 owner), scope 10: 10% (10 owners), scope 100: 100% (all 100 owners)
	INSERT INTO docs_scope VALUES (1, 50);
	INSERT INTO docs_scope SELECT 10, g FROM generate_series(40, 49) g;
	INSERT INTO docs_scope SELECT 100, g FROM generate_series(0, 99) g;

	VACUUM (FREEZE, ANALYZE) docs, docs_scope;
});

my $nsbs = $node->safe_psql('postgres',
	"SELECT sum(sb_hi - sb_lo + 1) FROM sift.segments('docs_bm25'::regclass) WHERE kind = 'immutable'");
cmp_ok($nsbs, '>=', 4, "docs_bm25 spans multiple superblocks ($nsbs)");

sub run_top {
	my ($guc_prefix, $where, $q, $limit) = @_;
	my $lim = $limit ? "LIMIT $limit" : "";
	return $node->safe_psql('postgres', qq{
		$guc_prefix
		SELECT coalesce(string_agg(id::text || ':' || ctid::text || ':' || s::text, ',' ORDER BY rn), '')
		FROM (
			SELECT row_number() OVER () AS rn, id, ctid, s
			FROM (
				SELECT d.id, d.ctid, sift.score(d.ctid) AS s
				FROM docs d
				WHERE d.body \@\@> '$q' AND ($where)
				ORDER BY sift.score(d.ctid) DESC, d.ctid
				$lim
			) t
		) u;
	});
}

sub check_parity {
	my ($label, $where, $q, $limit, $guc_opt, $guc_ref) = @_;
	my $got = run_top($guc_opt, $where, $q, $limit);
	my $ref = run_top($guc_ref, $where, $q, $limit);
	is($got, $ref, "$label exact bidirectional parity");
	return $got;
}

# 1. SiftFilter (B-tree bitmap pushdown) parity across 0%, 1%, 10%, 100% and all 3 rank modes
my @sels = (
	['0%',   'd.grp < 0',                  0],
	['1%',   'd.grp = 50',                 1],
	['10%',  'd.grp BETWEEN 40 AND 49',    1],
	['100%', 'd.grp >= 0',                 1],
);
my @queries = ('common', 'common OR alpha OR beta', 'common AND alpha');

for my $sel (@sels) {
	my ($sname, $pred, $expect_rows) = @$sel;
	for my $q (@queries) {
		for my $mode (0, 1, 2) {
			my $got = check_parity(
				"filter $sname [$q] mode=$mode top20",
				$pred, $q, 20,
				"SET sift.filter_pushdown = force; SET sift.enable_hybrid = off; SET sift.test_rank_mode = $mode;",
				"SET sift.filter_pushdown = off; SET sift.enable_hybrid = off; SET sift.test_rank_mode = 0;",
			);
			if ($expect_rows) {
				cmp_ok(length($got), '>', 0, "filter $sname [$q] mode=$mode non-empty");
			} else {
				is($got, '', "filter $sname [$q] mode=$mode empty");
			}
		}
	}
}

# 2. Distinct-superblock inversion costing & traversal reduction:
#    - 1% clustered filter MUST invert (inverted_segs > 0) and scan far fewer superblocks than 100%
#    - 100% multi-term OR filter MUST NOT invert (inverted_segs == 0), proving no double-counting
my ($inv_1pct, $tf_1pct) = split /\|/, $node->safe_psql('postgres', q{
	DO $$ BEGIN
		PERFORM set_config('sift.filter_pushdown', 'force', true);
		PERFORM set_config('sift.enable_hybrid', 'off', true);
		PERFORM sift._test_read_stats(true);
		PERFORM d.id FROM docs d WHERE d.body @@> 'common OR alpha OR beta' AND d.grp = 50
			ORDER BY sift.score(d.ctid) DESC LIMIT 20;
	END $$;
	SELECT max(value) FILTER (WHERE key = 'inverted_segs'),
	       coalesce(sum(value) FILTER (WHERE key IN ('block_tf', 'group_tf')), 0)
	FROM sift._test_read_stats(false);
});
my ($inv_100pct, $tf_100pct) = split /\|/, $node->safe_psql('postgres', q{
	DO $$ BEGIN
		PERFORM set_config('sift.filter_pushdown', 'force', true);
		PERFORM set_config('sift.enable_hybrid', 'off', true);
		PERFORM sift._test_read_stats(true);
		PERFORM d.id FROM docs d WHERE d.body @@> 'common OR alpha OR beta' AND d.grp >= 0
			ORDER BY sift.score(d.ctid) DESC LIMIT 20;
	END $$;
	SELECT max(value) FILTER (WHERE key = 'inverted_segs'),
	       coalesce(sum(value) FILTER (WHERE key IN ('block_tf', 'group_tf')), 0)
	FROM sift._test_read_stats(false);
});
cmp_ok($inv_1pct, '>', 0, "1% clustered SiftFilter inverts segment ($inv_1pct)");
is($inv_100pct, '0', "100% multi-term OR SiftFilter does NOT invert (no double-counting)");
cmp_ok($tf_1pct, '<=', $tf_100pct, "1% clustered SiftFilter decodes no more TF than 100% ($tf_1pct <= $tf_100pct)");

# 3. docs_col (SiftTidBridge via Hybrid Scan) parity across 0%, 1%, 10%, 100%
for my $sel (@sels) {
	my ($sname, $pred, $expect_rows) = @$sel;
	for my $q (@queries) {
		my $got = check_parity(
			"docs_col $sname [$q] top20",
			$pred, $q, 20,
			"SET sift.enable_hybrid = on; SET sift.filter_pushdown = off;",
			"SET sift.enable_hybrid = off; SET sift.filter_pushdown = off;",
		);
		if ($expect_rows) {
			cmp_ok(length($got), '>', 0, "docs_col $sname [$q] non-empty");
		} else {
			is($got, '', "docs_col $sname [$q] empty");
		}
	}
}

# 4. docs_scope semijoin-equivalent membership (EXISTS and IN) across 0%, 1%, 10%, 100%
for my $sc ([0, 0], [1, 1], [10, 1], [100, 1]) {
	my ($sid, $expect_rows) = @$sc;
	my $exists_pred = "EXISTS (SELECT 1 FROM docs_scope s WHERE s.scope_id = $sid AND s.owner_id = d.owner_id)";
	my $in_pred     = "d.owner_id IN (SELECT s.owner_id FROM docs_scope s WHERE s.scope_id = $sid)";
	for my $q ('common', 'common OR alpha OR beta', 'common AND alpha') {
		my $ge = check_parity(
			"docs_scope EXISTS scope=$sid [$q] top20",
			$exists_pred, $q, 20,
			"SET sift.enable_hybrid = on; SET sift.filter_pushdown = off;",
			"SET sift.enable_hybrid = off; SET sift.filter_pushdown = off;",
		);
		my $gi = check_parity(
			"docs_scope IN scope=$sid [$q] top20",
			$in_pred, $q, 20,
			"SET sift.enable_hybrid = on; SET sift.filter_pushdown = off;",
			"SET sift.enable_hybrid = off; SET sift.filter_pushdown = off;",
		);
		is($ge, $gi, "docs_scope EXISTS vs IN identical for scope=$sid [$q]");
		if ($expect_rows) {
			cmp_ok(length($ge), '>', 0, "docs_scope scope=$sid [$q] non-empty");
		} else {
			is($ge, '', "docs_scope scope=$sid [$q] empty");
		}
	}
}

# 5. HOT updates (non-indexed pad column) + delete -> verify exact bidirectional parity
$node->safe_psql('postgres', q{
	UPDATE docs SET pad = repeat('y', 420) WHERE grp = 50 AND id % 2 = 0;
	UPDATE docs SET pad = repeat('z', 420) WHERE grp = 42 AND id % 3 = 0;
	DELETE FROM docs WHERE grp = 50 AND id % 10 = 0;
});

my $hot_upds = $node->safe_psql('postgres',
	"SELECT pg_stat_get_tuples_hot_updated('docs'::regclass)");
cmp_ok($hot_upds, '>', 0, "HOT updates occurred ($hot_upds)");

for my $q ('common', 'common OR alpha OR beta', 'common AND alpha') {
	check_parity(
		"HOT filter 1% [$q] top20",
		'd.grp = 50', $q, 20,
		"SET sift.filter_pushdown = force; SET sift.enable_hybrid = off;",
		"SET sift.filter_pushdown = off; SET sift.enable_hybrid = off;",
	);
	check_parity(
		"HOT docs_col 1% [$q] top20",
		'd.grp = 50', $q, 20,
		"SET sift.enable_hybrid = on; SET sift.filter_pushdown = off;",
		"SET sift.enable_hybrid = off; SET sift.filter_pushdown = off;",
	);
	check_parity(
		"HOT docs_scope EXISTS 1% [$q] top20",
		'EXISTS (SELECT 1 FROM docs_scope s WHERE s.scope_id = 1 AND s.owner_id = d.owner_id)', $q, 20,
		"SET sift.enable_hybrid = on; SET sift.filter_pushdown = off;",
		"SET sift.enable_hybrid = off; SET sift.filter_pushdown = off;",
	);
	check_parity(
		"HOT docs_scope IN 10% [$q] top20",
		'd.owner_id IN (SELECT s.owner_id FROM docs_scope s WHERE s.scope_id = 10)', $q, 20,
		"SET sift.enable_hybrid = on; SET sift.filter_pushdown = off;",
		"SET sift.enable_hybrid = off; SET sift.filter_pushdown = off;",
	);
}

$node->stop('fast');
done_testing();
