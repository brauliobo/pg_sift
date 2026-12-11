#!/bin/sh
# Logical file sizes under DIR..., in KiB. Retained repros carry the same charge across filesystems.
#   scripts/build/dir-kb.sh DIR...
#   scripts/build/dir-kb.sh --selftest
if [ "${1:-}" = --selftest ]; then
	t=$(mktemp -d) || exit 1
	trap 'rm -rf "$t"' EXIT
	mkdir "$t/a" "$t/a b"
	dd if=/dev/null of="$t/a/sparse" bs=1024 seek=3072 2>/dev/null
	head -c 1048576 /dev/zero >"$t/a b/zeros
1 2 3 4 5 6 1048576"
	got=$("$0" "$t/a" "$t/a b" "$t/none")
	[ "$got" = 4096 ] || { echo "dir-kb selftest: a sparse 3 MB file and 1 MB of zeros count $got kB, want 4096"; exit 1; }
	echo "dir-kb selftest: ok"
	exit 0
fi
case $(uname -s) in
	Darwin|*BSD) size_flag=-f; size_format=%z ;;
	*)           size_flag=-c; size_format=%s ;;
esac
find "$@" -type f -exec stat "$size_flag" "$size_format" {} + 2>/dev/null | awk '{ s += $1 } END { print int(s / 1024) }'
