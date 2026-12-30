#!/usr/bin/env bash
# The cargo build of libsift_rs.a (scripts/build/rust.mk), shared across worktrees: rust.sh ROOT LIB cargo ARGS...
#   An entry is keyed by the content of ROOT/rust and the shared PostgreSQL layout, the toolchain, the flags and the cargo arguments, none of them naming ROOT: a tree
#   any worktree already built is copied, not compiled. SIFT_RUST_CACHE=0 always runs cargo. SIFT_RUST_CACHE_DIR (~/.cache/sift-rust) holds at most
#   SIFT_RUST_CACHE_MB (8192) MiB, the least recently used entries go first. SIFT_RUST_TOOLCHAIN=ID names the toolchain in the key instead of the versions of
#   rustc and cargo: CI links one archive (a C ABI static library) into jobs whose own toolchain differs from the one that built it.
#   In a git checkout with SIFT_OUT, the build directory records its owner and the stale build output beside it is pruned (scripts/build/tmpfs-reap.py --stale).
#   At most SIFT_RUST_BUILDS (10) cargo builds run at a time for a user of this machine, first come, first served across worktrees; 0 lifts the limit, CI and a
#   system without flock have none. A build beside another one also waits for 8 GiB of available memory, where /proc/meminfo tells. The lock is held while cargo runs, by this shell alone: a killed build releases it and no process of the build inherits it.
#   rust.sh --selftest
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)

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

roomy() {
	[[ -r $meminfo ]] || return 0
	awk '/^MemAvailable:/ { few = $2 < 8 * 1048576 } END { exit few }' "$meminfo"
}

claim() {
	local i
	for ((i = 0; i < builds; i++)); do
		# the first place is free of the memory check, so that a small machine still builds
		(( i == 0 )) || roomy || break
		exec 9>"$locks/build-$i.lock"
		! flock -n 9 || return 0
	done
	exec 9>&-
	return 1
}

# only the head of the queue looks for a free build
admit() {
	local meminfo=${SIFT_RUST_MEMINFO:-/proc/meminfo} builds=${SIFT_RUST_BUILDS:-10} locks=${XDG_CACHE_HOME:-$HOME/.cache}/sift-rust
	[[ $builds != 0 && -z ${CI:-} ]] && command -v flock >/dev/null || return 0
	mkdir -p "$locks"
	exec 8>"$locks/queue.lock"
	flock -n 8 && claim || {
		echo "rust-build: waiting for one of $builds builds (SIFT_RUST_BUILDS) and 8 GiB of memory" >&2
		flock 8
		until claim; do sleep 0.2 8>&-; done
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

build() {
	root=$(cd "$1" && pwd) lib=$2; shift 2
	prune_siblings
	# a package build sandbox has no writable home: it builds with cargo alone
	[[ -w ${HOME:-} ]] || exec "$@"
	[[ ${SIFT_RUST_CACHE:-1} != 0 ]] || { admit; "$@" 9>&-; return; }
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
	"$@" 9>&-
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
	export SIFT_RUST_CACHE_DIR=$t/cache XDG_CACHE_HOME=$t/xdg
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
	echo 'MemAvailable: 1000 kB' >"$t/meminfo"
	SIFT_RUST_BUILDS=2 SIFT_RUST_MEMINFO=$t/meminfo timeout 1 "$here/rust.sh" "$t" "$t/lib.a" touch "$t/crowded" 6>&- 2>/dev/null && { echo "rust-build: a second build started without memory" >&2; exit 1; }
	SIFT_RUST_BUILDS=2 SIFT_RUST_MEMINFO=$t/none "$here/rust.sh" "$t" "$t/lib.a" touch "$t/unknown" 6>&- 2>/dev/null
	[[ ! -e $t/crowded && -e $t/unknown ]] || { echo "rust-build: the memory check is wrong" >&2; exit 1; }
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
	mkdir -p "$ws/scripts" "$ws/postgres" "$ws/rust/.cargo" "$ws/rust/crates/sift-ffi/src" "$ws/rust/crates/deep/src/a/b/c"
	cp -R "$here" "$ws/scripts/build"
	cp "$repo/rust/.cargo/config.toml" "$ws/rust/.cargo/"
	{
		printf '[workspace]\nresolver = "3"\nmembers = ["crates/deep", "crates/sift-ffi"]\n'
		awk '/^\[/ { on = /^\[profile\.[a-z-]+\]/ } on' "$repo/rust/Cargo.toml"
	} >"$ws/rust/Cargo.toml"
	printf '[package]\nname = "deep"\nversion = "0.0.0"\nedition = "2024"\n' >"$ws/rust/crates/deep/Cargo.toml"
	printf '[package]\nname = "sift-ffi"\nversion = "0.0.0"\nedition = "2024"\n[lib]\nname = "sift_rs"\ncrate-type = ["staticlib"]\n[features]\nhost-pg = []\n[dependencies]\ndeep = { path = "../deep" }\n' >"$ws/rust/crates/sift-ffi/Cargo.toml"
	echo 'pub mod a { pub mod b { pub mod c { pub mod leaf; } } }' >"$ws/rust/crates/deep/src/lib.rs"
	printf '#[unsafe(no_mangle)]\npub extern "C" fn sift_value() -> i32 {\n    deep::a::b::c::leaf::value()\n}\n' >"$ws/rust/crates/sift-ffi/src/lib.rs"
	printf 'include scripts/build/flags.mk\nSIFT_RUST_HOST_FEATURE := host-pg\ninclude scripts/build/rust.mk\nrust-lib: $(SIFT_RS_LIB)\nFORCE:\n' >"$ws/Makefile"
	printf '#include <stdio.h>\nint sift_value(void);\nint main(void) { return printf("%%d", sift_value()) < 0; }\n' >"$ws/main.c"
	(cd "$ws/rust" && cargo generate-lockfile --offline --quiet)
	for value in 1 2; do
		printf '#[inline(never)]\npub fn value() -> i32 {\n    %s\n}\n' "$value" >"$ws/rust/crates/deep/src/a/b/c/leaf.rs"
		make -C "$ws" rust-lib >"$ws/log" 2>&1 && (cd "$ws/rust" && cargo build --offline) >>"$ws/log" 2>&1 || { cat "$ws/log" >&2; return 1; }
		for profile in sift-opt debug; do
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
