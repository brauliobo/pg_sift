#ifndef SIFT_CPU_H
#define SIFT_CPU_H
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
extern void sift_cpu_init(void);
extern void sift_cpu_register(SiftDispatchRebind fn);
extern const char *sift_simd_level_name(SiftSimdLevel level);
extern int	sift_cpu_parse_level(const char *name);
extern void sift_cpu_set_level(SiftSimdLevel level);
#endif							/* SIFT_CPU_H */
