# An INSERT that is cancelled while it takes the row numbers of deleted rows again reports the cancel. It takes a new block when the first one of its session is
# full, and clears the visibility map of that block first; pg_cancel_backend(pg_backend_pid()) in the row makes the cancel wait for exactly that step.
use strict;
use warnings FATAL => 'all';
use lib "$ENV{SIFT_REPO}/test/t/lib";
use SiftTest;
use Test::More;

my $node = sift_node('tbl_cancel_reuse');
$node->append_conf('postgresql.conf', "shared_preload_libraries = 'pg_sift'\nautovacuum = off");
$node->start;
install_sift($node);
for my $columns ('id int, v int', 'id int PRIMARY KEY, v int') {
	$node->safe_psql('postgres', $_) for "CREATE TABLE r ($columns) USING sift_table", 'INSERT INTO r SELECT g, 0 FROM generate_series(1, 20000) g',
		'VACUUM r', 'DELETE FROM r', 'VACUUM r';
	my ($rc, $out, $err) = $node->psql('postgres', 'INSERT INTO r SELECT g, 1 FROM generate_series(1, 291) g; INSERT INTO r VALUES (1000, pg_cancel_backend(pg_backend_pid())::int)');
	like($err, qr/canceling statement due to user request/, "the cancel is reported ($columns)");
	is($node->safe_psql('postgres', 'SELECT max(id) FROM r'), '291', 'and the row of the cancelled statement is not there');
	$node->safe_psql('postgres', 'DROP TABLE r');
}
$node->stop;
done_testing();
