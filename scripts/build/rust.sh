#!/usr/bin/env bash
# The cargo build of libsift_rs.a (scripts/build/rust.mk), shared across worktrees: rust.sh ROOT LIB cargo ARGS...
#   An entry is keyed by the content of ROOT/rust and the shared PostgreSQL layout, the toolchain, the flags and the cargo arguments, none of them naming ROOT: a tree
#   any worktree already built is copied, not compiled. SIFT_RUST_CACHE=0 always runs cargo. SIFT_RUST_CACHE_DIR (~/.cache/sift-rust) holds at most
#   SIFT_RUST_CACHE_MB (8192) MiB, the least recently used entries go first. SIFT_RUST_TOOLCHAIN=ID names the toolchain in the key instead of the versions of
#   rustc and cargo: CI links one archive (a C ABI static library) into jobs whose own toolchain differs from the one that built it.
#   In a git checkout with SIFT_OUT, the build directory records its owner and the stale build output beside it is pruned (scripts/build/tmpfs-reap.py --stale).
#   At most SIFT_RUST_BUILDS (10) cargo builds run at a time for a user of this machine, first come, first served across worktrees; 0 lifts the limit, CI and a
#   system without flock have none. A build also waits until the available memory covers its peak and what the running builds may still take, where /proc/meminfo tells. The lock is held while cargo runs, by this shell alone: a killed build releases it and no process of the build inherits it.
#   rust.sh --selftest
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
reserve_mb=6144

key() {
	{
		if [[ -n ${SIFT_RUST_TOOLCHAIN:-} ]]; then echo "$SIFT_RUST_TOOLCHAIN"; else (cd "$root/rust" && "${RUSTC:-rustc}" -vV && "$1" -V); fi
		printf '%s\n' "$@"
		env | grep -E '^(RUSTFLAGS|CARGO_ENCODED_RUSTFLAGS|CARGO_INCREMENTAL|CARGO_PROFILE_|CARGO_BUILD_(RUSTFLAGS|TARGET)|RUSTC)' | LC_ALL=C sort || :
		[[ -f "$root/postgres/pg_sys_layout.inc" ]] && "$here/sha256.sh" "$root/postgres/pg_sys_layout.inc"
		(cd "$root/rust" && find . -path ./target -prune -o -type f -print0 | LC_ALL=C sort -z | xargs -0 "$here/sha256.sh")
	} | sed "s|$root|.|g" | "$here/sha256.sh" | cut -c1-32
}

trim() {
	local kb total=0 entry
	find "$cache" -name '*.tmp' -mmin +60 -delete
	while IFS= read -r entry; do
		kb=$(( $(wc -c <"$entry") / 1024 + 1 ))
		(( (total += kb) <= ${SIFT_RUST_CACHE_MB:-8192} * 1024 )) || rm -f "$entry"
	done < <(ls -t "$cache"/*.a 2>/dev/null)
}

# at most once an hour for each directory of builds
prune_siblings() {
	[[ -n ${SIFT_OUT:-} && -e $root/.git && ! -e $SIFT_OUT/.git ]] || return 0
	local parent; parent=$(dirname "$SIFT_OUT")
	[[ -w $parent ]] || return 0
	mkdir -p "$SIFT_OUT" && printf %s "$root" >"$SIFT_OUT/.sift-checkout"
	[[ -z $(find "$parent/.sift-pruned" -mmin -60 2>/dev/null) ]] || return 0
	touch "$parent/.sift-pruned"
	python3 -I "$here/tmpfs-reap.py" --stale "$parent"
}

# the megabytes a build takes at its peak: 5.5 GiB were measured with six jobs and four large crates at once, up to 2 GiB each
peak_mb() {
	local jobs=${CARGO_BUILD_JOBS:-$(nproc)}
	[[ ! ${MAKEFLAGS:-} =~ (^|\ )-j([0-9]+) ]] || jobs=${BASH_REMATCH[2]}
	if ((jobs <= 4)); then echo $((jobs * 1536)); elif ((jobs <= 6)); then echo 6144; else echo $(((jobs < 16 ? jobs : 16) * 1024)); fi
}

# owed_mb PID:PEAK...: what running builds may still take, their peaks less what each process and its descendants hold now
owed_mb() {
	cat "$proc"/[0-9]*/status 2>/dev/null | awk -v builds="$*" '
		$1 == "Pid:" { pid = $2; } $1 == "PPid:" { parent[pid] = $2 } $1 == "RssAnon:" { held[pid] = $2 / 1024 }
		END {
			n = split(builds, build, " ")
			for (i = 1; i <= n; i++) { split(build[i], b, ":"); left[b[1]] = b[2] }
			for (p in held) { for (q = p; q > 1 && !(q in left); q = parent[q]); if (q in left) left[q] -= held[p] }
			for (q in left) if (left[q] > 0) owed += left[q]
			print int(owed)
		}'
}

# roomy OWED: what is available covers what the running builds may still take, the peak of this one and a reserve for everything else; a quarter of a small machine is enough
roomy() {
	[[ -r $proc/meminfo ]] || return 0
	awk -v owed="$1" -v need=$(($(peak_mb) + reserve_mb)) '
		$1 == "MemTotal:" { quarter = $2 / 4096 } $1 == "MemAvailable:" { available = $2 / 1024 }
		END { exit !(available - owed >= (need < quarter ? need : quarter)) }' "$proc/meminfo"
}

claim() {
	local i free= running= pid peak
	for ((i = 0; i < builds; i++)); do
		exec 9<>"$locks/build-$i.lock"
		if flock -n 9; then
			free=${free:-$i}
		else
			# a build of a checkout from before the record: about half of it is still to come
			read -r pid peak <&9 || :
			running+=" ${pid:--$i}:${peak:-2048}"
		fi
	done
	exec 9>&-
	[[ -n $free ]] && roomy "$(owed_mb $running)" || return 1
	exec 9<>"$locks/build-$free.lock"
	flock -n 9 || return 1
	echo "$$ $(peak_mb)" >"$locks/build-$free.lock"
}

# only the head of the queue looks for a free build
admit() {
	local proc=${SIFT_RUST_PROC:-/proc} builds=${SIFT_RUST_BUILDS:-10} locks=${XDG_CACHE_HOME:-$HOME/.cache}/sift-rust
	[[ $builds != 0 && -z ${CI:-} ]] && command -v flock >/dev/null || return 0
	mkdir -p "$locks"
	exec 8>"$locks/queue.lock"
	flock -n 8 && claim || {
		echo "rust-build: waiting for one of $builds builds (SIFT_RUST_BUILDS) and for memory" >&2
		flock 8
		until claim; do sleep 0.5 8>&-; done
	}
	exec 8>&-
}

serve() {
	[[ -f $entry ]] || return 1
	echo "rust-build: $lib from $entry"
	# renamed into place: cargo's own artifact is a hard link of LIB and must not be written through
	cp "$entry" "$lib.tmp" && mv "$lib.tmp" "$lib"
	touch "$entry"
}

compile() {
	mkdir -p "$(dirname "$lib")"
	if [[ -x $here/seed.sh && $(cd "$(dirname "$lib")/.." && pwd) == "$root/rust/target" ]]; then
		"$here/seed.sh" 9>&- || echo "rust-build: no seed, cargo compiles everything" >&2
	fi
	"$@" 9>&-
}

build() {
	root=$(cd "$1" && pwd) lib=$2; shift 2
	prune_siblings
	# a package build sandbox has no writable home: it builds with cargo alone
	[[ -w ${HOME:-} ]] || exec "$@"
	[[ ${SIFT_RUST_CACHE:-1} != 0 ]] || { admit; compile "$@"; return; }
	cache=${SIFT_RUST_CACHE_DIR:-${XDG_CACHE_HOME:-$HOME/.cache}/sift-rust}
	mkdir -p "$cache" "$(dirname "$lib")"
	local key entry stamp
	key=$(key "$@") entry=$cache/$key.a
	! serve || return 0
	admit
	# meanwhile the sources may have changed, or another worktree built the same tree
	key=$(key "$@") entry=$cache/$key.a
	! serve || return 0
	stamp=$cache/$$.tmp
	compile "$@"
	exec 9>&-
	# stored whenever cargo leaves the archive in place (including hardlinked reuse with an older mtime) and no source changed meanwhile
	if [[ -f $lib && $(key "$@") == "$key" ]]; then
		cp "$lib" "$stamp" && mv "$stamp" "$entry"
		trim
	fi
	rm -f "$stamp"
}

selftest() {
	local t; t=$(mktemp -d); trap "rm -rf '$t'" EXIT
	export SIFT_RUST_CACHE_DIR=$t/cache XDG_CACHE_HOME=$t/xdg SIFT_RUST_PROC=$t/none
	unset SIFT_OUT SIFT_RUST_CACHE SIFT_RUST_TOOLCHAIN SIFT_RUST_BUILDS
	printf '#!/bin/sh\n[ "$1" = -V ] && exec echo fake 1\necho run >>"%s/runs"\ncat "$2/rust/a.rs" >"$2/lib.a"\n' "$t" >"$t/cargo"
	chmod +x "$t/cargo"
	local wt
	for wt in one two; do
		mkdir -p "$t/$wt/rust" "$t/$wt/postgres"
		echo v1 >"$t/$wt/rust/a.rs"
		echo layout >"$t/$wt/postgres/pg_sys_layout.inc"
		"$0" "$t/$wt" "$t/$wt/lib.a" "$t/cargo" build "$t/$wt" >/dev/null
	done
	[[ $(wc -l <"$t/runs") -eq 1 && $(<"$t/two/lib.a") == v1 ]] || { echo "rust-build: an equal tree of another path was not served from the cache" >&2; return 1; }
	export SIFT_RUST_TOOLCHAIN=pinned
	"$0" "$t/one" "$t/one/lib.a" "$t/cargo" build "$t/one" >/dev/null
	cp "$t/cargo" "$t/cargo.first" && printf '#!/bin/sh\nexit 1\n' >"$t/cargo"
	"$0" "$t/two" "$t/two/lib.a" "$t/cargo" build "$t/two" >/dev/null || { echo "rust-build: a pinned toolchain did not share the entry" >&2; return 1; }
	mv "$t/cargo.first" "$t/cargo" && unset SIFT_RUST_TOOLCHAIN
	echo v2 >"$t/two/rust/a.rs"
	"$0" "$t/two" "$t/two/lib.a" "$t/cargo" build "$t/two" >/dev/null
	[[ $(wc -l <"$t/runs") -eq 3 && $(<"$t/two/lib.a") == v2 ]] || { echo "rust-build: a changed source was served from the cache" >&2; return 1; }
	echo changed >"$t/one/postgres/pg_sys_layout.inc"
	SIFT_RUST_CACHE_MB=0 "$0" "$t/one" "$t/one/lib.a" "$t/cargo" build "$t/one" >/dev/null
	[[ $(wc -l <"$t/runs") -eq 4 ]] || { echo "rust-build: a changed layout was served from the cache" >&2; return 1; }
	[[ -z $(find "$t/cache" -name '*.a') ]] || { echo "rust-build: the cache was not trimmed to its size" >&2; return 1; }
	# an archive cargo hardlinked from target/ keeps its earlier mtime; it still populates an empty cache
	printf '#!/bin/sh\n[ "$1" = -V ] && exec echo fake 1\ncat "$2/rust/a.rs" >"$2/lib.a"\ntouch -t 202001010000 "$2/lib.a"\n' >"$t/cargo"
	chmod +x "$t/cargo"
	"$0" "$t/one" "$t/one/lib.a" "$t/cargo" build "$t/one" >/dev/null
	[[ -n $(find "$t/cache" -name '*.a') ]] || { echo "rust-build: an older-mtime archive was not cached" >&2; return 1; }
	! command -v flock >/dev/null || [[ ! -r /proc/locks ]] || queue_selftest "$t/queue"
	incremental_selftest "$t/incremental"
	echo "rust-build selftest: ok"
}

# one build at a time in the order of arrival; a killed build and one that leaves a process behind release their place
queue_selftest() (
	t=$1 locks=$XDG_CACHE_HOME/sift-rust
	mkdir -p "$t/rust" "$locks"
	unset CI
	export SIFT_RUST_CACHE=0 SIFT_RUST_BUILDS=1
	exec 6>"$locks/build-0.lock" 7>"$locks/queue.lock"
	flock 6; flock 7
	for i in 1 2 3 4; do
		"$here/rust.sh" "$t" "$t/lib.a" sh -c "echo $i >>'$t/order'" 6>&- 7>&- 2>/dev/null &
		until (( $(grep -c -- "-> FLOCK.*:$(ls -i "$locks/queue.lock" | awk '{ print $1 }') " /proc/locks) == i )); do :; done
	done
	exec 7>&-
	CI=1 "$here/rust.sh" "$t" "$t/lib.a" true || { echo "rust-build: CI waits for a build" >&2; exit 1; }
	[[ ! -e $t/order ]] || { echo "rust-build: a build ran above the limit" >&2; exit 1; }
	exec 6>&-
	wait
	[[ $(tr -d '\n' <"$t/order") == 1234 ]] || { echo "rust-build: not first come, first served: $(tr '\n' ' ' <"$t/order")" >&2; exit 1; }
	exec 6>"$locks/build-0.lock"; flock 6
	# beside a build with a peak of 5000 MiB whose child holds 1000: the 4000 it may still take, the peak of this one and the reserve
	export SIFT_RUST_BUILDS=2 SIFT_RUST_PROC=$t/proc CARGO_BUILD_JOBS=4
	unset MAKEFLAGS
	mkdir -p "$t/proc/70" "$t/proc/71" "$t/proc/72"
	printf 'Pid: 70\nPPid: 1\nRssAnon: 0 kB\n' >"$t/proc/70/status"
	printf 'Pid: 71\nPPid: 70\nRssAnon: 1024000 kB\n' >"$t/proc/71/status"
	printf 'Pid: 72\nPPid: 1\nRssAnon: 9999999 kB\n' >"$t/proc/72/status"
	echo "70 5000" >"$locks/build-0.lock"
	for spare in -1 1; do
		printf 'MemTotal: 67108864 kB\nMemAvailable: %s kB\n' $(((4000 + $(peak_mb) + reserve_mb + spare) * 1024)) >"$t/proc/meminfo"
		timeout 2 "$here/rust.sh" "$t" "$t/lib.a" touch "$t/spare$spare" 6>&- 2>/dev/null || :
	done
	[[ ! -e $t/spare-1 && -e $t/spare1 ]] || { echo "rust-build: a build does not leave room for the growth of a running one" >&2; exit 1; }
	SIFT_RUST_PROC=$t/none "$here/rust.sh" "$t" "$t/lib.a" touch "$t/unknown" 6>&- 2>/dev/null
	[[ -e $t/unknown ]] || { echo "rust-build: unknown memory stops a build" >&2; exit 1; }
	export SIFT_RUST_BUILDS=1 SIFT_RUST_PROC=$t/none
	exec 6>&-
	"$here/rust.sh" "$t" "$t/lib.a" sh -c "sleep 60 >/dev/null 2>&1 & echo \$! >'$t/left'"
	flock -n "$locks/build-0.lock" true || { echo "rust-build: a process left behind keeps the build" >&2; exit 1; }
	kill "$(<"$t/left")"
	"$here/rust.sh" "$t" "$t/lib.a" sh -c "echo \$\$ >'$t/child'; exec sleep 60" &
	until [[ -s $t/child ]]; do :; done
	kill -9 $!
	wait $! 2>/dev/null || :
	flock -n "$locks/build-0.lock" true || { echo "rust-build: a killed build keeps its place" >&2; exit 1; }
	kill "$(<"$t/child")"
)

# the shipped rules and profiles on a workspace of two crates, without a build variable: make and cargo build incrementally and an edit deep in a crate reaches the library
incremental_selftest() {
	local ws=$1 repo lib value profile
	unset CI CARGO_INCREMENTAL RUSTC_WRAPPER RUSTFLAGS CARGO_TARGET_DIR MAKEFLAGS SIFT_LTO SIFT_HARDEN
	repo=$(cd "$here/../.." && pwd)
	mkdir -p "$ws/scripts" "$ws/postgres" "$ws/rust/crates/sift-ffi/src" "$ws/rust/crates/deep/src/a/b/c"
	cp -R "$here" "$ws/scripts/build"
	cp -R "$repo/.cargo" "$ws/"
	{
		printf '[workspace]\nresolver = "3"\nmembers = ["crates/deep", "crates/sift-ffi"]\n'
		awk '/^\[/ { on = /^\[profile\.[a-z-]+\]/ } on' "$repo/rust/Cargo.toml"
	} >"$ws/rust/Cargo.toml"
	printf '[package]\nname = "deep"\nversion = "0.0.0"\nedition = "2024"\n' >"$ws/rust/crates/deep/Cargo.toml"
	printf '[package]\nname = "sift-ffi"\nversion = "0.0.0"\nedition = "2024"\n[lib]\nname = "sift_rs"\ncrate-type = ["staticlib"]\n[dependencies]\ndeep = { path = "../deep" }\n[features]\n' >"$ws/rust/crates/sift-ffi/Cargo.toml"
	awk '/^\[/ { on = $0 == "[features]"; next } on && $2 == "=" { print $1 " = []" }' "$repo/rust/crates/sift-ffi/Cargo.toml" >>"$ws/rust/crates/sift-ffi/Cargo.toml"
	echo 'pub mod a { pub mod b { pub mod c { pub mod leaf; } } }' >"$ws/rust/crates/deep/src/lib.rs"
	printf '#[unsafe(no_mangle)]\npub extern "C" fn sift_value() -> i32 {\n    deep::a::b::c::leaf::value()\n}\n' >"$ws/rust/crates/sift-ffi/src/lib.rs"
	printf 'include scripts/build/flags.mk\nSIFT_RUST_HOST_FEATURE := host-pg\ninclude scripts/build/rust.mk\nrust-lib: $(SIFT_RS_LIB)\nFORCE:\n' >"$ws/Makefile"
	printf '#include <stdio.h>\nint sift_value(void);\nint main(void) { return printf("%%d", sift_value()) < 0; }\n' >"$ws/main.c"
	(cd "$ws/rust" && cargo generate-lockfile --offline --quiet)
	for value in 1 2; do
		printf '#[inline(never)]\npub fn value() -> i32 {\n    %s\n}\n' "$value" >"$ws/rust/crates/deep/src/a/b/c/leaf.rs"
		make -C "$ws" SIFT_TESTING=1 rust-lib >"$ws/log" 2>&1 && make -C "$ws" SIFT_TESTING= rust-lib >>"$ws/log" 2>&1 && (cd "$ws/rust" && cargo build --offline) >>"$ws/log" 2>&1 || { cat "$ws/log" >&2; return 1; }
		for profile in sift-opt sift-bench debug; do
			lib=$ws/rust/target/$profile/libsift_rs.a
			"${CC:-cc}" "$ws/main.c" "$lib" -lpthread -ldl -lm -o "$ws/main"
			[[ $("$ws/main") == "$value" ]] || { echo "rust-build: an edit deep in a crate did not reach the $profile library" >&2; return 1; }
			compgen -G "$ws/rust/target/$profile/incremental/deep-*" >/dev/null || { echo "rust-build: a $profile build without variables is not incremental" >&2; return 1; }
		done
	done
}

case ${1:-} in
	--selftest) selftest ;;
	*) build "$@" ;;
esac
