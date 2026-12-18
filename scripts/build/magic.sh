#!/bin/sh
# magic.sh LIBRARY: fails unless LIBRARY exports Pg_magic_func, the symbol PostgreSQL looks up before it loads a module. A linker that cannot read the objects it is
# given (ld.lld on slim GCC LTO objects) still exits 0, with a library that has no symbol at all, and only the server's "missing magic block" told it apart.
#   magic.sh --selftest    a library with the symbol passes, one without it fails, and so does a GCC LTO object linked by ld.lld when both are installed
if [ "$1" = --selftest ]; then
	t=$(mktemp -d) || exit 1
	trap 'rm -rf "$t"' EXIT
	cc=${CC:-cc}
	printf 'const void *Pg_magic_func(void) { return 0; }\n' >"$t/m.c" && printf 'int f(void) { return 0; }\n' >"$t/n.c" || exit 1
	$cc -shared -fPIC "$t/m.c" -o "$t/m.so" && $cc -shared -fPIC "$t/n.c" -o "$t/n.so" || exit 1
	"$0" "$t/m.so" >/dev/null || { echo "magic: a library with Pg_magic_func was rejected"; exit 1; }
	"$0" "$t/n.so" >/dev/null 2>&1 && { echo "magic: a library without Pg_magic_func was accepted"; exit 1; }
	if command -v gcc >/dev/null && command -v ld.lld >/dev/null; then
		gcc -fPIC -flto -c "$t/m.c" -o "$t/lto.o" && gcc -shared -flto -fuse-ld=lld "$t/lto.o" -o "$t/lto.so" 2>/dev/null &&
			"$0" "$t/lto.so" >/dev/null 2>&1 && { echo "magic: a GCC LTO object linked by ld.lld was accepted"; exit 1; }
	fi
	echo "magic: selftest ok"
	exit 0
fi
case $(uname -s) in Darwin) exports='nm -gU' ;; *) exports='nm -D --defined-only' ;; esac
$exports "$1" | grep -qE ' _?Pg_magic_func$' && exit 0
echo "magic: $1 exports no Pg_magic_func, PostgreSQL will not load it: its linker could not read the objects (ld.lld cannot link GCC LTO objects; SIFT_LTO picks the system linker unless -fuse-ld=lld is forced through SHLIB_LINK, PG_LDFLAGS or LDFLAGS)" >&2
exit 1
