#!/usr/bin/env bash
# The clusters of scripts/pgtest.sh (start, regress, tap) run the library of this tree or refuse to start: with no library under SIFT_ROOT the servers would load another
# pg_sift through $libdir (an older system install), and a library of another commit is not the code under test. Stub pg_config, initdb, pg_ctl and prove; seconds, no server.
set -uo pipefail
REPO=$(cd "$(dirname "$0")/../.." && pwd)
TMP=$(mktemp -d); trap 'rm -rf "$TMP"' EXIT
mkdir -p "$TMP/bin"
cat >"$TMP/bin/pg_config" <<EOF
#!/bin/sh
case \$1 in --version) echo 'PostgreSQL 18.0' ;; --sharedir) echo /usr/share/pg ;; --pkglibdir) echo /usr/lib/pg ;; *) echo /usr ;; esac
EOF
for c in initdb prove; do printf '#!/bin/sh\necho %s >>"%s/ran"\nexit 1\n' "$c" "$TMP" >"$TMP/bin/$c"; done
chmod +x "$TMP/bin/"*
head=$(git -C "$REPO" rev-parse --short HEAD)
other=$(git -C "$REPO" rev-parse --short HEAD~1)
DLSUFFIX=.so; [[ $(uname) != Darwin ]] || DLSUFFIX=.dylib
lib=$TMP/root/usr/lib/pg/pg_sift$DLSUFFIX
fail=0

# library ID: a module whose magic block reports ID (empty: no library)
library() { rm -rf "$TMP/root"; [[ -z $1 ]] || { mkdir -p "${lib%/*}"; printf '\177ELF\0%s\0' "$1" >"$lib"; echo testing >"$TMP/root/.flavor"; }; }

# expect DESC RUNS MESSAGE CMD...: the stubbed server or prove ran (RUNS yes) or the command stopped first with MESSAGE in what it printed
expect() {
	local desc=$1 runs=$2 msg=$3 out; shift 3
	rm -f "$TMP/ran"; rm -rf "$TMP/c"
	out=$(env -u SIFT_INITDB_TEMPLATE PATH="$TMP/bin:$PATH" SIFT_TMP="$TMP/c" SIFT_ROOT="$TMP/root" SIFT_PORT=56990 SIFT_PORT_MAX=56999 "$REPO/scripts/pgtest.sh" "$@" 2>&1)
	if [[ $runs == yes ]]; then
		[[ -s $TMP/ran ]] && echo "ok: $desc" || { echo "FAIL: $desc: nothing ran"$'\n'"$out"; fail=1; }
	elif [[ -s $TMP/ran ]]; then echo "FAIL: $desc: $(<"$TMP/ran") ran on a library that is not this tree's"$'\n'"$out"; fail=1
	elif [[ $out != *"$msg"* ]]; then echo "FAIL: $desc: no '$msg' in"$'\n'"$out"; fail=1
	else echo "ok: $desc"; fi
}

library ''
expect 'start refuses a root with no library' no 'run scripts/pgtest.sh install' start
expect 'tap refuses a root with no library' no 'run scripts/pgtest.sh install' tap core/replication
library "6.0.0+$other"
expect 'start refuses the library of another commit' no "6.0.0+$other" start
expect 'tap refuses the library of another commit' no "6.0.0+$other" tap core/replication
library "6.0.0-3-gabc-dirty+$head"
expect 'start runs the library of this commit' yes '' start
expect 'tap runs the library of this commit' yes '' tap core/replication
library "4.1.0+$other"
SIFT_FOREIGN_ROOT=v4.1.0 expect 'start runs a release root that is named as one' yes '' start
exit $fail
