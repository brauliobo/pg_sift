#!/usr/bin/env bash
# A float4 crosses into the float8 sift computes in and back with every bit: C's float4<->float8 conversions quiet a signaling NaN, which the server keeps where it stores a float4,
# gives back the sum of a group of one, or takes its min or max. src/ carries a float4 Datum with sift_f4_datum_wide and sift_f4_datum (core/ffi.h); core/nan_probe.c reads the
# server's own float4 addition and needs the native conversions.
#   scripts/check/f4-carry.sh
cd "$(git rev-parse --show-toplevel)" || exit 1
out=$(git grep -nE '(^|[^_a-zA-Z])(DatumGetFloat4|Float4GetDatum)\(' -- 'include/*.h' 'postgres/*.c' 'postgres/*.h' ':!postgres/include/core/ffi.h' ':!postgres/rt/nan_probe.c' | grep -v 'nan_call2(float4pl' | grep -vE '^[^:]+:[0-9]+:[[:space:]]*(/?\*|//)' || true)
[[ -z $out ]] || { echo "$out"; echo "check-f4-carry: DatumGetFloat4/Float4GetDatum in postgres/: carry the float4 with sift_f4_datum_wide/sift_f4_datum (core/ffi.h), which keep a signaling NaN the server keeps, not a cast that quiets it"; exit 1; }
