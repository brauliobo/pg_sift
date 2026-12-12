#!/usr/bin/env bash
# A float sum gives the NaN the server's float8pl gives: of two NaNs, which one depends on the operand order the server's compiler chose and on the CPU's rule, which core/f8pl.c reads
# from the server at load. float.h's inline float8_pl adds in the operand order of sift's compiler instead (x86-64 and arm64 keep different NaNs of the same sum), so src/ adds floats
# for SQL with sift_f8_pl, and keeps the NaN of a sum with sift_f8_pl_nan (core/f8pl.h).
#   scripts/check/f8-pl.sh
cd "$(git rev-parse --show-toplevel)" || exit 1
out=$(git grep -nE '(^|[^_a-zA-Z])float8_pl\(' -- 'src/*.c' 'src/*.h' ':!src/core/f8pl.h' | grep -vE '^[^:]+:[0-9]+:[[:space:]]*(/?\*|//)' || true)
[[ -z $out ]] || { echo "$out"; echo "check-f8-pl: float8_pl in src/: add with sift_f8_pl (core/f8pl.h), which keeps the NaN the server's float8pl keeps, not the one of sift's compiler"; exit 1; }
