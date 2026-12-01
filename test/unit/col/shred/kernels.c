#include "postgres.h"

#include "common/pg_prng.h"

#include "col/shred/shred.h"
#include "test/common/check.h"

#define KN_MAX	1200

typedef struct KCase
{
	uint32		n;
	uint8		state[KN_MAX + 64];
	int64		ival[KN_MAX + 8];
	double		fval[KN_MAX + 8];
} KCase;

typedef struct KOut
{
	uint32		counts[4];
	int64		imin,
				imax;
	double		fmin,
				fmax;
	bool		ifound,
				ffound;
	uint64		nulls[KN_MAX / 64 + 2];
	uint64		ovf[KN_MAX / 64 + 2];
} KOut;

static void
gen_kcase(pg_prng_state *rs, KCase *c)
{
	int			shape = pg_prng_uint32(rs) % 4;
	uint32		lim = shape == 0 ? 20 : shape == 1 ? 100 : shape == 2 ? 300 : KN_MAX;

	memset(c, 0, sizeof(*c));
	c->n = pg_prng_uint32(rs) % (lim + 1);
	for (uint32 i = 0; i < c->n; i++)
	{
		c->state[i] = shape == 0 ? pg_prng_uint32(rs) % 4 : (pg_prng_uint32(rs) % 8 ? SIFT_SHRED_VALUE : pg_prng_uint32(rs) % 4);
		switch (pg_prng_uint32(rs) % 5)
		{
			case 0:
				c->ival[i] = (int64) pg_prng_uint64(rs);
				break;
			case 1:
				c->ival[i] = pg_prng_uint32(rs) % 2 ? PG_INT64_MAX : PG_INT64_MIN;
				break;
			default:
				c->ival[i] = (int64) (pg_prng_uint32(rs) % 2001) - 1000;
		}
		c->fval[i] = (pg_prng_double(rs) - 0.5) * (pg_prng_uint32(rs) % 3 == 0 ? 1e300 : 1000.0);
		if (c->fval[i] == 0)
			c->fval[i] = 0.0;
	}
}

static void
run_kcase(const SiftShredKernels *k, const KCase *c, KOut *o)
{
	memset(o, 0, sizeof(*o));
	k->state_counts(c->state, c->n, o->counts);
	o->ifound = k->minmax_i64(c->state, c->ival, c->n, &o->imin, &o->imax);
	o->ffound = k->minmax_f64(c->state, c->fval, c->n, &o->fmin, &o->fmax);
	k->state_bits(c->state, c->n, o->nulls, o->ovf);
}

static bool
kout_equal(const KCase *c, const KOut *a, const KOut *b)
{
	return memcmp(a->counts, b->counts, sizeof(a->counts)) == 0 && a->ifound == b->ifound && a->ffound == b->ffound &&
		(!a->ifound || (a->imin == b->imin && a->imax == b->imax)) &&
		(!a->ffound || (memcmp(&a->fmin, &b->fmin, 8) == 0 && memcmp(&a->fmax, &b->fmax, 8) == 0)) &&
		memcmp(a->nulls, b->nulls, (c->n + 63) / 64 * sizeof(uint64)) == 0 && memcmp(a->ovf, b->ovf, (c->n + 63) / 64 * sizeof(uint64)) == 0;
}

static uint64
kout_hash(const KCase *c, const KOut *o, uint64 h)
{
	const uint8 *p[] = {(const uint8 *) o->counts, (const uint8 *) &o->imin, (const uint8 *) &o->imax,
	(const uint8 *) &o->fmin, (const uint8 *) &o->fmax, (const uint8 *) o->nulls, (const uint8 *) o->ovf};
	size_t		len[] = {sizeof(o->counts), 8 * o->ifound, 8 * o->ifound, 8 * o->ffound, 8 * o->ffound,
	(c->n + 63) / 64 * sizeof(uint64), (c->n + 63) / 64 * sizeof(uint64)};

	for (int k = 0; k < 7; k++)
		for (size_t j = 0; j < len[k]; j++)
			h = (h ^ p[k][j]) * UINT64CONST(0x100000001B3);
	return (h ^ o->ifound ^ (o->ffound << 1)) * UINT64CONST(0x100000001B3);
}

/* A digest of the kernels of the active level (sift.simd) over random cases: equal at every level */
static uint64
digest(uint64 seed, int rounds)
{
	pg_prng_state rs;
	KCase	   *c = palloc(sizeof(KCase));
	KOut	   *o = palloc(sizeof(KOut));
	uint64		h = UINT64CONST(0xCBF29CE484222325);

	pg_prng_seed(&rs, seed);
	for (int i = 0; i < rounds; i++)
	{
		gen_kcase(&rs, c);
		run_kcase(sift_shred_kern, c, o);
		h = kout_hash(c, o, h);
	}
	pfree(c);
	pfree(o);
	return h;
}

/* Cases where a SIMD level the CPU supports differs from scalar */
static int64
equiv(uint64 seed, int rounds)
{
	pg_prng_state rs;
	KCase	   *c = palloc(sizeof(KCase));
	KOut	   *ref = palloc(sizeof(KOut)),
			   *o = palloc(sizeof(KOut));
	const SiftShredKernels *tabs[] = {sift_shred_kernels_for(SIFT_SIMD_AVX2), sift_shred_kernels_for(SIFT_SIMD_AVX512)};
	int64		bad = 0;

	pg_prng_seed(&rs, seed);
	for (int i = 0; i < rounds; i++)
	{
		gen_kcase(&rs, c);
		run_kcase(&sift_shred_kernels_scalar, c, ref);
		for (int t = 0; t < 2; t++)
		{
			if (tabs[t] == NULL)
				continue;
			run_kcase(tabs[t], c, o);
			bad += !kout_equal(c, ref, o);
		}
	}
	pfree(c);
	pfree(ref);
	pfree(o);
	return bad;
}

int
main(void)
{
	static const char *const levels[] = {"avx2", "avx512", "auto"};
	uint64		scalar;

	sift_cpu_init();
	sift_shred_init();
	sift_cpu_set_level(SIFT_SIMD_SCALAR);
	SIFT_CHECK(sift_shred_kern == &sift_shred_kernels_scalar);
	scalar = digest(1, 400);
	SIFT_CHECK(scalar == UINT64CONST(3952511380650337020));
	for (size_t i = 0; i < lengthof(levels); i++)
	{
		SiftSimdLevel level = sift_cpu_parse_level(levels[i]);

		sift_cpu_set_level(level);
		SIFT_CHECK(sift_cpu.active == Min(level, sift_cpu.detected));
		SIFT_CHECK(sift_shred_kern == sift_shred_kernels_for(sift_cpu.active));
		SIFT_CHECK(digest(1, 400) == scalar);
	}
	SIFT_CHECK(equiv(42, 500) == 0);
	return 0;
}
