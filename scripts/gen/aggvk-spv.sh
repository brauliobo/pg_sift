#!/usr/bin/env bash
# Compiles the compute shaders of shaders/vk/ with glslc (--target-env=vulkan1.2 -O), shrinks them with spirv-opt (-O --strip-debug) and writes
# them as Rust arrays to shaders/vk/spv_NAME.inc, which the VULKAN=1 build includes: a build needs no shader compiler. Run it, and commit the
# result, after editing a shader:  make gpu-shaders
#   scripts/gen/aggvk-spv.sh            write the arrays
#   scripts/gen/aggvk-spv.sh --check    fail when they are not what the shaders give with this glslc and spirv-opt
# Any warning of glslc, spirv-opt or spirv-val is an error. The shaders need Vulkan 1.2 with 64-bit integer atomics and subgroup
# arithmetic (the device layer refuses a device that lacks them), so there is one variant of each.
set -euo pipefail
cd "$(dirname "$0")/../.."

SHDIR=shaders/vk
NAMES="lz4 decode ungrouped dense hash ht_compact ht_topk topn fast_ungrouped fast_dense fast_hash"
for t in glslc spirv-opt; do
	command -v "$t" >/dev/null || { echo "gen-aggvk-spv: $t is not installed" >&2; exit 2; }
done

tmp=$(mktemp -d "${TMPDIR:-/tmp}/sift-vk-spv.XXXXXX")
trap 'rm -rf "$tmp"' EXIT
for n in $NAMES; do
	glslc -I "$SHDIR" --target-env=vulkan1.2 -O -Werror -o "$tmp/$n.raw" "$SHDIR/$n.comp" 2> "$tmp/$n.log" || { cat "$tmp/$n.log" >&2; exit 1; }
	[ ! -s "$tmp/$n.log" ] || { cat "$tmp/$n.log" >&2; exit 1; }
	spirv-opt --target-env=vulkan1.2 -O --strip-debug -o "$tmp/$n.spv" "$tmp/$n.raw" 2> "$tmp/$n.opt.log"
	[ ! -s "$tmp/$n.opt.log" ] || { cat "$tmp/$n.opt.log" >&2; exit 1; }
	if command -v spirv-val >/dev/null; then
		spirv-val --target-env vulkan1.2 "$tmp/$n.spv" 2> "$tmp/$n.val.log" || { cat "$tmp/$n.val.log" >&2; exit 1; }
	fi
done

python3 - "$tmp" $NAMES <<'EOF'
from pathlib import Path
import struct, sys
tmp, names = Path(sys.argv[1]), sys.argv[2:]
for n in names:
    words = [w for w, in struct.iter_unpack("<I", (tmp / f"{n}.spv").read_bytes())]
    rows = ("\t" + ", ".join(f"0x{w:08x}" for w in words[i:i + 8]) + ",\n" for i in range(0, len(words), 8))
    (tmp / f"spv_{n}.inc").write_text("[\n" + "".join(rows) + "]\n")
EOF

if [ "${1:-}" = "--check" ]; then
	for n in $NAMES; do
		cmp -s "$tmp/spv_$n.inc" "$SHDIR/spv_$n.inc" || { echo "gen-aggvk-spv: $n differs from the shader (run scripts/gen/aggvk-spv.sh)" >&2; exit 1; }
	done
	echo "gen-aggvk-spv: ok"
else
	for n in $NAMES; do
		cp "$tmp/spv_$n.inc" "$SHDIR/spv_$n.inc"
		printf '  %-14s %7d bytes\n' "$n" "$(wc -c <"$tmp/$n.spv" | tr -d " ")"
	done
fi
