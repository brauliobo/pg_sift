#!/usr/bin/env bash
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
# The queue of the cargo builds of one user on one machine, shared by all worktrees: sourced by scripts/build/rust.sh, which calls admit before cargo and release after it.
#   At most SIFT_RUST_BUILDS (10) builds run at a time, in the order of arrival. 0 lifts the limit and the memory check; CI and a system without flock, /proc or bash 5 have neither.
#   SIFT_RUST_FIRST=FILE names checkouts, one on each line, that go first: at most three times in a row while others wait.
#   A build starts when the available memory covers its peak, what the running builds may still take and a reserve for everything else. The peak is learned for each kind of
#   job, because most builds find nearly everything compiled: of 74 builds half took less than 128 MB, a quarter over 1.7 GB and a tenth near 4.7 GB.
#   It must fit with what nine of ten builds of its kind stay under; the running ones count with their average. A head that waited two minutes
#   lets up to three builds with a smaller peak pass.
#   The place is a lock of the shell that runs cargo: a killed build releases it and no process of the build inherits it.
#   rust-queue.sh run CMD...   any other build in the same queue: cargo check, test or clippy, or a script that builds. cargo test holds its place while it compiles, not while
#                              the tests run; pgtest.sh other than install holds none; make and pgtest.sh install queue themselves in a checkout with this file
#                              A CARGO_TARGET_DIR outside the checkout belongs to the first worktree that builds in it; the build of another one stops. A script that sets
#                              CARGO_TARGET_DIR itself calls its cargo with rust-queue.sh run too: under a place that only checks the owner
#   rust-queue.sh --status     who runs and who waits
#   rust-queue.sh --selftest
reserve_mb=5120 patience=${SIFT_RUST_PATIENCE:-120}
proc=${SIFT_RUST_PROC:-/proc} builds=${SIFT_RUST_BUILDS:-10} locks=${XDG_CACHE_HOME:-${HOME:-}/.cache}/sift-rust
queue=$locks/queue

# edited ROOT LIB: cargo built LIB with these flags and profiles, and at most three crates changed since. Its output is a hard link; a copy from the archive cache is not
edited() {
	local lib=$2 newer
	[[ -n $(find "$lib" -links +1 2>/dev/null) ]] || return 1
	for newer in "$1/rust/Cargo.toml" "$1/rust/Cargo.lock" "$1/scripts/build/rust.mk" "${lib%/*/*}/.rs-flags-$(basename "${lib%/*}")"; do
		[[ ! $newer -nt $lib ]] || return 1
	done
	(( $(find "$1/rust/crates" -newer "$lib" \( -name '*.rs' -o -name Cargo.toml \) | sed "s|^$1/rust/crates/||; s|/.*||" | sort -u | wc -l) <= 3 ))
}

# the megabytes a build takes at its peak. Measured: 5.7 GiB for a full build, with six jobs and with four; 2.1 to 3.1 GiB after an edit in one crate, whatever depends on it
peak_mb() {
	if [[ -n ${1:-} ]] && edited "$1" "$2"; then echo 4096; return; fi
	local jobs=${CARGO_BUILD_JOBS:-$(nproc)}
	[[ ! ${MAKEFLAGS:-} =~ (^|\ )-j([0-9]+) ]] || jobs=${BASH_REMATCH[2]}
	if ((jobs <= 4)); then echo $((jobs * 1536)); elif ((jobs <= 6)); then echo 6144; else echo $(((jobs < 16 ? jobs : 16) * 1024)); fi
}

# learned_mb KIND MOST: what nine of ten of the last builds of a kind stayed under, and their average. While fewer than ten are known MOST, and 55% of it
learned_mb() {
	{ sort -n "$queue/peaks.$1" 2>/dev/null || :; } | awk -v most="$2" '
		{ peak[NR] = $1; sum += $1 }
		END { if (NR < 10) print most, int(most * 0.55); else { p = peak[int((NR * 9 + 9) / 10)]; print (p > 512 ? p : 512), int(sum / NR) } }'
}

# learn: keeps the highest memory of the build that ends, as the waiting ones have measured it, among the last 50 of its kind
learn() {
	[[ -n ${kind_of_place:-} && -s $queue/high.$$ ]] || return 0
	exec 8>"$queue/mutex"
	flock 8
	{ cat "$queue/peaks.$kind_of_place" 2>/dev/null || :; awk '{ print int($1) }' "$queue/high.$$"; } | tail -n 50 >"$queue/peaks.new"
	mv "$queue/peaks.new" "$queue/peaks.$kind_of_place"
	exec 8>&-
}

# born PID: the start time of a process, which tells it from a later one with the same number
born() {
	local stat
	{ read -r stat <"/proc/$1/stat"; } 2>/dev/null || return 1
	read -ra stat <<<"${stat##*) }"
	echo "${stat[19]}"
}

alive() { [[ $(born "$1") == "$2" ]]; }

# owed_mb PID:PEAK...: what running builds may still take. A build that reached 3.5 GiB and fell under 45% of its highest is past its large crates and counts 1 GiB
owed_mb() {
	cat "$proc"/[0-9]*/status 2>/dev/null | awk -v builds="$*" -v dir="$queue" '
		$1 == "Pid:" { pid = $2 } $1 == "PPid:" { parent[pid] = $2 } $1 == "RssAnon:" { held[pid] = $2 / 1024 }
		END {
			n = split(builds, build, " ")
			for (i = 1; i <= n; i++) { split(build[i], b, ":"); peak[b[1]] = b[2]; now[b[1]] = 0 }
			for (p in held) { for (q = p; q > 1 && !(q in peak); q = parent[q]); if (q in peak) now[q] += held[p] }
			for (q in peak) {
				high = 0; file = dir "/high." q
				if ((getline high < file) > 0) close(file)
				if (now[q] > high) { high = now[q]; print int(high) > file; close(file) }
				if (high >= 3584 && now[q] < high * 0.45) owed += 1024
				else if (peak[q] > now[q]) owed += peak[q] - now[q]
			}
			print int(owed)
		}'
}

# roomy PEAK OWED: a quarter of a small machine is enough
roomy() {
	awk -v owed="$2" -v need=$(($1 + reserve_mb)) '
		$1 == "MemTotal:" { quarter = $2 / 4096 } $1 == "MemAvailable:" { available = $2 / 1024 }
		END { exit !(available - owed >= (need < quarter ? need : quarter)) }' "$proc/meminfo"
}

# waiting CLASS: the live tickets of a class, the oldest first
waiting() {
	local ticket field
	for ticket in "$queue/wait.$1".*; do
		IFS=. read -ra field <<<"${ticket##*/}"
		if [[ -e $ticket ]]; then if alive "${field[3]}" "${field[4]}"; then echo "$ticket"; else rm -f "$ticket"; fi; fi
	done
}

# turn TICKET PEAK: the head of the queue, or a smaller build that may pass a head without memory
turn() {
	local first other head since peak passed
	first=$(waiting first | sed -n 1p) other=$(waiting other | sed -n 1p)
	[[ ! -s $queue/streak ]] || streak=$(<"$queue/streak")
	if [[ -n $first && ( -z $other || $streak -lt 3 ) ]]; then head=$first; else head=$other; fi
	[[ $head != "$1" ]] || return 0
	read -r since peak _ <"$head" && passed=$(($(wc -l <"$head") - 1)) || return 1
	((EPOCHSECONDS - since >= patience && $2 < peak && passed < 3)) && passing=$head
}

claim() {
	local i free= running= pid peak passing= streak=0
	exec 8>"$queue/mutex"
	flock 8
	turn "$ticket" "$mine" || return 1
	for ((i = 0; i < builds; i++)); do
		exec 9<>"$locks/build-$i.lock"
		if flock -n 9; then
			free=${free:-$i}
		else
			# a build of an older checkout records nothing: about half of it is still to come
			read -r pid peak <&9 || :
			running+=" ${pid:--$i}:${peak:-2048}"
		fi
	done
	exec 9>&-
	[[ -n $free ]] && roomy "$mine" "$(owed_mb $running)" || return 1
	exec 9<>"$locks/build-$free.lock"
	flock -n 9 || return 1
	echo "$$ $average" >"$locks/build-$free.lock"
	echo "$$ $EPOCHSECONDS $checkout $what" >"$queue/run.$free"
	rm -f "$queue/high.$$" "$ticket"
	[[ -z $passing ]] || echo passed >>"$passing"
	if [[ $class == first ]]; then streak=$((streak + 1)); else streak=0; fi
	echo "$streak" >"$queue/streak"
}

# admit ROOT LIB [PEAK COMMAND KIND]: returns when the build of LIB in the checkout ROOT, or COMMAND, may start, holding descriptor 9
admit() {
	[[ $builds != 0 && -z ${CI:-} && -r $proc/meminfo ]] || return 0
	local checkout=${1##*/} class=other mine average number=0 ticket told= what=${4:-}
	mine=${3:-$(peak_mb "$1" "${2:-}")}
	kind_of_place=${5:-lib}.$mine
	[[ ! -r ${SIFT_RUST_FIRST:-} ]] || ! grep -qxF -- "$checkout" "$SIFT_RUST_FIRST" || class=first
	mkdir -p "$queue"
	read -r mine average <<<"$(learned_mb "$kind_of_place" "$mine")"
	exec 8>"$queue/mutex"
	flock 8
	[[ ! -s $queue/number ]] || number=$(<"$queue/number")
	echo $((number + 1)) >"$queue/number"
	printf -v ticket '%s/wait.%s.%010d.%d.%s' "$queue" "$class" "$number" $$ "$(born $$)"
	echo "$EPOCHSECONDS $mine $checkout${what:+ $what}" >"$ticket"
	until claim; do
		exec 8>&- 9>&-
		[[ -n $told ]] || echo "rust-build: waiting for one of $builds builds and for memory (scripts/build/rust-queue.sh --status)" >&2
		told=1
		sleep "${SIFT_RUST_POLL:-1}"
	done
	exec 8>&-
}

release() { learn; rm -f "$queue/high.$$"; exec 9>&-; }

# own ROOT TARGET: cargo names our crates by their path inside the workspace and compares only the times of the files. In a target of two worktrees it takes the crates of one
# for those of the other, and a check passes or fails on the wrong sources
own() {
	local root target=$2 owner
	[[ -n $target && -z ${CI:-} && -e $1/rust/Cargo.toml ]] || return 0
	root=$(cd "$1" && pwd -P)
	mkdir -p "$target"
	target=$(cd "$target" && pwd -P)
	[[ $target/ != "$root"/* ]] || return 0
	owner=$target/.sift-worktree
	echo "$root" >"$owner.$$"
	ln "$owner.$$" "$owner" 2>/dev/null || :
	rm -f "$owner.$$"
	[[ $(<"$owner") == "$root" ]] || { echo "rust-build: $target holds the crates of $(<"$owner"), and cargo would mix them with those of $root: set another CARGO_TARGET_DIR, or delete this one" >&2; return 1; }
}

# what runs under a place is told that it has one: SIFT_RUST_BUILDS=0
run() {
	local root i jobs=0 peak=6144 kind=script status=0 what args=("$@") compile=("$@") tree='' target=${CARGO_TARGET_DIR:-}
	root=$(git rev-parse --show-toplevel 2>/dev/null || pwd)
	for ((i = 0; i < $#; i++)); do
		case ${args[i]} in
			CARGO_TARGET_DIR=* | --target-dir=*) target=${args[i]#*=} ;;
			--target-dir) target=${args[i + 1]:-} ;;
			--manifest-path) tree=$(git -C "$(dirname "${args[i + 1]:-.}")" rev-parse --show-toplevel 2>/dev/null) || : ;;
			--) break ;;
		esac
	done
	own "${tree:-$root}" "$target" || exit 1
	if [[ $builds == 0 || -n ${CI:-} ]] || ((BASH_VERSINFO[0] < 5)) || ! command -v flock >/dev/null; then exec "$@"; fi
	for ((i = 0; i < $#; i++)); do
		case ${args[i]##*/} in
			cargo) kind=cargo; break ;;
			make) kind=install; break ;;
			pgtest.sh) [[ ${args[i + 1]:-} == install ]] || exec "$@"; kind=install; break ;;
			bash|sh|zsh|*.sh) break ;;
		esac
	done
	[[ $kind != install || ! -e $root/scripts/build/rust-queue.sh ]] || exec "$@"
	[[ ! " $* " =~ \ -j\ ?([0-9]+)\  ]] || jobs=${BASH_REMATCH[1]}
	if [[ $kind == cargo ]]; then
		# measured: 2.3 GiB for a cold check and 3.1 GiB for tests, with two jobs
		((jobs >= 1 && jobs <= 4)) && peak=4096 || peak=8192
		[[ ${args[i + 1]:-} != +* ]] || i=$((i + 1))
		[[ ${args[i + 1]:-} != miri ]] || i=$((i + 1))
		if [[ ${args[i + 1]:-} == test && ! " $* " =~ \ --(no-run|doc|help)\  ]]; then kind=test compile=("${args[@]:0:i + 2}" --no-run "${args[@]:i + 2}"); fi
	elif [[ $kind == install ]] && edited "$root" "$root/rust/target/sift-opt/libsift_rs.a"; then
		peak=4096
	fi
	what=${*//$'\n'/ }
	admit "$root" '' "$peak" ": ${what:0:160}" "$kind"
	if [[ $kind == test ]]; then exec 5>&1 >&2; fi
	SIFT_RUST_BUILDS=0 "${compile[@]}" 9>&- || status=$?
	release
	[[ $kind == test && $status == 0 ]] || exit "$status"
	exec "$@" >&5 5>&-
}

status() {
	mkdir -p "$queue"
	local i pid peak owner since checkout what class ticket running= n=0
	for ((i = 0; i < builds; i++)); do
		[[ -e $locks/build-$i.lock ]] && ! flock -n "$locks/build-$i.lock" true || continue
		read -r pid peak <"$locks/build-$i.lock" || :
		# a build of an older checkout holds the place without a record: the one here is of an earlier build
		read -r owner since checkout what <"$queue/run.$i" && [[ $owner == "$pid" ]] || since= what= checkout='an older checkout'
		running+=" ${pid:--$i}:${peak:-2048}"
		echo "runs   ${since:+$((EPOCHSECONDS - since))s }$checkout, pid ${pid:--}, about ${peak:--} MB, may still take $(owed_mb "${pid:--$i}:${peak:-2048}") MB$what"
	done 2>/dev/null
	while IFS= read -r ticket; do
		read -r since peak checkout what <"$ticket"
		class=${ticket##*/wait.}
		echo "waits  $((n += 1)). $((EPOCHSECONDS - since))s $checkout (${class%%.*}), needs $((peak + reserve_mb)) MB beside them$what"
	done < <(waiting first; waiting other)
	awk -v owed="$(owed_mb $running)" '$1 == "MemAvailable:" { printf "memory %d MB available, %d MB still to be taken by the running builds\n", $2 / 1024, owed }' "$proc/meminfo"
}

own_selftest() {
	local name
	printf '#!/bin/sh\necho built\n' >"$t/bin/cargo"
	for name in a b; do git init -q "$t/$name" && mkdir -p "$t/$name/rust" && touch "$t/$name/rust/Cargo.toml"; done
	built() { # WANTED WORKTREE COMMAND...
		local want=$1 got; got=$(cd "$t/$2" && "$self" run "${@:3}" 2>&1) || :
		[[ $got == $want ]] || fail "$2: ${*:3}: $got, not $want"
	}
	local refused="rust-build: * holds the crates of */a,*"
	for name in 1 0; do
		export SIFT_RUST_BUILDS=$name
		CARGO_TARGET_DIR=$t/shared built built a cargo check -j4
		CARGO_TARGET_DIR=$t/shared built built a cargo check -j4
		CARGO_TARGET_DIR=$t/shared built "$refused" b cargo check -j4
		CARGO_TARGET_DIR=$t/shared built "$refused" b sh -c cargo
		CARGO_TARGET_DIR=$t/shared built built b cargo check -j4 --manifest-path ../a/rust/Cargo.toml
	done
	built "$refused" b env CARGO_TARGET_DIR="$t/shared" cargo check -j4
	built "$refused" b cargo check -j4 --target-dir ../shared
	built built b cargo check -j4 --target-dir "$t/other"
	CARGO_TARGET_DIR=rust/target built built b cargo check -j4
	[[ ! -e $t/b/rust/target/.sift-worktree ]] || fail "a target inside its checkout names an owner"
	rm -r "$t/shared"
	CARGO_TARGET_DIR=$t/shared built built b cargo check -j4
	for name in a b; do (CARGO_TARGET_DIR=$t/race own "$t/$name" "$t/race" 2>/dev/null && echo $name >>"$t/owners") & done
	wait
	[[ $(wc -l <"$t/owners") -eq 1 ]] || fail "two worktrees that start together both own a target"
}

# a command given to run: what holds a place, for how long and with which peak
run_selftest() {
	local tree=$t/lane place='flock -n "$XDG_CACHE_HOME/sift-rust/build-0.lock" true && place=free || place=held'
	export SIFT_RUST_BUILDS=1 PATH=$t/bin:$PATH
	mkdir -p "$t/bin" "$tree/scripts/build"
	git init -q "$tree"
	printf '#!/usr/bin/env bash\n%s\necho "$place cargo $*" >>"%s/calls"\n[[ $* != *broken* ]]\n' "$place" "$t" >"$t/bin/cargo"
	printf '#!/usr/bin/env bash\n%s\necho "$place ${0##*/} $* ${SIFT_RUST_BUILDS}" >>"%s/calls"\n' "$place" "$t" | tee "$tree/scripts/pgtest.sh" >"$t/bin/make"
	chmod +x "$t"/bin/* "$tree/scripts/pgtest.sh"
	calls() { # WANTED COMMAND...
		local want=$1; shift; : >"$t/calls"
		(cd "$tree" && timeout 20 "$self" run "$@" 2>/dev/null) || :
		[[ $(paste -sd'|' "$t/calls") == "$want" ]] || fail "run $*: $(paste -sd'|' "$t/calls"), not $want"
	}
	memory 60000
	calls 'held cargo check -j4 -p a' nice cargo check -j4 -p a
	calls 'held cargo +x test --no-run -p a -- --nocapture|free cargo +x test -p a -- --nocapture' cargo +x test -p a -- --nocapture
	calls 'held cargo +n miri test --no-run -p a|free cargo +n miri test -p a' cargo +n miri test -p a
	calls 'held cargo test --no-run broken' cargo test broken
	calls 'held cargo test --no-run -p a' cargo test --no-run -p a
	calls 'free pgtest.sh tap a 1' scripts/pgtest.sh tap a
	calls 'held pgtest.sh install 0' scripts/pgtest.sh install
	calls 'held make -j4 0' sh -c "'$self' run make -j4"
	touch "$tree/scripts/build/rust-queue.sh"
	calls 'free pgtest.sh install 1' scripts/pgtest.sh install
	calls 'free make -j4 1' make -j4
	! (cd "$tree" && "$self" run cargo check broken) || fail "run loses the status of its command"
	exec 6>"$locks/build-0.lock"; flock 6
	(cd "$tree" && exec "$self" run cargo check -j4 -p a 6>&-) 2>/dev/null &
	until (($(tickets) == 1)); do :; done
	"$self" --status 6>&- | grep "waits  1. .* lane (other), needs $((4096 + reserve_mb)) MB.*: cargo check -j4 -p a\$" >/dev/null || fail "a check does not wait with its own peak and command"
	exec 6>&-
	wait
}

selftest() (
	self=$(realpath "$0") t=$(mktemp -d); trap 'kill $(jobs -p) 2>/dev/null || :; rm -rf "$t"' EXIT
	export XDG_CACHE_HOME=$t SIFT_RUST_PROC=$t/proc SIFT_RUST_FIRST=$t/names SIFT_RUST_POLL=0.05 SIFT_RUST_PATIENCE=0 SIFT_RUST_BUILDS=1 CARGO_BUILD_JOBS=4
	unset CI MAKEFLAGS
	. "$self"
	mkdir -p "$proc/70" "$queue"
	fail() { echo "rust-queue: $*" >&2; exit 1; }
	memory() { printf 'MemTotal: 67108864 kB\nMemAvailable: %s kB\n' $(($1 * 1024)) >"$proc/new" && mv "$proc/new" "$proc/meminfo"; }
	job() { bash -c 'set -euo pipefail; . "$1"; admit "$2"; "${@:3}" 9>&-; release' _ "$self" "$@" 2>/dev/null; }
	mark() { job "$1" sh -c "echo $1 >>'$t/order'"; }
	tickets() { find "$queue" -name 'wait.*' -size +0 | wc -l; }
	order() { [[ $(tr '\n' ' ' <"$t/order") == "$1 " ]] || fail "$2: $(tr '\n' ' ' <"$t/order")"; rm "$t/order"; }
	free() { flock -n "$locks/build-0.lock" true || fail "$1"; }

	memory 60000
	printf '%s\n' f1 f2 f3 f4 f5 >"$t/names"
	exec 6>"$locks/build-0.lock"; flock 6
	n=0
	for name in o1 o2 f1 f2 f3 f4 f5; do mark $name 6>&- & n=$((n + 1)); until (($(tickets) == n)); do :; done; done
	CI=1 job ci true || fail "CI waits for a build"
	[[ ! -e $t/order ]] || fail "a build ran above the limit"
	exec 6>&-
	wait
	order 'f1 f2 f3 o1 f4 f5 o2' 'the first checkouts do not go first, three at most in a row'

	job left sh -c "sleep 60 >/dev/null 2>&1 & echo \$! >'$t/left'"
	free "a process left behind keeps the place"
	kill "$(<"$t/left")"
	job killed sh -c "echo \$PPID \$\$ >'$t/killed'; exec sleep 60" &
	until [[ -s $t/killed ]]; do :; done
	read -r shell child <"$t/killed"
	{ kill -9 "$shell"; wait $!; } 2>/dev/null || :
	free "a killed build keeps its place"
	kill "$child"

	# beside a build with a peak of 6000 MiB that holds 1000
	exec 6<>"$locks/build-0.lock"; flock 6; echo '70 6000' >"$locks/build-0.lock"
	printf 'Pid: 70\nPPid: 1\nRssAnon: 1024000 kB\n' >"$proc/70/status"
	export SIFT_RUST_BUILDS=2
	for case in 5000:0 1024:4000; do
		echo "${case#*:}" >"$queue/high.70"
		memory $((${case%:*} + 6144 + reserve_mb - 1))
		mark tight 6>&- &
		sleep 0.5
		[[ ! -e $t/order ]] || fail "a build does not leave the ${case%:*} MiB a running one may still take"
		memory $((${case%:*} + 6144 + reserve_mb))
		wait $!
		order tight 'a build that fits does not start'
	done
	exec 6>&-

	memory $((1536 + reserve_mb))
	CARGO_BUILD_JOBS=8 mark large &
	until (($(tickets) == 1)); do :; done
	for name in s1 s2 s3 s4; do CARGO_BUILD_JOBS=1 mark $name & until [[ -e $t/order && $(<"$t/order") == *$name* || $name == s4 ]]; do :; done; done
	sleep 0.5
	[[ $(tail -n 1 "$t/order") == s3 ]] || fail "small builds pass a large one without an end"
	memory 60000
	wait
	order 's1 s2 s3 large s4' 'a small build does not pass a large one that has no memory'
	job learns bash -c "echo 700.5 >'$queue/high.'\$PPID"
	[[ $(<"$queue/peaks.lib.6144") == 700 ]] || fail "a build that ends does not leave its peak: $(cat "$queue"/peaks.*)"
	printf '%s\n' 900 800 100 600 500 400 300 200 >>"$queue/peaks.lib.6144"
	[[ $(learned_mb lib.6144 6144) == "6144 3379" ]] || fail "nine builds are enough to learn a peak"
	echo 5000 >>"$queue/peaks.lib.6144"
	[[ $(learned_mb lib.6144 6144) == "900 950" ]] || fail "not the peak that nine of ten builds stay under and the average: $(learned_mb lib.6144 6144)"
	memory $((900 + reserve_mb - 1))
	mark learned &
	sleep 0.5
	[[ ! -e $t/order ]] || fail "a build starts without its learned peak"
	memory $((900 + reserve_mb))
	wait $!
	order learned 'a build waits for more than its learned peak'
	memory 60000
	rm "$queue"/peaks.*
	mkdir -p "$t/tree/rust/target/sift-opt" "$t"/tree/rust/crates/{a,b,c,d}/src
	lib=$t/tree/rust/target/sift-opt/libsift_rs.a
	touch -d '1 hour ago' "$t"/tree/rust/{Cargo.toml,crates/{a,b,c,d}/src/lib.rs}
	touch "$lib"
	[[ $(peak_mb "$t/tree" "$lib") == 6144 ]] || fail "a copied library passes for one cargo built here"
	ln "$lib" "$t/link"
	touch -d '1 minute' "$t"/tree/rust/crates/{a,b,c}/src/lib.rs
	[[ $(peak_mb "$t/tree" "$lib") == 4096 ]] || fail "an edit in three crates counts as a full build"
	touch -d '1 minute' "$t/tree/rust/crates/d/src/lib.rs"
	[[ $(peak_mb "$t/tree" "$lib") == 6144 ]] || fail "an edit in four crates counts as a small one"

	exec 6<>"$locks/build-0.lock"; flock 6
	echo '70 6000' >"$locks/build-0.lock"; echo '71 1 stale' >"$queue/run.0"
	"$self" --status >"$t/status" 6>&-
	grep -q '^runs   an older checkout, pid 70, about 6000 MB' "$t/status" && grep -q '^memory 60000 MB available' "$t/status" || fail "the status is wrong: $(<"$t/status")"
	exec 6>&-
	run_selftest
	own_selftest
	echo "rust-queue selftest: ok"
)

if ! (return 0 2>/dev/null); then
	set -euo pipefail
	if [[ ${1:-} == run && $# -gt 1 ]]; then run "${@:2}"; exit; fi
	case ${1:-} in
		--status) status ;;
		--selftest) if command -v flock >/dev/null && [[ -r /proc/self/stat ]]; then selftest; else echo "rust-queue selftest: skipped without flock and /proc"; fi ;;
		*) echo "usage: rust-queue.sh run CMD... | --status | --selftest" >&2; exit 2 ;;
	esac
fi
