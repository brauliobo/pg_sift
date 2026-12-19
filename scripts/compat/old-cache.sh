#!/usr/bin/env bash
# Shared toolchain-key, LTO linker sanitization, and loadability check for cached old-release builds
# (scripts/compat/old-lib.sh, test/t/lib/upgrade.bash, scripts/compat/v510-fixture.sh).
#
#   scripts/compat/old-cache.sh --selftest   verify distinct keys per toolchain, LTO linker cleanup, and that unloadable builds are never cached
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }

# sift_effective_cc PG_CONFIG: the compiler binary (without a leading ccache wrapper) that PGXS will invoke
sift_effective_cc() {
	local pg_config=${1:-pg_config} cc
	cc=${CC:-$("$pg_config" --cc 2>/dev/null || echo cc)}
	cc=${cc#ccache }
	printf '%s\n' "${cc%% *}"
}

# sift_compiler_is_clang CC: true (0) when CC is Clang
sift_compiler_is_clang() {
	local defs
	defs=$("$1" -dM -E -x c /dev/null 2>/dev/null || true)
	grep -qw __clang__ <<<"$defs"
}

# sift_strip_lld_flags VALUE: remove -fuse-ld=lld tokens from a space-separated flag list
sift_strip_lld_flags() {
	local tok out=()
	for tok in $1; do
		case $tok in
			-fuse-ld=lld|-fuse-ld=lld.*) continue ;;
			*) out+=("$tok") ;;
		esac
	done
	printf '%s\n' "${out[*]-}"
}

# sift_lto_sanitize_env PG_CONFIG: when SIFT_LTO is set under a non-Clang compiler (GCC), strip -fuse-ld=lld
# from inherited linker flags so GCC links its LTO objects with its own GNU linker plugin instead of ld.lld.
sift_lto_sanitize_env() {
	local pg_config=${1:-pg_config} cc
	[[ -n ${SIFT_LTO:-} ]] || return 0
	cc=$(sift_effective_cc "$pg_config")
	if sift_compiler_is_clang "$cc"; then
		return 0
	fi
	if [[ -n ${LDFLAGS:-} ]]; then
		export LDFLAGS="$(sift_strip_lld_flags "$LDFLAGS")"
	fi
	if [[ -n ${PG_LDFLAGS:-} ]]; then
		export PG_LDFLAGS="$(sift_strip_lld_flags "$PG_LDFLAGS")"
	fi
	if [[ -n ${SHLIB_LINK:-} ]]; then
		export SHLIB_LINK="$(sift_strip_lld_flags "$SHLIB_LINK")"
	fi
}

# sift_effective_linker PG_CONFIG: describe the linker and its version for the current environment
sift_effective_linker() {
	local pg_config=${1:-pg_config} cc ld_choice='' tok ld_bin ld_ver=''
	for tok in ${LDFLAGS:-} ${PG_LDFLAGS:-} ${SHLIB_LINK:-}; do
		case $tok in
			-fuse-ld=*) ld_choice=${tok#-fuse-ld=} ;;
		esac
	done
	if [[ -z $ld_choice ]]; then
		if [[ $(uname -s) == Linux && ${SIFT_LLD:-auto} != 0 && -z ${SIFT_LTO:-} ]] && command -v ld.lld >/dev/null 2>&1; then
			cc=$(sift_effective_cc "$pg_config")
			if echo 'int main(void) { return 0; }' | "$cc" -fuse-ld=lld -x c - -o /dev/null 2>/dev/null; then
				ld_choice=lld
			fi
		fi
	fi
	if [[ -z $ld_choice ]]; then
		ld_choice=${LD:-default}
	fi
	case $ld_choice in
		lld) ld_bin=$(command -v ld.lld 2>/dev/null || echo ld.lld) ;;
		bfd|gold|mold) ld_bin=$(command -v "ld.$ld_choice" 2>/dev/null || echo "ld.$ld_choice") ;;
		default) ld_bin=$(command -v "${LD:-ld}" 2>/dev/null || echo "${LD:-ld}") ;;
		*) ld_bin=$(command -v "$ld_choice" 2>/dev/null || echo "$ld_choice") ;;
	esac
	ld_ver=$("$ld_bin" --version 2>/dev/null | head -n 1 || true)
	printf 'linker=%s\nlinker_bin=%s\nlinker_ver=%s\n' "$ld_choice" "$ld_bin" "$ld_ver"
}

# sift_old_abi_key REPO PG_CONFIG: 16-hex-char digest of PostgreSQL ABI, compiler, linker, LTO and build flags
sift_old_abi_key() {
	local repo=$1 pg_config=${2:-pg_config} cc cc_bin cc_ver flag
	local -a flags=(
		SANITIZE SIFT_LTO SIFT_LLD SIFT_HARDEN SIFT_UBSAN_SET SIFT_POINTER_OVERFLOW
		VULKAN SIFT_VULKAN SIFT_SB_SHIFT SIFT_NO_LZ4 SIFT_NO_ZSTD SIFT_FAST_DEBUG
		CC LD CFLAGS COPT PG_CFLAGS CPPFLAGS PG_CPPFLAGS LDFLAGS PG_LDFLAGS SHLIB_LINK
	)
	cc=$(sift_effective_cc "$pg_config")
	cc_bin=$(command -v "$cc" 2>/dev/null || echo "$cc")
	cc_ver=$("$cc" --version 2>/dev/null | head -n 1 || true)
	{
		uname -s -m
		"$pg_config" --version --configure --pkglibdir --sharedir --cc --cflags --ldflags || return 1
		printf 'cc_eff=%s\ncc_bin=%s\ncc_ver=%s\n' "$cc" "$cc_bin" "$cc_ver"
		sift_effective_linker "$pg_config"
		for flag in "${flags[@]}"; do
			printf '%s=%s\n' "$flag" "${!flag-}"
		done
	} | "$repo/scripts/build/sha256.sh" | cut -c1-16
}

# sift_check_loadable REPO LIB [POSTGRES]: verify a built pg_sift shared library is loadable before caching it
# Checks: file exists and is non-empty, exports Pg_magic_func (scripts/build/magic.sh), has no slim-LTO
# stub marker (__gnu_lto_slim), and on Linux has no undefined symbols missing from postgres or its DT_NEEDED
# libraries (scripts/check/undefined.sh).
sift_check_loadable() {
	local repo=$1 lib=$2 postgres=${3:-}
	[[ -s $lib ]] || { echo "old-cache: missing or empty library $lib" >&2; return 1; }
	if [[ $(uname -s) == Linux ]]; then
		local syms
		syms=$(nm -D --defined-only "$lib" 2>/dev/null) || { echo "old-cache: cannot read dynamic symbols of $lib" >&2; return 1; }
		if grep -qw '__gnu_lto_slim' <<<"$syms"; then
			echo "old-cache: $lib contains __gnu_lto_slim (broken LTO/linker mismatch)" >&2
			return 1
		fi
		"$repo/scripts/build/magic.sh" "$lib" >/dev/null || return 1
		"$repo/scripts/check/undefined.sh" "$lib" ${postgres:+"$postgres"} >/dev/null || return 1
	elif [[ $(uname -s) == Darwin ]]; then
		"$repo/scripts/build/magic.sh" "$lib" >/dev/null || return 1
	fi
}

_old_cache_selftest() {
	set -euo pipefail
	local repo d pg_bin pg_lib pg_share cc_cmd k1 k2 k3 k4 k5 cache_u cache_o out_u out_o rc
	repo=$(cd "$(dirname "$0")/../.." && pwd)
	d=$(mktemp -d "${TMPDIR:-/dev/shm}/sift-old-cache-selftest.XXXXXX")
	trap 'rm -rf "$d"' RETURN

	pg_bin=$d/pg/bin
	pg_lib=$d/pg/lib
	pg_share=$d/pg/share
	mkdir -p "$pg_bin" "$pg_lib" "$pg_share/extension"
	cc_cmd=${CC:-cc}

	# Fake postgres binary exporting pg_exported
	echo 'int pg_exported(void) { return 1; } int main(void) { return 0; }' >"$d/pg.c"
	"$cc_cmd" -rdynamic -o "$pg_bin/postgres" "$d/pg.c"

	# Fake pg_config
	cat >"$pg_bin/pg_config" <<-EOF
		#!/usr/bin/env bash
		for arg in "\$@"; do
			case \$arg in
				--version) echo "PostgreSQL 18.7" ;;
				--configure) echo "'--prefix=$d/pg'" ;;
				--pkglibdir) echo "$pg_lib" ;;
				--sharedir) echo "$pg_share" ;;
				--bindir) echo "$pg_bin" ;;
				--cc) echo "$cc_cmd" ;;
				--cflags) echo "-O2" ;;
				--cppflags) echo "" ;;
				--ldflags) echo "" ;;
			esac
		done
	EOF
	chmod +x "$pg_bin/pg_config"

	# 1. Distinct keys for distinct toolchain/linker/LTO/flag configs
	k1=$(env -u SIFT_LTO -u SIFT_LLD -u LDFLAGS -u PG_LDFLAGS -u SHLIB_LINK SIFT_LLD=0 bash -c "source '$repo/scripts/compat/old-cache.sh'; sift_old_abi_key '$repo' '$pg_bin/pg_config'")
	k2=$(env -u SIFT_LTO -u SIFT_LLD -u LDFLAGS -u PG_LDFLAGS -u SHLIB_LINK SIFT_LLD=auto LDFLAGS='-fuse-ld=bfd' bash -c "source '$repo/scripts/compat/old-cache.sh'; sift_old_abi_key '$repo' '$pg_bin/pg_config'")
	k3=$(env -u SIFT_LTO -u SIFT_LLD -u LDFLAGS -u PG_LDFLAGS -u SHLIB_LINK SIFT_LLD=auto LDFLAGS='-fuse-ld=lld' bash -c "source '$repo/scripts/compat/old-cache.sh'; sift_old_abi_key '$repo' '$pg_bin/pg_config'")
	k4=$(env -u SIFT_LLD -u LDFLAGS -u PG_LDFLAGS -u SHLIB_LINK SIFT_LTO=1 bash -c "source '$repo/scripts/compat/old-cache.sh'; sift_old_abi_key '$repo' '$pg_bin/pg_config'")
	k5=$(env -u SIFT_LTO -u SIFT_LLD -u LDFLAGS -u PG_LDFLAGS -u SHLIB_LINK SHLIB_LINK='-Wl,--as-needed' bash -c "source '$repo/scripts/compat/old-cache.sh'; sift_old_abi_key '$repo' '$pg_bin/pg_config'")
	[[ $k1 != "$k2" && $k2 != "$k3" && $k1 != "$k4" && $k1 != "$k5" ]] ||
		{ echo "selftest: toolchain configs collided: k1=$k1 k2=$k2 k3=$k3 k4=$k4 k5=$k5" >&2; return 1; }

	# 2. LTO sanitization strips -fuse-ld=lld for non-Clang compilers while keeping other flags
	mkdir -p "$d/fakecc"
	printf '#!/usr/bin/env bash\necho "#define __GNUC__ 14"\n' >"$d/fakecc/gcc-stub"
	printf '#!/usr/bin/env bash\necho "#define __clang__ 1"\n' >"$d/fakecc/clang-stub"
	chmod +x "$d/fakecc/gcc-stub" "$d/fakecc/clang-stub"
	local got_gcc got_clang
	got_gcc=$(CC="$d/fakecc/gcc-stub" SIFT_LTO=1 PG_LDFLAGS='-fuse-ld=lld -Wl,-O1' LDFLAGS='-Wl,-z,now -fuse-ld=lld' SHLIB_LINK='-fuse-ld=lld -pthread' \
		bash -c "source '$repo/scripts/compat/old-cache.sh'; sift_lto_sanitize_env '$pg_bin/pg_config'; printf '%s|%s|%s' \"\$PG_LDFLAGS\" \"\$LDFLAGS\" \"\$SHLIB_LINK\"")
	[[ $got_gcc == '-Wl,-O1|-Wl,-z,now|-pthread' ]] || { echo "selftest: gcc LTO sanitize failed: [$got_gcc]" >&2; return 1; }
	got_clang=$(CC="$d/fakecc/clang-stub" SIFT_LTO=1 PG_LDFLAGS='-fuse-ld=lld -Wl,-O1' \
		bash -c "source '$repo/scripts/compat/old-cache.sh'; sift_lto_sanitize_env '$pg_bin/pg_config'; printf '%s' \"\$PG_LDFLAGS\"")
	[[ $got_clang == '-fuse-ld=lld -Wl,-O1' ]] || { echo "selftest: clang LTO should keep lld: [$got_clang]" >&2; return 1; }

	# 3. End-to-end check against test/t/lib/upgrade.bash (build_old) AND scripts/compat/old-lib.sh (build):
	#    (a) distinct toolchain configs map to distinct cache entries
	#    (b) a build that fails to load (undefined symbol or missing Pg_magic_func) is NOT cached
	#    (c) a valid build IS cached
	local frepo=$d/fake-repo
	mkdir -p "$frepo/scripts/build" "$frepo/scripts/check" "$frepo/scripts/compat" "$frepo/test/t/lib"
	cp "$repo/scripts/build/sha256.sh" "$frepo/scripts/build/"
	cp "$repo/scripts/build/ccache-env.sh" "$frepo/scripts/build/"
	cp "$repo/scripts/build/magic.sh" "$frepo/scripts/build/"
	cp "$repo/scripts/check/undefined.sh" "$frepo/scripts/check/"
	cp "$repo/scripts/compat/old-cache.sh" "$frepo/scripts/compat/"
	cp "$repo/scripts/compat/old-lib.sh" "$frepo/scripts/compat/"
	cp "$repo/test/t/lib/upgrade.bash" "$frepo/test/t/lib/"
	cat >"$frepo/Makefile" <<'EOF'
PG_CONFIG ?= pg_config
PKGLIBDIR := $(shell $(PG_CONFIG) --pkglibdir)
DLSUFFIX := .so
all: pg_sift$(DLSUFFIX)
pg_sift$(DLSUFFIX):
	@case " $(PG_LDFLAGS) $(LDFLAGS) $(SHLIB_LINK) " in \
		*" -fuse-ld=lld"*) [ -z "$(SIFT_LTO)" ] || { echo "selftest: -fuse-ld=lld leaked into SIFT_LTO=1 Makefile build" >&2; exit 1; } ;; \
	esac
	@case "$(FAKE_BUILD_MODE)" in \
		undef) printf 'extern int sift_missing_sym(void); int Pg_magic_func(void) { return sift_missing_sym(); }\n' > lib.c ;; \
		nomagic) printf 'int not_magic(void) { return 1; }\n' > lib.c ;; \
		*) printf 'extern int pg_exported(void); int Pg_magic_func(void) { return pg_exported(); }\n' > lib.c ;; \
	esac; \
	$(CC) -shared -fPIC -o $@ lib.c
install: all
	@mkdir -p "$(DESTDIR)$(PKGLIBDIR)"
	@cp pg_sift$(DLSUFFIX) "$(DESTDIR)$(PKGLIBDIR)/"
EOF
	cat >"$frepo/scripts/pgtest.sh" <<-'EOF'
		#!/usr/bin/env bash
		set -euo pipefail
		if [[ ${1:-} == install ]]; then
			if [[ -n ${SIFT_LTO:-} && "${PG_LDFLAGS:-} ${LDFLAGS:-}" == *-fuse-ld=lld* ]]; then
				echo "selftest: -fuse-ld=lld leaked into SIFT_LTO=1 old-lib build" >&2
				exit 1
			fi
			make USE_PGXS=1 DESTDIR="$SIFT_ROOT" install
			echo "release pg18" >"$SIFT_ROOT/.flavor"
		fi
	EOF
	chmod +x "$frepo/scripts/pgtest.sh"
	git -C "$frepo" init -q
	git -C "$frepo" -c user.name=test -c user.email=test@example.com add -A
	git -C "$frepo" -c user.name=test -c user.email=test@example.com commit -q -m "init"

	# 3a. upgrade.bash build_old: broken build (undefined symbol) must fail and NOT populate cache
	cache_u=$d/cache-upgrade
	out_u=$d/out-u-undef
	rc=0
	(
		export REPO=$frepo TAPDIR=$d/tap-u-undef OLD_REF=HEAD OLD_MAJOR=18 DLSUFFIX=.so
		export SIFT_OLD_BUILD_CACHE=$cache_u FAKE_BUILD_MODE=undef CC=$cc_cmd
		mkdir -p "$TAPDIR"
		source "$frepo/test/t/lib/upgrade.bash"
		build_old "$pg_bin/pg_config" "$out_u"
	) >/dev/null 2>&1 || rc=$?
	((rc != 0)) || { echo "selftest: upgrade.bash accepted a build with undefined symbols" >&2; return 1; }
	[[ -z $(find "$cache_u" -mindepth 1 -maxdepth 1 -type d 2>/dev/null) ]] ||
		{ echo "selftest: upgrade.bash cached a build with undefined symbols" >&2; return 1; }

	# 3b. upgrade.bash build_old: missing Pg_magic_func must fail and NOT populate cache
	rc=0
	(
		export REPO=$frepo TAPDIR=$d/tap-u-nomagic OLD_REF=HEAD OLD_MAJOR=18 DLSUFFIX=.so
		export SIFT_OLD_BUILD_CACHE=$cache_u FAKE_BUILD_MODE=nomagic CC=$cc_cmd
		mkdir -p "$TAPDIR"
		source "$frepo/test/t/lib/upgrade.bash"
		build_old "$pg_bin/pg_config" "$d/out-u-nomagic"
	) >/dev/null 2>&1 || rc=$?
	((rc != 0)) || { echo "selftest: upgrade.bash accepted a build missing Pg_magic_func" >&2; return 1; }
	[[ -z $(find "$cache_u" -mindepth 1 -maxdepth 1 -type d 2>/dev/null) ]] ||
		{ echo "selftest: upgrade.bash cached a build missing Pg_magic_func" >&2; return 1; }

	# 3c. upgrade.bash build_old: two distinct linker configs produce two distinct cached entries,
	#     and SIFT_LTO=1 with inherited PG_LDFLAGS=-fuse-ld=lld strips -fuse-ld=lld and uses a third key
	(
		export REPO=$frepo TAPDIR=$d/tap-u-ok1 OLD_REF=HEAD OLD_MAJOR=18 DLSUFFIX=.so
		export SIFT_OLD_BUILD_CACHE=$cache_u FAKE_BUILD_MODE=ok CC=$cc_cmd SIFT_LLD=0
		mkdir -p "$TAPDIR"
		source "$frepo/test/t/lib/upgrade.bash"
		build_old "$pg_bin/pg_config" "$d/out-u-ok1"
	) || { echo "selftest: upgrade.bash valid build 1 failed" >&2; return 1; }
	(
		export REPO=$frepo TAPDIR=$d/tap-u-ok2 OLD_REF=HEAD OLD_MAJOR=18 DLSUFFIX=.so
		export SIFT_OLD_BUILD_CACHE=$cache_u FAKE_BUILD_MODE=ok CC=$cc_cmd SIFT_LLD=auto SHLIB_LINK='-Wl,--as-needed'
		mkdir -p "$TAPDIR"
		source "$frepo/test/t/lib/upgrade.bash"
		build_old "$pg_bin/pg_config" "$d/out-u-ok2"
	) || { echo "selftest: upgrade.bash valid build 2 failed" >&2; return 1; }
	(
		export REPO=$frepo TAPDIR=$d/tap-u-lto OLD_REF=HEAD OLD_MAJOR=18 DLSUFFIX=.so
		export SIFT_OLD_BUILD_CACHE=$cache_u FAKE_BUILD_MODE=ok CC=$cc_cmd SIFT_LTO=1 PG_LDFLAGS='-fuse-ld=lld'
		mkdir -p "$TAPDIR"
		source "$frepo/test/t/lib/upgrade.bash"
		build_old "$pg_bin/pg_config" "$d/out-u-lto"
	) || { echo "selftest: upgrade.bash LTO build failed" >&2; return 1; }
	[[ $(find "$cache_u" -mindepth 1 -maxdepth 1 -type d | wc -l) -eq 3 ]] ||
		{ echo "selftest: upgrade.bash did not store three distinct entries for three toolchain configs" >&2; return 1; }

	# 3d. old-lib.sh build: broken build must fail and NOT cache root/.flavor
	cache_o=$d/cache-oldlib
	rc=0
	PATH="$pg_bin:$PATH" PG_CONFIG="$pg_bin/pg_config" SIFT_OLD_CACHE=$cache_o SIFT_OLD_REF=HEAD FAKE_BUILD_MODE=undef CC=$cc_cmd \
		"$frepo/scripts/compat/old-lib.sh" build >/dev/null 2>&1 || rc=$?
	((rc != 0)) || { echo "selftest: old-lib.sh accepted a build with undefined symbols" >&2; return 1; }
	[[ -z $(find "$cache_o" -name .flavor 2>/dev/null) ]] ||
		{ echo "selftest: old-lib.sh cached a build with undefined symbols" >&2; return 1; }

	# 3e. old-lib.sh build: SIFT_LTO=1 must not leak -fuse-ld=lld, and must map to a different cache dir than SIFT_LTO=
	local r1 r2
	r1=$(PATH="$pg_bin:$PATH" PG_CONFIG="$pg_bin/pg_config" SIFT_OLD_CACHE=$cache_o SIFT_OLD_REF=HEAD FAKE_BUILD_MODE=ok CC=$cc_cmd SIFT_LTO= \
		"$frepo/scripts/compat/old-lib.sh" build) || { echo "selftest: old-lib.sh non-LTO build failed" >&2; return 1; }
	r2=$(PATH="$pg_bin:$PATH" PG_CONFIG="$pg_bin/pg_config" SIFT_OLD_CACHE=$cache_o SIFT_OLD_REF=HEAD FAKE_BUILD_MODE=ok CC=$cc_cmd SIFT_LTO=1 PG_LDFLAGS='-fuse-ld=lld' \
		"$frepo/scripts/compat/old-lib.sh" build) || { echo "selftest: old-lib.sh LTO build failed (likely -fuse-ld=lld leak)" >&2; return 1; }
	[[ $r1 != "$r2" ]] || { echo "selftest: old-lib.sh reused the same cache dir for LTO and non-LTO: $r1" >&2; return 1; }

	echo "old-cache selftest: ok"
}

if [[ ${BASH_SOURCE[0]} == "$0" ]]; then
	case ${1:-} in
		--selftest) _old_cache_selftest ;;
		*) echo "usage: $0 --selftest" >&2; exit 2 ;;
	esac
fi
