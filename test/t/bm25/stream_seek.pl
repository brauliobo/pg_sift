# Format 11 GROUPED sidecar window directory and LIST restart records:
# O(1) streamed term open across 8/32/128 groups, <= 16 resident groups, O(log windows) seeks,
# and bounded streamed LIST reads/seeks.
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

subtest 'O(1) streamed open and O(log windows) seek across 8/32/128 groups' => sub {
	my %f11_groups;
	for my $ng (8, 32, 128) {
		my $nrows = $ng * 256;
		my $tail_start = $nrows - 1;
		$node->safe_psql('postgres', qq{
			DROP TABLE IF EXISTS ss_t;
			CREATE TABLE ss_t (id int, body text, pad text) WITH (autovacuum_enabled = off);
			ALTER TABLE ss_t ALTER pad SET STORAGE PLAIN;
			INSERT INTO ss_t
			SELECT i,
			       CASE WHEN i >= $tail_start THEN 'common common needle'
			            WHEN i % 5 = 0 THEN 'common'
			            ELSE 'filler' END,
			       repeat('x', 4100)
			FROM generate_series(1, $nrows) i;
			VACUUM (FREEZE, ANALYZE) ss_t;
			SET max_parallel_maintenance_workers = 0;
			SET sift.grouped_min_df = 64;
			CREATE INDEX ss_idx ON ss_t USING sift (body) WITH (positions = off);
		});

		my $fmt = $node->safe_psql('postgres',
			"SELECT format FROM sift._test_segment_formats('ss_idx') WHERE kind = 'immutable'");
		is($fmt, '11', "ng=$ng built as Format 11 immutable segment");

		my $is_grouped = $node->safe_psql('postgres',
			"SELECT (flags & 1) = 0 FROM sift._test_term_blob('ss_idx', 'common')");
		is($is_grouped, 't', "ng=$ng common term is GROUPED");

		my $hits = $node->safe_psql('postgres', qq{
			SET max_parallel_workers_per_gather = 0;
			SET sift.test_limits = 'blob_keep_min=512';
			SET sift.backend_cache_kb = 0;
			SET sift.test_rank_mode = 2;
			SELECT count(*) FROM (
				SELECT id FROM ss_t WHERE body \@\@> 'common needle'
				ORDER BY sift.score(ctid) DESC LIMIT 4
			) q;
		});
		is($hits, '2', "ng=$ng conjunctive tail seek returns both hits");

		my %st = stats_map($node, qq{
			SET max_parallel_workers_per_gather = 0;
			SET sift.test_limits = 'blob_keep_min=512';
			SET sift.backend_cache_kb = 0;
			SET sift.test_rank_mode = 2;
			SELECT count(*) FROM sift._test_read_stats(true);
			SELECT id FROM ss_t WHERE body \@\@> 'common needle'
			ORDER BY sift.score(ctid) DESC LIMIT 4;
			SELECT key || '|' || value FROM sift._test_read_stats()
			WHERE key IN ('blobs', 'blob_hits', 'metadata_groups', 'metadata_windows', 'resident_groups');
		});

		is($st{blobs}, 0, "ng=$ng streamed without copying blob");
		is($st{blob_hits}, 0, "ng=$ng no blob cache hit");
		cmp_ok($st{resident_groups}, '<=', 16, "ng=$ng resident_groups ($st{resident_groups}) <= 16");
		cmp_ok($st{metadata_groups}, '>=', 1, "ng=$ng decoded target window (got $st{metadata_groups})");
		cmp_ok($st{metadata_groups}, '<=', 24, "ng=$ng O(1) open + seek decoded <= 24 metadata_groups (got $st{metadata_groups})");
		cmp_ok($st{metadata_windows}, '<=', 3, "ng=$ng O(1) open + seek loaded <= 3 windows (got $st{metadata_windows})");
		$f11_groups{$ng} = $st{metadata_groups};
	}

	is($f11_groups{128}, $f11_groups{32},
		"O(1) open + tail seek metadata_groups invariant between 32 and 128 groups ($f11_groups{32} vs $f11_groups{128})");

	# Verify F1.10 baseline on 32 groups scans all groups on open, while F1.11 does not
	$node->safe_psql('postgres', qq{
		DROP INDEX ss_idx;
		DROP TABLE ss_t;
		CREATE TABLE ss_t (id int, body text, pad text) WITH (autovacuum_enabled = off);
		ALTER TABLE ss_t ALTER pad SET STORAGE PLAIN;
		INSERT INTO ss_t
		SELECT i,
		       CASE WHEN i >= 8191 THEN 'common common needle'
		            WHEN i % 5 = 0 THEN 'common'
		            ELSE 'filler' END,
		       repeat('x', 4100)
		FROM generate_series(1, 8192) i;
		VACUUM (FREEZE, ANALYZE) ss_t;
		SET max_parallel_maintenance_workers = 0;
		SET sift.grouped_min_df = 64;
		SET sift.test_segfmt = 10;
		CREATE INDEX ss_idx ON ss_t USING sift (body) WITH (positions = off);
	});
	my $fmt10 = $node->safe_psql('postgres',
		"SELECT format FROM sift._test_segment_formats('ss_idx') WHERE kind = 'immutable'");
	is($fmt10, '10', 'legacy F1.10 segment built via sift.test_segfmt = 10');
	my %st10 = stats_map($node, qq{
		SET max_parallel_workers_per_gather = 0;
		SET sift.test_limits = 'blob_keep_min=512';
		SET sift.backend_cache_kb = 0;
		SET sift.test_rank_mode = 2;
		SELECT count(*) FROM sift._test_read_stats(true);
		SELECT id FROM ss_t WHERE body \@\@> 'common needle'
		ORDER BY sift.score(ctid) DESC LIMIT 4;
		SELECT key || '|' || value FROM sift._test_read_stats()
		WHERE key IN ('metadata_groups', 'resident_groups');
	});
	cmp_ok($st10{metadata_groups}, '>=', 32, "F1.10 scans all 32 groups on open (got $st10{metadata_groups})");
	cmp_ok($f11_groups{32}, '<', $st10{metadata_groups},
		"F1.11 decodes strictly fewer metadata_groups than F1.10 ($f11_groups{32} < $st10{metadata_groups})");
};

subtest 'Format 11 sparse LIST restart records and streamed LIST seek' => sub {
	$node->safe_psql('postgres', qq{
		DROP TABLE IF EXISTS ss_list;
		CREATE TABLE ss_list (id int, body text) WITH (autovacuum_enabled = off);
		INSERT INTO ss_list
		SELECT i,
		       CASE WHEN i = 9195 THEN 'sparsetok sparsetok sparsetok tailpin'
		            WHEN i % 2 = 0 THEN 'sparsetok ' || repeat('sparsetok ', (i % 4))
		            ELSE 'othertok' END
		FROM generate_series(1, 9200) i;
		VACUUM (FREEZE, ANALYZE) ss_list;
		SET max_parallel_maintenance_workers = 0;
		CREATE INDEX ss_list_idx ON ss_list USING sift (body) WITH (positions = off);
	});

	# df ~ 4600 < 8192 => LIST term with 2 restart records (every 2048 postings)
	my $flags = $node->safe_psql('postgres',
		"SELECT (flags & 1) = 1 AND df > 4096 FROM sift._test_term_blob('ss_list_idx', 'sparsetok')");
	is($flags, 't', 'sparsetok is a LIST term with df > 4096 (multi-restart)');

	my %st = stats_map($node, qq{
		SET max_parallel_workers_per_gather = 0;
		SET sift.test_limits = 'blob_keep_min=512';
		SET sift.backend_cache_kb = 0;
		SELECT count(*) FROM sift._test_read_stats(true);
		SELECT id FROM ss_list WHERE body \@\@> 'sparsetok tailpin'
		ORDER BY sift.score(ctid) DESC LIMIT 5;
		SELECT key || '|' || value FROM sift._test_read_stats()
		WHERE key IN ('blobs', 'stream_groups');
	});
	is($st{blobs}, 0, 'large Format 11 LIST term streams without full blob copy');
	cmp_ok($st{stream_groups}, '>=', 1, 'streamed LIST loaded span on demand');

	my $cnt = $node->safe_psql('postgres', qq{
		SET sift.test_limits = 'blob_keep_min=512';
		SET sift.backend_cache_kb = 0;
		SELECT count(*) FROM ss_list WHERE body \@\@> 'sparsetok';
	});
	my $oracle = $node->safe_psql('postgres',
		"SELECT count(*) FROM ss_list WHERE body LIKE '%sparsetok%'");
	is($cnt, $oracle, "streamed LIST count ($cnt) matches heap oracle ($oracle)");

	$node->safe_psql('postgres', "SELECT sift.verify('ss_list_idx', true)");
	pass('sift.verify passes on Format 11 LIST restart term');
};

done_testing();
