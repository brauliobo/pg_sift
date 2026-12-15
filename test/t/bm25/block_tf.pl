# Shared partial TF block decoder: single-block decode counts only its own postings
# (not the whole group), works on both existing F1.10 and new F1.11 segments, resident and streamed,
# and attributes block_tf / group_tf / tf_decoded_postings accurately.
use strict;
use warnings FATAL => 'all';
use FindBin;
use lib "$ENV{SIFT_REPO}/test/t/lib";
use SiftTest;
use PostgreSQL::Test::Cluster;
use PostgreSQL::Test::Utils;
use Test::More;

my $node = sift_node('primary');
$node->start;
install_sift_test($node, 'needs the testing build (pg_sift_test)');

sub stats_map {
	my ($n, $sql) = @_;
	my $out = $n->safe_psql('postgres', $sql);
	my %m;
	for my $line (split /\n/, $out) {
		my ($k, $v) = split /\|/, $line, 2;
		$m{$k} = $v if defined $k && defined $v;
	}
	return %m;
}

# Build a table with 8 superblocks (2048 pages, 1 row/page = 256 postings/SB, 16 postings/block).
# 'common' appears in every row with varied TF (1..20, exercising L1 bits, nibbles, and escapes >= 17).
# 'spike' appears ONLY in block 13 of superblock 5 (4 rows), forcing a single-block TF decode.
$node->safe_psql('postgres', qq{
	CREATE TABLE btf (id int, body text, pad text) WITH (autovacuum_enabled = off);
	ALTER TABLE btf ALTER pad SET STORAGE PLAIN;
	INSERT INTO btf
	SELECT i,
	       repeat('common ', 1 + (i % 20)) ||
	       CASE WHEN i BETWEEN (5 * 256 + 13 * 16 + 1) AND (5 * 256 + 13 * 16 + 2)
	            THEN 'spike' ELSE '' END,
	       repeat('x', 4100)
	FROM generate_series(1, 2048) i;
	VACUUM (FREEZE, ANALYZE) btf;
});

for my $case (
	{ name => 'F1.10 streamed', segfmt => 10, stream => 1 },
	{ name => 'F1.11 streamed', segfmt => 11, stream => 1 },
	{ name => 'F1.11 resident', segfmt => 11, stream => 0 },
) {
	subtest $case->{name} => sub {
		my $set_fmt = $case->{segfmt} == 10 ? 'SET sift.test_segfmt = 10;' : 'RESET sift.test_segfmt;';
		$node->safe_psql('postgres', qq{
			DROP INDEX IF EXISTS btf_idx;
			SET max_parallel_maintenance_workers = 0;
			SET sift.grouped_min_df = 64;
			$set_fmt
			CREATE INDEX btf_idx ON btf USING sift (body) WITH (positions = off);
		});

		my $fmt = $node->safe_psql('postgres',
			"SELECT format FROM sift._test_segment_formats('btf_idx') WHERE kind = 'immutable'");
		is($fmt, "$case->{segfmt}", "$case->{name}: segment format is $case->{segfmt}");

		my $stream_cfg = $case->{stream}
			? "SET sift.test_limits = 'blob_keep_min=512'; SET sift.backend_cache_kb = 0;"
			: "RESET sift.test_limits; SET sift.backend_cache_kb = 4096;";

		my $ref = $node->safe_psql('postgres', qq{
			SET max_parallel_workers_per_gather = 0;
			SELECT id || ':' || round(sift.score(ctid)::numeric, 5)
			FROM btf WHERE body \@\@> 'common spike'
			ORDER BY sift.score(ctid) DESC, id OFFSET 0;
		});

		my $top = $node->safe_psql('postgres', qq{
			SET max_parallel_workers_per_gather = 0;
			$stream_cfg
			SELECT id || ':' || round(sift.score(ctid)::numeric, 5)
			FROM btf WHERE body \@\@> 'common spike'
			ORDER BY sift.score(ctid) DESC, id LIMIT 4;
		});
		is($top, $ref, "$case->{name}: top-4 scores match exhaustive reference");

		my %st = stats_map($node, qq{
			SET max_parallel_workers_per_gather = 0;
			$stream_cfg
			SELECT count(*) FROM sift._test_read_stats(true);
			SELECT id FROM btf WHERE body \@\@> 'common spike'
			ORDER BY sift.score(ctid) DESC, id LIMIT 4;
			SELECT key || '|' || value FROM sift._test_read_stats()
			WHERE key IN ('blobs', 'block_tf', 'group_tf', 'tf_decoded_postings');
		});

		if ($case->{stream}) {
			is($st{blobs}, 0, "$case->{name}: streamed without full blob copy");
		}
		cmp_ok($st{block_tf}, '>=', 1, "$case->{name}: block_tf incremented ($st{block_tf})");
		is($st{group_tf}, 0, "$case->{name}: group_tf stayed 0 (did not decode whole group)");
		cmp_ok($st{tf_decoded_postings}, '<=', 32,
			"$case->{name}: single-block decode counted only its postings ($st{tf_decoded_postings} <= 32, group has 256)");
	};
}

done_testing();
