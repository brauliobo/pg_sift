#!/usr/bin/env bash
# The ASan+UBSan test library with the Rust crates instrumented too (SANITIZE=1 alone instruments the C), and regressions on it.
#   scripts/check/rust-asan.sh build             build and install into $SIFT_TMP/root
#   scripts/check/rust-asan.sh regress [TEST...] the tests (default: those that cross the boundary of C and Rust), then the sanitizer reports
#   scripts/check/rust-asan.sh --selftest
set -euo pipefail
cd "$(dirname "$0")/../.."
export SANITIZE=1 SIFT_TESTING=1

instrumented() { grep -E '[[:space:]]U[[:space:]]+__asan_report_(load|store)' >/dev/null; }

case ${1:?expected build, regress or --selftest} in
	--selftest)
		instrumented <<<"  U __asan_report_load8"
		! instrumented <<<"  U __asan_init" || { echo "rust-asan: a linked runtime is not an instrumented access" >&2; exit 1; }
		;;
	build)
		export RUSTC_BOOTSTRAP=1 SIFT_RUST_SAN_FLAGS=-Zsanitizer=address CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-${SIFT_TMP:?}/target}
		scripts/pgtest.sh install
		nm -u "$CARGO_TARGET_DIR/$(uname -m)-unknown-linux-gnu/sift-opt/libsift_rs.a" 2>/dev/null | instrumented || { echo "rust-asan: the Rust archive has no ASan checks: fix the flags passed to rustc" >&2; exit 1; }
		;;
	regress)
		shift
		(( $# )) || set -- agg/cost/groups_spill_route agg/date_ts_bounds agg/fuse/multi_branch agg/jsonb_map_keyread agg/scope/wide_numeric_weights \
			agg/scope_topk agg/two/arm3_null_label_stream agg/window/frames_and_partkeys bm25/dict_block_limit col/f2/check_blockmap col/f2/cic_prebuilt_patch_reclaim \
			col/f2/tail_rehome col/scope/patch/basic col/scope/verify_order col/wbuf/order_cache compat/f1/store_ops_ext \
			core/cache_stats core/limits_registry core/surface_null_args table/f2/col_delta_dir_dropsnap table/f2/cursor_release_order \
			table/f2/wide_blob_route_abort
		status=0
		scripts/pgtest.sh start
		scripts/pgtest.sh regress "$@" || status=1
		scripts/pgtest.sh stop || status=1
		scripts/pgtest.sh sanitizer-report || status=1
		exit "$status"
		;;
	*) exit 2 ;;
esac
