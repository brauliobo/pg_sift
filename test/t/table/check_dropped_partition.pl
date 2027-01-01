# A partition drop that leaves its rows marked "all visible" in the visibility map makes an index-only scan return them. sift.check(table, true) names every index that leads to such rows,
# and REINDEX repairs it. The map file of before the drop, put back while the server is down, gives that state.
use strict;
use warnings FATAL => 'all';
use lib "$ENV{SIFT_REPO}/test/t/lib";
use File::Copy qw(copy);
use SiftTest;
use Test::More;

my $node = sift_node('tbl_check_dropped');
$node->append_conf('postgresql.conf', "shared_preload_libraries = 'pg_sift'\nautovacuum = off\nsift.async_maintenance = off\nsift.test_create_format1 = off");
$node->start;
install_sift_test($node, 'splitting a table into partitions needs pg_sift_test');
$node->safe_psql('postgres', $_) for 'CREATE TABLE d (k bigint PRIMARY KEY, at timestamptz NOT NULL) USING sift_table', 'CREATE INDEX d_at ON d (at)',
	q{SELECT sift._test_f2_split_many('d', 1, NULL, 5, 1000)}, q{INSERT INTO d SELECT i * 1000 + 1, timestamptz '2030-01-01' + i * interval '10 days' FROM generate_series(0, 4) i},
	'VACUUM (FREEZE) d';
my $map = $node->data_dir . '/' . $node->safe_psql('postgres', q{SELECT pg_relation_filepath('d')}) . '_vm';
my $only = 'SET enable_seqscan = off; SET enable_bitmapscan = off; SET sift.enable_scan = off; SET sift.enable_agg = off; SET sift.enable_col_scan = off';
my $rows = sub { $node->safe_psql('postgres', "$only; SELECT count(*) FROM d WHERE k > 0") };
my $check = sub { $node->safe_psql('postgres', "SELECT problem FROM sift.check('d', $_[0]) ORDER BY 1") };

$node->stop;
copy($map, "$map.before") or die "copy: $!";
$node->start;
is($node->safe_psql('postgres', q{SELECT parts_dropped FROM sift.drop_parts_before('d', timestamptz '2030-01-02')}), '1', 'one partition is dropped');
is($rows->(), '4', 'an index-only scan does not return its row');
is($check->('true'), '', 'and the entries it left in the indexes are no problem');

$node->stop;
rename("$map.before", $map) or die "rename: $!";
$node->start;
is($rows->(), '5', 'with the old map an index-only scan returns the dropped row');
is($check->('true'), join("\n", map { "index \"$_\" has 1 entry of deleted rows: REINDEX is required" } 'd_at', 'd_pkey'), 'sift.check with heapallindexed names both indexes');
is($check->('false'), '', 'sift.check alone does not read the indexes');
$node->safe_psql('postgres', 'REINDEX TABLE d');
is($rows->(), '4', 'after REINDEX an index-only scan is right');
is($check->('true'), '', 'and sift.check finds nothing');
$node->stop;
done_testing();
