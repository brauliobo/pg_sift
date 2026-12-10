use strict;
use warnings FATAL => 'all';
use FindBin;
use lib "$ENV{SIFT_REPO}/test/t/lib";
use SiftTest;
use PostgreSQL::Test::Cluster;
use Test::More;

my $primary = sift_node('primary', allows_streaming => 1);
$primary->start;
install_sift_test($primary, 'requires sift test functions');
$primary->safe_psql('postgres', q{
	CREATE FUNCTION check_header(regclass, bigint, bigint) RETURNS void
		AS 'pg_sift', 'sift_test_f1_check_header' LANGUAGE C STRICT;
	CREATE TABLE events (id int);
	CREATE INDEX events_idx ON events USING sift_store_test (id);
	SELECT sift._test_seg_write('events_idx', 1000000, 0);
	SELECT sift._test_seg_write('events_idx', 2000000, 0);
});
my ($gen, $header) = split /\|/, $primary->safe_psql('postgres',
	q{SELECT gen, header FROM sift._test_segments('events_idx') WHERE payload = 2000000});
$primary->safe_psql('postgres', q{
	SELECT sift._test_seg_drop('events_idx', gen)
		FROM sift._test_segments('events_idx') WHERE payload = 1000000;
	SELECT sift._test_recycle('events_idx');
});
cmp_ok($primary->safe_psql('postgres', q{SELECT sift._test_space('events_idx')}), '>', 0, 'relocation copies segment blocks');
my $moved = $primary->safe_psql('postgres', "SELECT header FROM sift._test_segments('events_idx') WHERE gen = $gen");
ok($moved ne '' && $moved < $header, 'relocation keeps the generation and replaces its header');
$primary->safe_psql('postgres', "SELECT sift._test_f2_extend_file('events_idx', $header + 1)");

$primary->backup('base');
my $standby = PostgreSQL::Test::Cluster->new('standby');
$standby->init_from_backup($primary, 'base', has_streaming => 1);
$standby->start;
is($standby->safe_psql('postgres', "SELECT type, gen FROM sift._test_page('events_idx', $header)"), '0|0', 'the old header block is zeroed');
is($standby->safe_psql('postgres', "SELECT type <> 0 FROM sift._test_page('events_idx', $moved)"), 't', 'the moved header is a page');
my $read = "SELECT check_header('events_idx', $header, $gen)";
my ($status, $out, $err) = $standby->psql('postgres', $read, extra_params => ['-v', 'VERBOSITY=verbose']);
is($status, 3, 'the stale header cannot be read');
like($err, qr/40001: sift segment recycled during scan/, 'the zeroed block reports serialization failure');
$primary->stop;
$standby->stop;
done_testing();
