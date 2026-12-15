# Format 11 compatibility, spooled writer parity, normal merge upgrade (no REINDEX),
# restart persistence, and min-F1.10 vs latest F1.11 metapage minor separation.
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

subtest 'mixed F1.10 + F1.11 coexistence, spooled merge upgrade, and restart' => sub {
	$node->safe_psql('postgres', qq{
		SET sift.async_maintenance = off;
		CREATE TABLE f11_docs (id int PRIMARY KEY, body text NOT NULL) WITH (autovacuum_enabled = off);
		INSERT INTO f11_docs
		SELECT i,
		       concat_ws(' ',
		           trim(repeat('alpha ', 1 + (i % 19))),
		           CASE WHEN i % 2 = 0 THEN 'beta' END,
		           CASE WHEN i % 3 = 0 THEN 'gamma' END,
		           'tok' || lpad((i % 250)::text, 3, '0'))
		FROM generate_series(1, 3000) i;
		VACUUM f11_docs;
		SET max_parallel_maintenance_workers = 0;
		SET sift.grouped_min_df = 64;
		SET sift.test_segfmt = 10;
		CREATE INDEX f11_idx ON f11_docs USING sift (body);
	});

	my $f10 = $node->safe_psql('postgres',
		"SELECT format FROM sift._test_segment_formats('f11_idx') WHERE kind = 'immutable'");
	is($f10, '10', 'initial immutable segment written as F1.10');

	my $meta10 = $node->safe_psql('postgres',
		"SELECT format FROM sift._test_segment_formats('f11_idx') WHERE kind = 'metapage minor'");
	is($meta10, '10', 'metapage minor is 10 with only F1.10 segments');

	# Insert second batch and promote with default Format 11
	$node->safe_psql('postgres', qq{
		SET sift.async_maintenance = off;
		INSERT INTO f11_docs
		SELECT i,
		       concat_ws(' ',
		           trim(repeat('alpha ', 1 + (i % 22))),
		           CASE WHEN i % 2 = 0 THEN 'beta' END,
		           CASE WHEN i % 5 = 0 THEN 'delta' END,
		           'tok' || lpad((i % 250)::text, 3, '0'))
		FROM generate_series(3001, 5600) i;
		SET max_parallel_maintenance_workers = 0;
		SET sift.grouped_min_df = 64;
		SELECT sift.promote('f11_idx');
	});

	my $mixed = $node->safe_psql('postgres', qq{
		SELECT count(*) FILTER (WHERE format = 10) || ',' || count(*) FILTER (WHERE format = 11)
		FROM sift._test_segment_formats('f11_idx') WHERE kind = 'immutable';
	});
	is($mixed, '1,1', 'index holds mixed F1.10 and F1.11 immutable segments simultaneously');

	my $meta11 = $node->safe_psql('postgres',
		"SELECT format FROM sift._test_segment_formats('f11_idx') WHERE kind = 'metapage minor'");
	is($meta11, '11', 'metapage minor raised to 11 on first F1.11 segment');

	# Verify queries across mixed F1.10 + F1.11 segments match heap oracle
	my $mixed_ok = $node->safe_psql('postgres', qq{
		SELECT (SELECT count(*) FROM f11_docs WHERE body \@\@> 'alpha beta') =
		       (SELECT count(*) FROM f11_docs WHERE body LIKE '%alpha%' AND body LIKE '%beta%')
		   AND (SELECT count(*) FROM f11_docs WHERE body \@\@> '"alpha beta"') =
		       (SELECT count(*) FROM f11_docs WHERE body LIKE '%alpha beta%')
		   AND (SELECT count(*) FROM f11_docs WHERE body \@\@> 'tok042') =
		       (SELECT count(*) FROM f11_docs WHERE body LIKE '%tok042%');
	});
	is($mixed_ok, 't', 'mixed F1.10 + F1.11 queries match heap oracle');

	$node->safe_psql('postgres', "SELECT sift.verify('f11_idx', true)");
	pass('sift.verify passes on mixed F1.10 + F1.11 index');

	# Normal merge with tight maintenance_work_mem exercises spooled writer and upgrades F1.10 -> F1.11
	$node->safe_psql('postgres', qq{
		SET sift.async_maintenance = off;
		DELETE FROM f11_docs WHERE id % 19 = 0;
		VACUUM f11_docs;
		SET maintenance_work_mem = '1MB';
		SET max_parallel_maintenance_workers = 0;
		SET sift.grouped_min_df = 64;
		SELECT sift.merge('f11_idx', true);
	});

	my $after_merge = $node->safe_psql('postgres', qq{
		SELECT count(*) || ',' || min(format) || ',' || max(format)
		FROM sift._test_segment_formats('f11_idx') WHERE kind = 'immutable';
	});
	is($after_merge, '1,11,11', 'normal merge upgraded mixed segments to single F1.11 segment (no REINDEX)');

	$node->safe_psql('postgres', "SELECT sift.verify('f11_idx', true)");
	pass('sift.verify passes after spooled F1.11 merge');

	# Clean restart persistence check
	$node->stop('fast');
	$node->start;

	my $after_restart = $node->safe_psql('postgres', qq{
		SELECT count(*) || ',' || min(format) || ',' || max(format)
		FROM sift._test_segment_formats('f11_idx') WHERE kind = 'immutable';
	});
	is($after_restart, '1,11,11', 'F1.11 segment persists across clean restart');

	my $restart_ok = $node->safe_psql('postgres', qq{
		SELECT (SELECT count(*) FROM f11_docs WHERE body \@\@> 'alpha beta') =
		       (SELECT count(*) FROM f11_docs WHERE body LIKE '%alpha%' AND body LIKE '%beta%')
		   AND (SELECT count(*) FROM f11_docs WHERE body \@\@> '"alpha beta"') =
		       (SELECT count(*) FROM f11_docs WHERE body LIKE '%alpha beta%');
	});
	is($restart_ok, 't', 'queries match heap oracle after restart');

	$node->safe_psql('postgres', "SELECT sift.verify('f11_idx', true)");
	pass('sift.verify passes after restart');
};

subtest 'min-F1.10 metapage upgrade separation and 64-bit compat' => sub {
	$node->safe_psql('postgres', qq{
		SET sift.async_maintenance = off;
		CREATE TABLE f11_upg (id int PRIMARY KEY, body text NOT NULL) WITH (autovacuum_enabled = off);
		INSERT INTO f11_upg SELECT i, 'word' || (i % 50) || ' common' FROM generate_series(1, 500) i;
		SET sift.format_version = '2.0';
		CREATE INDEX f11_upg_idx ON f11_upg USING sift (body);
	});

	my $upg = $node->safe_psql('postgres', qq{
		SELECT sift._test_bm25_upgrade_format('f11_upg_idx') || ',' ||
		       sift._test_bm25_upgrade_format('f11_upg_idx');
	});
	is($upg, 'true,false', 'sift._test_bm25_upgrade_format upgrades once and is idempotent');

	my $meta_after_upg = $node->safe_psql('postgres',
		"SELECT format FROM sift._test_segment_formats('f11_upg_idx') WHERE kind = 'metapage minor'");
	is($meta_after_upg, '10', 'in-place F2.1 upgrade stamps min-F1.10 (10), not F1.11, until an F1.11 segment is published');

	$node->safe_psql('postgres', qq{
		SET sift.async_maintenance = off;
		INSERT INTO f11_upg SELECT i, 'word' || (i % 50) || ' common fresh' FROM generate_series(501, 700) i;
		SELECT sift.promote('f11_upg_idx');
	});

	my $meta_after_promote = $node->safe_psql('postgres',
		"SELECT format FROM sift._test_segment_formats('f11_upg_idx') WHERE kind = 'metapage minor'");
	is($meta_after_promote, '11', 'publishing an F1.11 segment raises metapage minor to 11');

	my $has_pos64 = $node->safe_psql('postgres',
		"SELECT (flags & 64) = 64 AND (flags & 128) = 128 FROM sift._test_term_blob('f11_upg_idx', 'fresh')");
	is($has_pos64, 't', 'promoted F1.11 term carries both 64-bit POS64 and FMT11 flags');

	$node->safe_psql('postgres', "SELECT sift.verify('f11_upg_idx', true)");
	pass('sift.verify passes on upgraded 1.9 -> 1.10 -> 1.11 index');
};

done_testing();
