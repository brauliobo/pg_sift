#!/usr/bin/env bash
# The cargo build of libsift_rs.a (scripts/build/rust.mk), shared across worktrees: rust.sh ROOT LIB cargo ARGS...
#   An entry is keyed by the content of ROOT/rust and the shared PostgreSQL layout, the toolchain, the flags and the cargo arguments, none of them naming ROOT: a tree
#   any worktree already built is copied, not compiled. SIFT_RUST_CACHE=0 always runs cargo. SIFT_RUST_CACHE_DIR (~/.cache/sift-rust) holds at most
#   SIFT_RUST_CACHE_MB (8192) MiB, the least recently used entries go first. SIFT_RUST_TOOLCHAIN=ID names the toolchain in the key instead of the versions of
#   rustc and cargo: CI links one archive (a C ABI static library) into jobs whose own toolchain differs from the one that built it.
#   In a git checkout with SIFT_OUT, the build directory records its owner and the stale build output beside it is pruned (scripts/build/tmpfs-reap.py --stale).
#   A CARGO_TARGET_DIR outside ROOT serves one worktree. Builds of one machine wait for their turn and for memory: scripts/build/rust-queue.sh.
#   rust.sh --selftest
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
admit() { :; }
release() { :; }
own() { :; }
# without flock or bash 5 (macOS) a build starts at once
# shellcheck source=scripts/build/rust-queue.sh
((BASH_VERSINFO[0] < 5)) || ! command -v flock >/dev/null || . "$here/rust-queue.sh"

key() {
	{
		if [[ -n ${SIFT_RUST_TOOLCHAIN:-} ]]; then echo "$SIFT_RUST_TOOLCHAIN"; else (cd "$root/rust" && "${RUSTC:-rustc}" -vV && "$1" -V); fi
		printf '%s\n' "$@"
		env | grep -E '^(RUSTFLAGS|CARGO_ENCODED_RUSTFLAGS|CARGO_INCREMENTAL|CARGO_PROFILE_|CARGO_BUILD_(RUSTFLAGS|TARGET)|RUSTC|SIFT_MDB_)' | LC_ALL=C sort || :
		[[ -f "$root/postgres/pg_sys_layout.inc" ]] && "$here/sha256.sh" "$root/postgres/pg_sys_layout.inc"
		(cd "$root/rust" && find . -path ./target -prune -o -type f -print0 | LC_ALL=C sort -z | xargs -0 "$here/sha256.sh")
	} | sed "s|$root|.|g" | "$here/sha256.sh" | cut -c1-32
}

trim() {
	local bytes total=0 entry
	# an archive or a leftover that is gone was removed by the trim of another build
	find "$cache" -name '*.tmp' -mmin +60 -exec rm -f {} +
	while IFS= read -r entry; do
		bytes=$({ wc -c <"$entry"; } 2>/dev/null) || continue
		(( (total += bytes / 1024 + 1) <= ${SIFT_RUST_CACHE_MB:-8192} * 1024 )) || rm -f "$entry"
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

serve() {
	[[ -f $entry ]] || return 1
	echo "rust-build: $lib from $entry"
	# renamed into place: cargo's own artifact is a hard link of LIB and must not be written through
	cp "$entry" "$lib.tmp" && mv "$lib.tmp" "$lib" && touch -c "$entry"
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
	own "$root" "${CARGO_TARGET_DIR:-}"
	prune_siblings
	# a package build sandbox has no writable home: it builds with cargo alone
	[[ -w ${HOME:-} ]] || exec "$@"
	[[ ${SIFT_RUST_CACHE:-1} != 0 ]] || { admit "$root" "$lib"; compile "$@"; return; }
	cache=${SIFT_RUST_CACHE_DIR:-${XDG_CACHE_HOME:-$HOME/.cache}/sift-rust}
	mkdir -p "$cache" "$(dirname "$lib")"
	local key entry stamp
	key=$(key "$@") entry=$cache/$key.a
	! serve || return 0
	admit "$root" "$lib"
	# meanwhile the sources may have changed, or another worktree built the same tree
	key=$(key "$@") entry=$cache/$key.a
	! serve || return 0
	stamp=$cache/$$.tmp
	compile "$@"
	release
	# stored whenever cargo leaves the archive in place (including hardlinked reuse with an older mtime) and no source changed meanwhile
	if [[ -f $lib && $(key "$@") == "$key" ]]; then
		cp "$lib" "$stamp" && mv "$stamp" "$entry"
		trim
	fi
	rm -f "$stamp"
}

selftest() {
	local t; t=$(mktemp -d); trap "rm -rf '$t'" EXIT
	export SIFT_RUST_CACHE_DIR=$t/cache SIFT_RUST_BUILDS=0
	unset SIFT_OUT SIFT_RUST_CACHE SIFT_RUST_TOOLCHAIN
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
	own_selftest
	race_selftest
	incremental_selftest "$t/incremental"
	echo "rust-build selftest: ok"
}

own_selftest() {
	((BASH_VERSINFO[0] >= 5)) && command -v flock >/dev/null || return 0
	touch "$t/one/rust/Cargo.toml" "$t/two/rust/Cargo.toml"
	build_in() { env -u CI CARGO_TARGET_DIR="$t/shared" "$0" "$t/$1" "$t/$1/lib.a" "$t/cargo" build "$t/$1" >/dev/null 2>"$t/own"; }
	build_in one || { echo "rust-build: a worktree cannot build in a new target: $(<"$t/own")" >&2; return 1; }
	! build_in two && grep -q 'holds the crates of .*/one' "$t/own" || { echo "rust-build: two worktrees build in one target" >&2; return 1; }
	rm "$t"/*/rust/Cargo.toml
}

# another build empties the cache after this one listed its archives, and while it copies one
race_selftest() {
	local real; real=$(command -v wc)
	mkdir "$t/bin"
	printf '#!/bin/sh\nif [ -n "$TRIM_WAITS" ]; then : >"%s/listed"; until [ -e "%s/emptied" ]; do sleep 0.05; done; fi\nexec "%s" "$@"\n' "$t" "$t" "$real" >"$t/bin/wc"
	printf '#!/bin/sh\nrm -f "$1"\nexit 1\n' >"$t/bin/cp"
	chmod +x "$t/bin/wc"
	touch "$t/cache/old1.a" "$t/cache/old2.a"
	echo first >"$t/one/rust/a.rs"; echo second >"$t/two/rust/a.rs"
	TRIM_WAITS=1 SIFT_RUST_CACHE_MB=0 PATH=$t/bin:$PATH "$0" "$t/one" "$t/one/lib.a" "$t/cargo" build "$t/one" >/dev/null 2>"$t/trim" &
	until [[ -e $t/listed ]]; do sleep 0.05; done
	SIFT_RUST_CACHE_MB=0 "$0" "$t/two" "$t/two/lib.a" "$t/cargo" build "$t/two" >/dev/null
	: >"$t/emptied"
	wait $! || { echo "rust-build: two trims at once fail a finished build: $(<"$t/trim")" >&2; return 1; }

	"$0" "$t/one" "$t/one/lib.a" "$t/cargo" build "$t/one" >/dev/null
	chmod +x "$t/bin/cp"
	PATH=$t/bin:$PATH "$0" "$t/one" "$t/one/lib.a" "$t/cargo" build "$t/one" >/dev/null 2>&1 || :
	[[ -z $(find "$t/cache" -name '*.a' -size 0) ]] || { echo "rust-build: an archive that went away while it was copied comes back empty" >&2; return 1; }
}

# the shipped rules and profiles on a workspace of two crates, without a build variable: make and cargo build incrementally and an edit deep in a crate reaches the library
incremental_selftest() {
	local ws=$1 repo lib value profile v
	unset CI CARGO_INCREMENTAL CARGO_BUILD_INCREMENTAL RUSTC_WRAPPER RUSTC_WORKSPACE_WRAPPER RUSTFLAGS CARGO_TARGET_DIR MAKEFLAGS SIFT_LTO SIFT_HARDEN SIFT_RS_PREBUILT
	for v in "${!CARGO_PROFILE_@}"; do [[ $v != *_INCREMENTAL ]] || unset "$v"; done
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
			compgen -G "$ws/rust/target/$profile/incremental/deep-*" >/dev/null ||
				compgen -G "$ws/rust/target/$profile/incremental/.rustc-cache-seen-deep-*" >/dev/null ||
				{ echo "rust-build: a $profile build without variables is not incremental" >&2; return 1; }
		done
	done
}

case ${1:-} in
	--selftest) selftest ;;
	*) build "$@" ;;
esac
