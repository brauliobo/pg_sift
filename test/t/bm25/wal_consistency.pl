# WAL-logged index changes are crash safe and replicate exactly:
#  - wal_consistency_checking = 'generic' on the primary makes every standby (and crash recovery) compare the
#    page it rebuilt from a Generic WAL record against the page the primary wrote, under a mixed workload of
#    inserts, updates, deletes, promotion, merge, VACUUM and REINDEX; a mismatch is a FATAL "inconsistent page"
#  - kill -9 of the primary under load, recovery, and the standby following it
#  - a pg_basebackup taken while the workload runs restores (alone, and as a standby that is then promoted)
#    to an index that sift.verify accepts and that agrees with the SQL reference
use strict;
use warnings FATAL => 'all';
use FindBin;
use lib "$ENV{SIFT_REPO}/test/t/lib";
use SiftTest;
use IPC::Run;
use PostgreSQL::Test::Cluster;
use Test::More;

my $secs = knob('SIFT_TAP_SECONDS', 12, 5);
my $transactions = knob('SIFT_WAL_TRANSACTIONS', 0, 50);
my $rows = knob('SIFT_WAL_ROWS', 20000, 3000);
my ($t, $idx) = ('wc', 'wc_idx');
my $sift = sift_am();

my $primary = sift_node('wc_primary', allows_streaming => 1);
$primary->append_conf('postgresql.conf', "wal_consistency_checking = 'generic'\nshared_buffers = 64MB");
$primary->start;
install_sift($primary);
load_corpus($primary, $t, $rows);
$primary->safe_psql('postgres', "CREATE SEQUENCE wc_ids START 100001; CREATE INDEX $idx ON $t USING sift (body) WITH (write_buffer_limit = 64)");

my $dir = $primary->basedir;
my %scripts = (
	update => [ 40, "\\set id random(1, $rows)\n\\set w random_zipfian(1, 100, 1.1)\n"
		  . "UPDATE $t SET body = 'w' || :w || ' rare upd ' || :id WHERE id = :id;\n" ],
	insert => [ 40, "\\set w random(1, 100)\nINSERT INTO $t VALUES (nextval('wc_ids'), 'w' || :w || ' w1 ins');\n" ],
	delete => [ 10, "\\set id random(1, $rows)\nDELETE FROM $t WHERE id = :id;\n" ],
	promote => [ 2, "SELECT sift.promote('$idx');\n" ],
	merge => [ 1, "SELECT sift.merge('$idx');\n" ],
	vacuum => [ 1, "VACUUM $t;\n" ],
	reindex => [ 1, "REINDEX INDEX $idx;\n" ]);

# Mixes the scripts of %scripts under the requested pgbench limit.
sub workload
{
	my ($node, @limit) = @_;
	my @cmd = ('pgbench', '-n', '-h', $node->host, '-p', $node->port, '-c', 4, '-j', 2, @limit);
	for my $name (sort keys %scripts)
	{
		my $file = "$dir/$name.sql";
		open(my $fh, '>', $file) or die $!;
		print $fh $scripts{$name}[1];
		close($fh);
		push @cmd, '-f', "$file\@$scripts{$name}[0]";
	}
	my ($out, $err) = ('', '');
	local $ENV{PGAPPNAME} = 'pgbench';
	my $h = IPC::Run::start([ @cmd, 'postgres' ], '>', \$out, '2>', \$err);
	return { handle => $h, out => \$out, err => \$err };
}

sub start_churn
{
	my ($node) = @_;
	my $lsn = $node->lsn('insert');
	my $running = workload($node, '-T', $secs);
	$node->poll_query_until('postgres', "SELECT pg_current_wal_insert_lsn() > '$lsn' AND EXISTS (SELECT 1 FROM pg_stat_activity WHERE application_name = 'pgbench')")
	  or die 'pgbench did not start writing';
	return $running;
}

sub healthy
{
	my ($node, $what) = @_;
	verify_agree($node, $sift, $t, $idx, $what);
}

sub rows
{
	my ($node) = @_;
	return $node->safe_psql('postgres', "SET enable_seqscan = off; SELECT count(*) || ':' || sum(id) FROM $t WHERE body @@> 'w1'");
}

my $no_inconsistency = qr/inconsistent page found|FATAL:\s+inconsistent/;

# phase 1: primary and hot standby under load with page consistency checking
# a slot keeps the WAL the standby has not received: after the primary's crash recovery its checkpoint removes the WAL before its redo point
# ("requested WAL segment has already been removed"). It reserves the WAL when it is created, before the backup: a checkpoint saves the
# position of a slot that reserves later, and a crash comes before the first one
$primary->safe_psql('postgres', "SELECT pg_create_physical_replication_slot('wc_standby', true)");
$primary->backup('base');
my $standby = PostgreSQL::Test::Cluster->new('wc_standby');
$standby->init_from_backup($primary, 'base', has_streaming => 1);
$standby->append_conf('postgresql.conf', "primary_slot_name = 'wc_standby'");
$standby->start;

# The standby is a segment behind when the primary crashes: it stops receiving, the primary moves on to the next segment and is killed. The
# checkpoint that ends its recovery removes the WAL before its redo point, so only the slot keeps the segment the standby needs. A checkpoint
# is what saves a slot's position, and none has run since it was created (the next comes after about five segments of the workload below,
# which a slow host does not reach before the crash of phase 2): the slot must hold the WAL from its creation, not from its first checkpoint.
$primary->wait_for_catchup($standby);
my $conninfo = $primary->connstr . ' application_name=wc_standby';
$standby->append_conf('postgresql.conf', "primary_conninfo = ''");
$standby->reload;
$standby->poll_query_until('postgres', 'SELECT count(*) = 0 FROM pg_stat_wal_receiver') or die 'the walreceiver did not stop';
$primary->safe_psql('postgres', "INSERT INTO $t VALUES (-2, 'w1 behind'); SELECT pg_switch_wal()");
kill9_wait($primary);
$primary->start;
$standby->append_conf('postgresql.conf', "primary_conninfo = '$conninfo'");
$standby->reload;
$primary->wait_for_catchup($standby);
is(rows($standby), rows($primary), 'a standby a segment behind a crashed primary follows its recovery');

$primary->safe_psql('postgres', 'CREATE EXTENSION pg_walinspect');
my $start_lsn = $primary->lsn('insert');
# the Generic records of the pgbench workload depend on how many statements a host runs in $secs seconds (199 in a quick run on a lab host, 96 on a loaded CI runner,
# whose few promotions and merges write most of them): a fixed batch of writes and one promotion make the count independent of the speed of the host
$primary->safe_psql('postgres', join('', map { "INSERT INTO $t VALUES (nextval('wc_ids'), 'w$_ w1 burst');\n" } 1 .. 200) . "SELECT sift.promote('$idx');");
my @limit = $transactions && !defined $ENV{SIFT_TAP_SECONDS} ? ('-t', $transactions) : ('-T', $secs);
my $w = workload($primary, @limit);
$w->{handle}->finish;
cmp_ok($primary->safe_psql('postgres', "SELECT coalesce(sum(count), 0) FROM pg_get_wal_stats(greatest('$start_lsn'::pg_lsn, pg_current_wal_lsn() - 33554432), pg_current_wal_lsn())"
	. q{ WHERE "resource_manager/record_type" LIKE 'Generic%'}), '>', 100, 'the workload wrote Generic WAL records');
note("pgbench: " . (${ $w->{out} } =~ s/\n/ /gr) . " " . ${ $w->{err} });
$primary->wait_for_catchup($standby);
ok(!$standby->log_contains($no_inconsistency), 'the standby found no inconsistent page replaying the workload');
healthy($primary, 'primary after the workload');
healthy($standby, 'standby after the workload');
is(rows($standby), rows($primary), 'standby returns the primary rows');

# phase 2: kill -9 of the primary while it works; recovery replays and re-checks the pages
my $log_offset = -s $primary->logfile;
$w = start_churn($primary);
kill9_wait($primary);
eval { $w->{handle}->finish };
$primary->start;
ok(!$primary->log_contains($no_inconsistency, $log_offset), 'crash recovery found no inconsistent page');
healthy($primary, 'primary after kill -9');
$primary->wait_for_catchup($standby);
ok(!$standby->log_contains($no_inconsistency), 'the standby found no inconsistent page after the primary crashed');
healthy($standby, 'standby after the primary crashed');
is(rows($standby), rows($primary), 'standby follows the recovered primary');
$standby->stop;
$primary->safe_psql('postgres', "SELECT pg_drop_replication_slot('wc_standby')");

# phase 3: a base backup taken while the workload runs; a slot keeps the WAL the copy needs after the backup
$primary->safe_psql('postgres', "SELECT pg_create_physical_replication_slot('copy_slot', true)");
$w = start_churn($primary);
$primary->backup('during');
$w->{handle}->finish;

my $alone = PostgreSQL::Test::Cluster->new('wc_restored');
$alone->init_from_backup($primary, 'during');
$alone->start;
healthy($alone, 'backup restored on its own');
$alone->stop;

my $copy = PostgreSQL::Test::Cluster->new('wc_copy');
$copy->init_from_backup($primary, 'during', has_streaming => 1);
$copy->append_conf('postgresql.conf', "primary_slot_name = 'copy_slot'");
$copy->start;
$primary->wait_for_catchup($copy);
healthy($copy, 'standby built from the backup');
is(rows($copy), rows($primary), 'standby built from the backup returns the primary rows');
$copy->promote;
$copy->safe_psql('postgres', "INSERT INTO $t VALUES (-1, 'w1 promoted'); SELECT sift.promote('$idx'); VACUUM $t");
healthy($copy, 'promoted standby after writes');
ok(!$copy->log_contains($no_inconsistency), 'no inconsistent page on the backup copy');
$copy->stop;

$primary->stop;
done_testing();
