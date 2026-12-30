/*
 * cpushim.c - the cpu module of the extension (core/cpu.c) for the standalone harnesses, with the same detection rules: sift_cpu is filled from the
 * hardware before main, kt_cpu_init() repeats it and builds the dispatch tables of the bm25 kernels. A harness that links no bm25/kernels/kernels.c
 * compiles it with -DSIFT_CPUSHIM_DETECT_ONLY, one that links bm25/bitmap/bitmap.c (it defines sift_k) with -DSIFT_CPUSHIM_NO_SIFT_K.
 */
#include "postgres.h"

#if defined(__x86_64__)
#include <cpuid.h>
#endif

#include "bm25/query/query.h"

#include "core/cpu.h"
#include "core/span.h"

__attribute__((weak)) SiftCpu sift_cpu;

#ifndef SIFT_CPUSHIM_NO_SIFT_K
/* The bitmap kernels reach their own table only through count_mask, which no tool calls */
__attribute__((weak)) const sift_kernels *sift_k = &sift_kern_scalar;
#endif
#if defined(SIFT_HAVE_NEON)
const char *const kt_level_name[] = {"scalar", "neon"};
#else
const char *const kt_level_name[] = {"scalar", "avx2", "avx512"};
#endif

__attribute__((weak)) const char *
sift_simd_level_name(SiftSimdLevel level)
{
	return kt_level_name[Min(level, SIFT_SIMD_TOP)];
}

__attribute__((weak)) void
sift_cpu_register(SiftDispatchRebind fn)
{
	fn(&sift_cpu);
}

#if defined(__x86_64__)
static bool
has_movbe(void)
{
	unsigned int eax,
				ebx,
				ecx,
				edx;

	return __get_cpuid(1, &eax, &ebx, &ecx, &edx) && (ecx & bit_MOVBE);
}
#endif

static void
detect(void)
{
#if defined(__x86_64__)
	uint32		f = 0;
	const uint32 avx2 = SIFT_CPU_AVX2 | SIFT_CPU_BMI2 | SIFT_CPU_POPCNT;
	const uint32 avx512 = avx2 | SIFT_CPU_AVX512 | SIFT_CPU_AVX512_VPOPCNT | SIFT_CPU_AVX512_VBMI2;

	__builtin_cpu_init();
	f |= __builtin_cpu_supports("popcnt") ? SIFT_CPU_POPCNT : 0;
	f |= __builtin_cpu_supports("sse4.2") ? SIFT_CPU_SSE42 : 0;
	f |= __builtin_cpu_supports("bmi2") ? SIFT_CPU_BMI2 | SIFT_CPU_BMI2_FAST : 0;
	f |= __builtin_cpu_supports("avx2") ? SIFT_CPU_AVX2 : 0;
	f |= __builtin_cpu_supports("avx512f") && __builtin_cpu_supports("avx512bw") &&
		__builtin_cpu_supports("avx512vl") && __builtin_cpu_supports("avx512dq") && __builtin_cpu_supports("avx512cd") ? SIFT_CPU_AVX512 : 0;
	f |= __builtin_cpu_supports("avx512vpopcntdq") ? SIFT_CPU_AVX512_VPOPCNT : 0;
	f |= __builtin_cpu_supports("avx512vbmi2") ? SIFT_CPU_AVX512_VBMI2 : 0;
	if (__builtin_cpu_supports("avx2") && __builtin_cpu_supports("bmi") && __builtin_cpu_supports("bmi2") && __builtin_cpu_supports("fma") &&
		__builtin_cpu_supports("popcnt") && __builtin_cpu_supports("f16c") && has_movbe())
		f |= SIFT_CPU_X86_V3;
	if ((f & SIFT_CPU_X86_V3) && (f & SIFT_CPU_AVX512))
		f |= SIFT_CPU_X86_V4;
	sift_cpu.flags = f;
	sift_cpu.detected = (f & avx512) == avx512 ? SIFT_SIMD_AVX512 :
		(f & avx2) == avx2 ? SIFT_SIMD_AVX2 : SIFT_SIMD_SCALAR;
#elif defined(SIFT_HAVE_NEON)
	sift_cpu.flags = SIFT_CPU_NEON;
	sift_cpu.detected = SIFT_SIMD_NEON;
#endif
	sift_cpu.active = sift_cpu.detected;
}

__attribute__((constructor)) static void
detect_at_load(void)
{
	detect();
}

#ifndef SIFT_CPUSHIM_DETECT_ONLY
void
kt_cpu_init(void)
{
	detect();
	sift_kernels_init();
}

/* Runs every kernel at a level, or at the highest one the CPU has below it */
void
kt_cpu_level(SiftSimdLevel level)
{
	sift_cpu.active = Min(level, sift_cpu.detected);
	sift_rs_cpu_rebind(&(SiftRsCpu) {sift_cpu.flags, sift_cpu.detected, sift_cpu.active});
}

/* The levels the CPU runs, scalar first */
int
kt_cpu_levels(SiftSimdLevel lv[3])
{
	for (int l = SIFT_SIMD_SCALAR; l <= (int) sift_cpu.detected; l++)
		lv[l] = (SiftSimdLevel) l;
	return (int) sift_cpu.detected + 1;
}
#endif
