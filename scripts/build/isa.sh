#!/usr/bin/env bash
# The fallback path must run on any x86-64: outside the functions the cpu dispatch and the multi-versioned loops of core/fmv.h pick (scripts/build/isa-scan.sh says which) there is no POPCNT, BMI,
# 256 or 512 bit instruction, nothing links libgcc's __popcountdi2 (a distribution may build it with POPCNT) or libgcc_s, and no IFUNC symbol is exported. Run after a build.
#
#   scripts/build/isa.sh                  the objects of src/ (of SIFT_BUILD_DIR, or of the build directory that linked pg_sift.so last: .build-dir) and pg_sift.so of the build tree
#   scripts/build/isa.sh --so LIBRARY     an installed library (a package test)
#   scripts/build/isa.sh --selftest       the check itself, on synthetic libraries
set -eu
cd "$(dirname "$0")/../.."

case ${1:-} in
--selftest) exec scripts/build/isa-scan.sh --selftest ;;
--so) exec scripts/build/isa-scan.sh --budget-kib 150 "$2" ;;
esac

[[ $(uname -m) == x86_64 ]] || { echo "isa_check: skipped, the POPCNT baseline is an x86-64 rule (NEON is part of the AArch64 baseline)"; exit 0; }
out=${SIFT_BUILD_DIR:-}
[[ -n $out || -n $(compgen -G 'postgres/*.o' || compgen -G 'postgres/*/*.o' || true) || ! -f .build-dir ]] || out=$(<.build-dir)
objects=()
if [[ -d ${out:+$out/}postgres ]]; then
	while IFS= read -r obj; do
		objects+=("$obj")
	done < <(find "${out:+$out/}postgres" -name '*.o' | sort)
fi
(( ${#objects[@]} > 0 )) || { echo "isa_check: no objects in ${out:+$out/}postgres/, build first"; exit 1; }
scripts/build/isa-scan.sh --budget-kib 150 "${objects[@]}" pg_sift.so || { echo "isa_check: FAIL"; exit 1; }
echo "isa_check: ok, ${#objects[@]} objects and pg_sift.so have no POPCNT, BMI or vector instruction outside the vector levels and the clones of core/fmv.h, no libgcc popcount helper, no libgcc_s, no exported IFUNC"
