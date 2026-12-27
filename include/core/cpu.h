#ifndef SIFT_CPU_H
#define SIFT_CPU_H
extern void (*const sift_vtbl_core_host[])(void);
typedef enum SiftSimdLevel
{
	SIFT_SIMD_SCALAR = 0,
	SIFT_SIMD_AVX2,
	SIFT_SIMD_AVX512,
	SIFT_SIMD_NEON = SIFT_SIMD_AVX2
} SiftSimdLevel;
#define SIFT_CPU_POPCNT			0x0001
#define SIFT_CPU_BMI2			0x0002	/* PDEP/PEXT present */
#define SIFT_CPU_BMI2_FAST		0x0004	/* ... and not microcoded (not Zen1/2) */
#define SIFT_CPU_AVX2			0x0008
#define SIFT_CPU_AVX512			0x0010	/* F+BW+VL+DQ+CD (conflict detection) */
#define SIFT_CPU_AVX512_VPOPCNT 0x0020
#define SIFT_CPU_AVX512_VBMI2	0x0040
#define SIFT_CPU_NEON			0x0080
#define SIFT_CPU_X86_V3			0x0200	/* x86-64-v3: AVX2, BMI1, BMI2, FMA, LZCNT, POPCNT */
#define SIFT_CPU_X86_V4			0x0400	/* x86-64-v4: v3 and AVX-512 F, BW, CD, DQ, VL */
#define SIFT_CPU_ARM_SVE		0x2000
#define SIFT_CPU_ARM_SVE2		0x4000
#define SIFT_CPU_SSE42			0x8000
typedef struct SiftCpu
{
	uint32		flags;
	SiftSimdLevel detected;		/* best level the CPU and OS support */
	SiftSimdLevel active;		/* min(detected, sift.simd) */
} SiftCpu;
extern PGDLLIMPORT SiftCpu sift_cpu;
#if defined(__aarch64__) && defined(__ARM_NEON)
#define SIFT_HAVE_NEON 1
#define SIFT_SIMD_TOP SIFT_SIMD_NEON
#else
#define SIFT_SIMD_TOP SIFT_SIMD_AVX512
#endif
#if defined(__x86_64__)
#define SIFT_TARGET_AVX512 \
	__attribute__((target("avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx512vpopcntdq,avx512vbmi,avx512vbmi2,bmi,bmi2,popcnt")))
#endif
typedef void (*SiftDispatchRebind) (const SiftCpu *cpu);
#define sift_cpu_init ((void (*)(void)) sift_vtbl_core_host[26])
extern void sift_cpu_register(SiftDispatchRebind fn);
extern const char *sift_simd_level_name(SiftSimdLevel level);
#define sift_cpu_parse_level ((int (*)(const char *name)) sift_vtbl_core_host[27])
#define sift_cpu_set_level ((void (*)(SiftSimdLevel level)) sift_vtbl_core_host[28])
#include <stdint.h>
#define SIFT_FIB64	UINT64_C(0x9E3779B97F4A7C15)	/* 2^64 / golden ratio: the good bits are the top ones */
#define SIFT_FOLD64	UINT64_C(0xD6E8FEB86659FD93)	/* the multiplier that follows a xor in a fold */
#define SIFT_FMIX64_A	UINT64_C(0xFF51AFD7ED558CCD)	/* the two multipliers of the 64 bit finalizer of MurmurHash3 */
#define SIFT_FMIX64_B	UINT64_C(0xC4CEB9FE1A85EC53)
static inline uint64_t
sift_fib64(uint64_t x)
{
	return x * SIFT_FIB64;
}
static inline uint64_t
sift_fold64(uint64_t h, uint64_t v)
{
	return (h ^ v) * SIFT_FOLD64;
}
static inline uint64_t
sift_fmix64(uint64_t x)
{
	x ^= x >> 33;
	x *= SIFT_FMIX64_A;
	x ^= x >> 33;
	x *= SIFT_FMIX64_B;
	return x ^ (x >> 33);
}
static inline uint32_t sift_pc64(uint64_t x)
{
	x -= (x >> 1) & 0x5555555555555555ULL;
	x = (x & 0x3333333333333333ULL) + ((x >> 2) & 0x3333333333333333ULL);
	x = (x + (x >> 4)) & 0x0f0f0f0f0f0f0f0fULL;
	return (uint32_t)((x * 0x0101010101010101ULL) >> 56);
}
#endif /* SIFT_CPU_H */
