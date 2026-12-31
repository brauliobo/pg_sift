# The first statement of a session reads the indexes of a sift_table several times and waits for their locks. A cancel at any of these waits is reported, and the
# session does not keep the table open without the columns that must not be updated in place: an UPDATE of the sort key moves the row, so a scan by sort key finds it.
use strict;
use warnings FATAL => 'all';
use lib "$ENV{SIFT_REPO}/test/t/lib";
use SiftTest;
use Test::More;

my $node = sift_node('tbl_cancel_first_read');
$node->append_conf('postgresql.conf', "shared_preload_libraries = 'pg_sift'\nsift.test_create_format1 = off\nautovacuum = off");
$node->start;
install_sift($node);
$node->safe_psql('postgres', $_) for "CREATE TABLE r (id int, k int, m int, v int) USING sift_table",
	"SELECT sift.table_set_option('r', 'key_order', 'k')", 'INSERT INTO r SELECT g, g, g % 50, 0 FROM generate_series(1, 20000) g',
	'CREATE TABLE member (m int, tag int, PRIMARY KEY (m, tag))', 'INSERT INTO member SELECT g, g % 3 FROM generate_series(0, 49) g',
	"CREATE INDEX r_scope ON r USING sift_scope (m) WITH (pairs = 'member(m, tag)')", 'CREATE INDEX r_id ON r (id)',
	'VACUUM ANALYZE r';

my %holder = map { $_ => $node->background_psql('postgres') } 'r_id', 'r_scope';
my %held;
sub hold { $held{$_[0]} = 1; $holder{$_[0]}->query_safe("BEGIN; ALTER INDEX $_[0] SET TABLESPACE pg_default") }
sub release { $holder{$_[0]}->query_safe('ROLLBACK') if delete $held{$_[0]} }

# Cancels the first statement of a new session at its wait number $n, with the lock of one index held after the other; false when it ends before that wait.
sub cancelled_at
{
	my ($n) = @_;
	my $reader = $node->background_psql('postgres', on_error_stop => 0);
	my $pid = $reader->query('SELECT pg_backend_pid()');
	my @order = map { $_ % 2 ? 'r_id' : 'r_scope' } 1 .. $n + 1;
	hold($order[0]);
	$reader->{stdin} .= "COPY r TO '/dev/null';\n";
	$reader->{run}->pump_nb;
	my $waits;
	for my $at (0 .. $n - 1) {
		$waits = 0;
		$node->poll_query_until('postgres',
			"SELECT EXISTS (SELECT FROM pg_locks WHERE pid = $pid AND NOT granted) OR state = 'idle' AND query LIKE 'COPY%' FROM pg_stat_activity WHERE pid = $pid")
		  or die 'the reader neither waits nor ends';
		$waits = $node->safe_psql('postgres', "SELECT count(*) FROM pg_locks WHERE pid = $pid AND NOT granted") or last;
		last if $at == $n - 1;
		hold($order[ $at + 1 ]);
		release($order[$at]);
	}
	$node->safe_psql('postgres', "SELECT pg_cancel_backend($pid)") if $waits;
	$node->poll_query_until('postgres', "SELECT state = 'idle' OR wait_event_type = 'Lock' FROM pg_stat_activity WHERE pid = $pid") if $waits;
	release($_) for keys %holder;
	$reader->query('SELECT 1');
	if ($waits) {
		like($reader->{stderr}, qr/canceling statement due to user request/, "wait $n: the cancel is reported");
		my $key = 1000000 + $n;
		$reader->query("UPDATE r SET k = $key WHERE id = $n");
		is($node->safe_psql('postgres', "SELECT id FROM r WHERE k = $key"), $n, "wait $n: the scan by sort key finds the row");
		is($node->safe_psql('postgres', "SELECT id FROM r WHERE k + 0 = $key"), $n, "wait $n: and so does the scan of all rows");
	}
	$reader->quit;
	return $waits;
}

my $n = 1;
$n++ while $n < 12 && cancelled_at($n);
cmp_ok($n, '>', 4, 'every pass over the indexes was cancelled once');
$_->quit for values %holder;
$node->stop;
done_testing();
