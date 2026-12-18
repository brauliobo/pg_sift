#!/usr/bin/env bash
# tap: pooled
# The shared tables of the server (col/dsmreg.c) are told apart by more than the size of their struct: two libraries whose struct has the same size and a
# different layout (a field moved into padding, another meaning for a field) must not share a table, and the tables of the libraries a server has seen must
# not pile up: a package upgrade without a restart, or a setting that sets the size, makes a table nobody maps any more.
# sift._test_dsm_layout(n, name, size) is the table `name` as the library of layout n asks for it; its result is stamp * 1000000 + calls.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 11
node_init ds 79
node_start ds || bail "start failed"
sql ds "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "extension failed"

layout() { sql ds "SELECT sift._test_dsm_layout($1, '$2', 4096)"; }
# the segments of the server of one size: a table of that size is one file of that size
segments() { find /dev/shm -maxdepth 1 -name 'PostgreSQL.*' -size +"$(($1 - 1))"c -size -"$(($1 + $2))"c 2>/dev/null | wc -l; }

entry() { sql ds "SELECT $1 FROM sift._test_dsm_entries() WHERE name = '$2'"; }
out=$(layout 1 lay_probe)
check "the first library makes the table" test "$out" == 1000001
first=$(entry handle lay_probe)
out=$(layout 2 lay_probe)
check "a library of another layout and the same size gets a table of its own" test "$out" == 2000001
out=$(layout 2 lay_probe)
check "and the backends of one layout share it" test "$out" == 2000002
out=$(sql ds "SELECT sift._test_dsm_alive($first)")
check "the table of the layout no backend maps any more is given back" test "$out" == f

# a library of the first layout still runs (its backend holds the table) while the second asks: neither loses its table to the other
sess_open ds lay_holder
sess_say lay_holder "\\set ON_ERROR_STOP 1"
sess_say lay_holder "SET application_name = 'lay_holder'; SELECT sift._test_dsm_layout(1, 'lay_live', 4096); \\echo @@held"
sess_wait lay_holder '^@@held$' 30 || bail "layout holder did not map lay_live: $(tail -10 "$(dir ds)/lay_holder.out")"
out=$(layout 2 lay_live)
check "a layout another backend still maps is kept when a second layout asks" test "$out" == 2000001
out=$(layout 1 lay_live)
check "and its backends find that table, not a new one" test "$out" == 1000002
sess_say lay_holder "SELECT sift._test_dsm_layout(1, 'lay_live', 4096);"
sess_close lay_holder || bail "layout holder failed"
check "the backend that held it kept it" test "$(tail -n 1 "$(dir ds)/lay_holder.out")" == 1000003

BASE=3000000
for i in $(seq 1 12); do sql ds "SELECT sift._test_dsm_layout($i, 'lay_leak', $((BASE + 64 * i)))" >/dev/null; done
out=$(entry count\(\*\) lay_leak)
check "the directory keeps one table of what 12 libraries asked in turn" test "$out" == 1
out=$(segments $BASE 1000)
check "tables of 12 libraries, one after the other, do not pile up (segments: $out)" test "$out" -le 2
BASE=3100000
for i in $(seq 1 12); do sql ds "SELECT sift._test_dsm_layout(1, 'lay_size', $((BASE + 64 * i)))" >/dev/null; done
out=$(segments $BASE 1000)
check "nor do the tables of 12 sizes of one setting (segments: $out)" test "$out" -le 2

# backends of two layouts that ask at once: each reads its own stamp, whatever the order
par=$(mktemp)
for k in 1 2 3 4 5 6; do
	(for i in $(seq 1 20); do echo "$(( (i + k) % 2 + 1 )) $(layout $(( (i + k) % 2 + 1 )) lay_par)"; done >"$par.$k") &
done
wait
out=$(cat "$par".* | awk '{ if (int($2 / 1000000) != $1) bad++ } END { print bad + 0 " " NR }')
rm -f "$par" "$par".*
check "backends of two layouts that ask at once read their own table" test "$out" == "0 120"
finish
