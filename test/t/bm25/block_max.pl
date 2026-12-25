# 3-level block-max pruning ahead of payload reads:
#   - 8-group window-level skipping (resident and streamed) + window-summary seeding
#   - scoring-block bounds & OR-root child skipping before payload decode
#   - batched contiguous BMW128 header reads on Format 2.1 streamed postings
#   - graceful fallback on pre-F2.1 segment formats (no BMW128)
use strict;
use warnings FATAL => 'all';
use FindBin;
use lib "$ENV{SIFT_REPO}/test/t/lib";
use SiftTest;
use PostgreSQL::Test::Cluster;
use PostgreSQL::Test::Utils;
use Test::More;

my $node = sift_node('bmw');
$node->append_conf('postgresql.conf', "autovacuum = off\n");
$node->append_conf('postgresql.conf', "max_parallel_workers_per_gather = 0\n");
$node->append_conf('postgresql.conf', "jit = off\n");
$node->start;
install_sift_test($node, 'needs the testing build (pg_sift_test)');

# 6144 rows * ~1 heap page each = 24 superblocks = 3 windows of 8 groups.
# Windows 0..1 (rows 1..4096) and the start of window 2 hold low-TF long docs.
# The tail of window 2 (rows 5800..6144) holds short high-TF docs and rare hits.
$node->safe_psql('postgres', q{
	SET sift.grouped_min_df = 64;
	CREATE TABLE docs (id int, body text, pad text) WITH (autovacuum_enabled = off);
	ALTER TABLE docs ALTER pad SET STORAGE PLAIN;
	INSERT INTO docs
	SELECT i,
		CASE
			WHEN i >= 5900 AND i < 5940 THEN 'alpha alpha alpha alpha alpha alpha beta beta beta beta beta beta rare'
			WHEN i >= 5840 AND i < 5880 THEN 'alpha alpha alpha alpha alpha beta beta beta beta beta'
			WHEN i % 2 = 0 THEN 'alpha beta common p01 p02 p03 p04 p05 p06 p07 p08 p09 p10 p11 p12 p13 p14 p15 p16 p17 p18 p19 p20'
			ELSE 'alpha common p01 p02 p03 p04 p05 p06 p07 p08 p09 p10 p11 p12 p13 p14 p15 p16 p17 p18 p19 p20'
		END,
		repeat('x', 4100)
	FROM generate_series(1, 6144) i;
	VACUUM (FREEZE, ANALYZE) docs;
	CREATE INDEX docs_idx ON docs USING sift (body) WITH (positions = off);
});

sub run_query_with_stats
{
	my ($opts, $q, $k, $mode) = @_;
	my $sql = qq{
		SET enable_seqscan = off;
		SET sift.test_rank_mode = $mode;
		$opts
		SELECT sift._test_read_stats(true);
		WITH r AS (
			SELECT id, sift.score(ctid)::float4 AS s
			FROM docs WHERE body \@\@> '$q'
			ORDER BY s DESC, ctid LIMIT $k
		)
		SELECT COALESCE(string_agg(id || ':' || s::text, ',' ORDER BY s DESC, id), '') FROM r;
		SELECT key || '=' || value FROM sift._test_read_stats(false)
		WHERE key IN ('rank_streams', 'stream_groups', 'bmw_window_skips', 'bmw_unit_skips', 'bmw_kid_skips');
	};
	my $out = $node->safe_psql('postgres', $sql);
	my @lines = split /\n/, $out;
	# lines: stats reset rows precede the result line; parse from the end.
	my %st;
	while (@lines && $lines[-1] =~ /^([a-z_]+)=(\d+)$/)
	{
		$st{$1} = $2;
		pop @lines;
	}
	my $rows = pop @lines // '';
	return ($rows, \%st);
}

sub ref_topk
{
	my ($q, $k) = @_;
	return $node->safe_psql('postgres', qq{
		SET enable_seqscan = off;
		WITH all_r AS (
			SELECT id, sift.score(ctid)::float4 AS s, ctid
			FROM docs WHERE body \@\@> '$q'
			ORDER BY s DESC, ctid OFFSET 0
		), top_r AS (
			SELECT id, s FROM all_r LIMIT $k
		)
		SELECT COALESCE(string_agg(id || ':' || s::text, ',' ORDER BY s DESC, id), '') FROM top_r;
	});
}

my $stream_opts = "SET work_mem = '4MB'; SET sift.test_limits = 'blob_keep_min=512'; SET sift.backend_cache_kb = 0;";
my $res_opts    = "RESET sift.test_limits; RESET sift.backend_cache_kb;";

subtest 'streamed window-summary seeding and window-level skipping' => sub {
	for my $case (['alpha', 1, 10, 24], ['alpha AND beta', 2, 10, 48])
	{
		my ($q, $mode, $k, $total_groups) = @$case;
		my $want = ref_topk($q, $k);
		my ($got, $st) = run_query_with_stats($stream_opts, $q, $k, $mode);
		is($got, $want, "streamed parity for '$q' mode $mode");
		cmp_ok($st->{rank_streams}, '>=', 1, "streamed path active for '$q'");
		cmp_ok($st->{bmw_window_skips}, '>=', 2, "window-level skipping skipped >= 2 windows for '$q'");
		cmp_ok($st->{stream_groups}, '<', $total_groups, "payload groups skipped ahead of decode for '$q' (read $st->{stream_groups}/$total_groups)");
	}
};

subtest 'resident window-level skipping' => sub {
	for my $case (['alpha', 1, 10], ['alpha AND beta', 2, 10])
	{
		my ($q, $mode, $k) = @$case;
		my $want = ref_topk($q, $k);
		my ($got, $st) = run_query_with_stats($res_opts, $q, $k, $mode);
		is($got, $want, "resident parity for '$q' mode $mode");
		is($st->{rank_streams}, 0, "resident path active for '$q'");
		cmp_ok($st->{bmw_window_skips}, '>=', 2, "resident window skipping >= 2 windows for '$q'");
	}
};

subtest 'scoring-block bounds and OR-root child skipping before payload decode' => sub {
	my $q = 'rare OR common OR beta';
	my $want = ref_topk($q, 50);
	for my $pair (['resident', $res_opts], ['streamed', $stream_opts])
	{
		my ($kind, $opts) = @$pair;
		for my $mode (0, 1)
		{
			my ($got, $st) = run_query_with_stats($opts, $q, 50, $mode);
			is($got, $want, "$kind OR parity mode $mode");
			cmp_ok($st->{bmw_kid_skips}, '>', 0, "$kind OR skipped non-essential/empty kids before decode (mode $mode, skips=$st->{bmw_kid_skips})");
		}
	}
};

subtest 'Format 2.1 streamed BMW128 batched reads across modes 0-2' => sub {
	for my $q ('alpha', 'alpha OR beta', 'alpha AND beta', 'rare OR alpha')
	{
		my $want = ref_topk($q, 15);
		for my $mode (0, 1, 2)
		{
			my ($got, $st) = run_query_with_stats($stream_opts, $q, 15, $mode);
			is($got, $want, "F2.1 streamed parity '$q' mode $mode");
		}
	}
};

subtest 'graceful fallback on pre-F2.1 segment format (no BMW128)' => sub {
	$node->safe_psql('postgres', q{
		DROP INDEX docs_idx;
		SET sift.grouped_min_df = 64;
		SET sift.test_segfmt = 4;
		CREATE INDEX docs_idx ON docs USING sift (body) WITH (positions = off);
	});
	my $has_bmw = $node->safe_psql('postgres', "SELECT (flags & 32) <> 0 FROM sift._test_term_blob('docs_idx', 'alpha')");
	is($has_bmw, 'f', 'pre-F2.1 segment format 4 has no BMW128 sidecar');
	for my $q ('alpha', 'alpha AND beta', 'rare OR common OR beta')
	{
		my $want = ref_topk($q, 10);
		for my $opts ($res_opts, $stream_opts)
		{
			for my $mode (0, 1, 2)
			{
				my ($got, $st) = run_query_with_stats($opts, $q, 10, $mode);
				is($got, $want, "pre-F2.1 fallback parity '$q' mode $mode");
			}
		}
	}
};

done_testing();
