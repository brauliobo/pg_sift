#!/usr/bin/env bash
# Miri over the crates without a server and the boundary helpers of sift-pg-base, under strict provenance.
#   scripts/check/rust-miri.sh stacked|tree   the aliasing model
#   scripts/check/rust-miri.sh --selftest
set -euo pipefail
cd "$(dirname "$0")/../.."
flags() {
	case $1 in
		stacked) echo -Zmiri-strict-provenance ;;
		tree) echo -Zmiri-strict-provenance -Zmiri-tree-borrows ;;
		*) echo "Select stacked or tree to check the corresponding aliasing rules." >&2; return 2 ;;
	esac
}
packages=(-p sift-pg-base)
targets=(keytab_pack_filter plan_support alloc relopts format_api par_path_cost_tests composite_key
	vacuum_phases standby_shrink_block scan_plan_unwrap granule_algo fuse_plan_quiet_custom run_cache_catalog
	step_acct_and_ux rawkey_behavior refusal_tracker_tests plan_tail_join shm_ops_and_backend
	dim_lookup_plan slot_math path_shred_tests sbbf table_engines cost_tests row_state scope_plan_ops_behavior)
for test in rust/crates/sift-pg-base/tests/*.rs; do test=${test##*/}; targets+=("${test%.rs}"); done
tests=()
for target in "${targets[@]}"; do tests+=(--test "$target"); done
for lib in rust/crates/*/src/lib.rs; do
	if grep -Eq '^#!\[forbid\(unsafe_code\)\]' "$lib"; then
		crate=${lib%/src/lib.rs}
		covered=false
		for target in "${targets[@]}"; do
			if [[ -f $crate/tests/$target.rs ]]; then covered=true; break; fi
		done
		$covered || { echo "Add a Miri boundary test target for $crate" >&2; exit 1; }
		packages+=(-p "${crate##*/}")
	fi
done
if [[ ${1:-} == --selftest ]]; then
	[[ $(flags stacked) == -Zmiri-strict-provenance ]]
	[[ $(flags tree) == "-Zmiri-strict-provenance -Zmiri-tree-borrows" ]]
	echo "Miri selftest passed for $((${#packages[@]} / 2)) crates"
	exit 0
fi
MIRIFLAGS=$(flags "${1:-}")
export MIRIFLAGS
cargo +nightly miri test --manifest-path rust/Cargo.toml --locked -j4 --no-fail-fast "${packages[@]}" "${tests[@]}" || {
	echo "Fix the invalid access or aliasing at its source. Keep strict provenance and both borrow models enabled." >&2
	exit 1
}
