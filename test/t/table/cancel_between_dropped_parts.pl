# sift.drop_parts_before reports a cancel that arrives between two partitions, and what it dropped before stays dropped. Only the first three partitions have rows older
# than the cutoff, so the calls after them do nothing but look at 2,000 partitions, for longer than the statement timeout.
use strict;
use warnings FATAL => 'all';
use lib "$ENV{SIFT_REPO}/test/t/lib";
use SiftTest;
use Test::More;

my $node = sift_node('tbl_cancel_drop');
$node->append_conf('postgresql.conf', "shared_preload_libraries = 'pg_sift'\nautovacuum = off\nsift.async_maintenance = off\nsift.test_create_format1 = off");
$node->start;
install_sift_test($node, 'splitting a table into partitions needs pg_sift_test');
$node->safe_psql('postgres', $_) for 'CREATE TABLE d (k bigint PRIMARY KEY, at timestamptz NOT NULL) USING sift_table',
	q{SELECT sift._test_f2_split_many('d', 1, NULL, 2000, 1000)},
	q{INSERT INTO d SELECT i * 1000 + 1, timestamptz '2030-01-01' + i / 3 * interval '10 days' FROM generate_series(0, 2000) i}, 'VACUUM (FREEZE) d';
my $drop = q{SELECT parts_dropped FROM sift.drop_parts_before('d', timestamptz '%s')};
for my $ms (1 .. 3) {
	my ($rc, $out, $err) = $node->psql('postgres', join(";\n", sprintf($drop, '2029-01-01'), "SET statement_timeout = $ms", sprintf($drop, '2030-01-02')));
	like($err, qr/canceling statement due to statement timeout/, "the cancel after $ms ms is reported");
	is($node->safe_psql('postgres', 'SELECT count(*) FROM d WHERE k > 3000'), '1998', 'and the younger rows are all there');
}
$node->safe_psql('postgres', sprintf($drop, '2030-01-02'));
is($node->safe_psql('postgres', 'SELECT count(*), min(k) FROM d'), '1998|3001', 'the next call drops what is left');
is($node->safe_psql('postgres', q{SELECT count(*) FROM sift.check('d')}), '0', 'the table is sound');
$node->stop;
done_testing();
