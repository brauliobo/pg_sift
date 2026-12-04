#!/usr/bin/env python3
"""A local array of 64 bytes or more in AVX-512 code declares its alignment.

GCC raises such an array to 64 bytes and moves it with aligned instructions (vmovdqa64, vmovapd), but the AddressSanitizer frame of GCC 13 and 14 keeps only the
declared alignment of its variables: on the fake stack of detect_stack_use_after_return (on by default) the array lands 32 bytes off and the aligned move faults
(SEGV on unknown address). The fix is pg_attribute_aligned(64) on the array, or values kept in registers (sift_hsum_u64x8 of core/simd_isa.h for a sum of lanes).
The AVX-512 code is every file of src/ with SIFT_TARGET_AVX512 or SIFT_VEC_AVX512 and the headers of src/ they include.

  scripts/check/simd-stack.py            check src/
  scripts/check/simd-stack.py --selftest
"""
import os
import re
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
SIZES = {1: "bool char int8 uint8 int8_t uint8_t", 2: "int16 uint16 int16_t uint16_t", 4: "int32 uint32 int32_t uint32_t float float4",
         8: "int64 uint64 int64_t uint64_t double float8", 16: "SiftI128 __m128i __m128d __m128", 32: "__m256i __m256d __m256", 64: "__m512i __m512d __m512"}
SIZE = {t: n for n, ts in SIZES.items() for t in ts.split()}
TYPED = re.compile(r"^\s+(?:const\s+)?(\w+)\s+(\w+\s*\[\s*\d+\s*\].*)$")
MORE = re.compile(r"^\s+(\w+\s*\[\s*\d+\s*\].*)$")
ARRAY = re.compile(r"(\w+)\s*\[\s*(\d+)\s*\]")
MARK = re.compile(r"\b(SIFT_TARGET_AVX512|SIFT_VEC_AVX512)\b")
INCLUDE = re.compile(r'^#include\s+"([^"]+)"', re.M)


def findings(name, text):
    out, kind = [], None
    for n, line in enumerate(text.split("\n"), 1):
        m = TYPED.match(line)
        if m and m.group(1) in SIZE:
            kind, rest = m.group(1), m.group(2)
        elif kind and (m := MORE.match(line)):
            rest = m.group(1)
        else:
            kind = None
            continue
        a = ARRAY.match(rest)
        size = SIZE[kind] * int(a.group(2))
        if size >= 64 and "aligned(" not in re.split(r"[,;=]", rest)[0]:
            out.append("%s:%d: %s %s[%s] (%d bytes) has no declared alignment: pg_attribute_aligned(64) or keep the values in registers (scripts/check/simd-stack.py)"
                       % (name, n, kind, a.group(1), a.group(2), size))
        if not rest.rstrip(" \\").endswith(","):
            kind = None
    return out


def files():
    src = os.path.join(ROOT, "src")
    marked = set()
    for d, _, fs in os.walk(src):
        for f in fs:
            p = os.path.join(d, f)
            if f.endswith((".c", ".h")) and f not in ("cpu.h", "simd_isa.h") and MARK.search(open(p, errors="replace").read()):
                marked.add(p)
    heads = {os.path.join(src, i) for p in marked for i in INCLUDE.findall(open(p).read())}
    return sorted(marked | {h for h in heads if os.path.isfile(h)})


def selftest():
    bad = "F5 void\nf(void)\n{\n\tuint64\t\tla[8],\n\t\t\t\tlb[8];\n\tdouble\t\ta[8] pg_attribute_aligned(64);\n\tuint32\t\tc[4] = {0};\n}\n"
    got = findings("t.c", bad)
    assert len(got) == 2 and "la[8]" in got[0] and "lb[8]" in got[1], got
    assert not findings("t.c", "\tstatic const uint16 iota[32] = {0};\n\tuint8\t\tca[64] pg_attribute_aligned(64),\n\t\t\t\tcb[64] pg_attribute_aligned(64);\n")
    print("simd-stack: selftest ok")


def main():
    if "--selftest" in sys.argv:
        return selftest()
    out = [f for p in files() for f in findings(os.path.relpath(p, ROOT), open(p).read())]
    print("\n".join(out) if out else "simd-stack: ok")
    return 1 if out else 0


sys.exit(main())
