#!/usr/bin/env bash
# A float sum or mean gives the NaN the server's addition gives: of two NaNs, which one depends on the operand order the server's compiler chose for each of float8pl, float4pl,
# float8_accum and float4_accum and on the CPU's rule, which core/nan_probe.c reads from the server at load. float.h's inline float8_pl adds in the operand order of sift's compiler
# instead (x86-64 and arm64 keep different NaNs of the same sum), so src/ adds floats for SQL with sift_f8_add and folds NaNs with sift_nan_fold (core/nan_fold.h).
#   scripts/check/f8-pl.sh
cd "$(git rev-parse --show-toplevel)" || exit 1
out=$(git grep -nE '(^|[^_a-zA-Z])float8_pl\(' -- 'src/*.c' 'src/*.h' ':!src/core/nan_fold.h' | grep -vE '^[^:]+:[0-9]+:[[:space:]]*(/?\*|//)' || true)
[[ -z $out ]] || { echo "$out"; echo "check-f8-pl: float8_pl in src/: add with sift_f8_add (core/nan_fold.h) by the SiftNanOp of the aggregate, which keeps the NaN the server keeps, not the one of sift's compiler"; exit 1; }
