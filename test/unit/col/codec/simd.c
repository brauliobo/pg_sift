#include "postgres.h"

#include "common/hashfn.h"
#include "common/pg_prng.h"

#include "col/codec/codec.h"
#include "col/ffi.h"
#include "test/common/check.h"
#include "test/common/pgshim.h"

extern void kt_cpu_init(void);

typedef pg_prng_state CcgRng;

static inline uint64
ccg_next(CcgRng *r)
{
	return pg_prng_uint64(r);
}

#include "test/unit/col/codec/gen.h"

typedef struct Chunk
{
	SiftCcKind	kind;
	uint32		n;
	int64	   *v;
	uint64	   *nulls;
} Chunk;

static const char *const policies[] = {"auto", "none", "lz4", "zstd:5", "for", "delta", "rle", "dict", "alp", "rle+dict+zstd"};

#define NPOL ((int) lengthof(policies))

static void
gen_chunk(pg_prng_state *rs, Chunk *c)
{
	static const uint32 sizes[] = {0, 1, 2, 31, 32, 33, 1000, 1024, 1025, 2100, 5000};

	c->n = sizes[pg_prng_uint32(rs) % lengthof(sizes)];
	c->v = palloc0(sizeof(int64) * (c->n + 1));
	ccg_fill(rs, pg_prng_uint32(rs) % CCG_NGEN, c->n, c->v, &c->kind);
	c->nulls = palloc0(sizeof(uint64) * (c->n / 64 + 1));
	if (c->n && pg_prng_uint32(rs) % 2)
		for (uint32 i = 0; i < c->n; i++)
			if (pg_prng_uint32(rs) % 11 == 0)
				c->nulls[i / 64] |= UINT64CONST(1) << (i % 64);
}

/* the policy of the list, or false when this build lacks its library */
static bool
policy_at(int p, SiftCcPolicy *pol)
{
	sift_cc_policy_parse(policies[p], pol);
	return pol->mode != SIFT_CCM_LAYER || sift_colz_available(pol->alg);
}

static bool
is_null(const Chunk *c, uint32 i)
{
	return (c->nulls[i / 64] >> (i % 64)) & 1;
}

/*
 * Everything the codec does with the chunk under the current kernels folded into a hash: the written bytes (without a layer, whose bytes
 * depend on the library version), the decode, filters, sums and values at rows. *bad counts what disagrees with the plain values.
 */
static uint64
chunk_digest(const Chunk *c, const SiftCcPolicy *pol, uint64 *bad)
{
	StringInfoData out;
	SiftCc	   *cc;
	uint32		n = c->n;
	int64	   *dec = palloc(sizeof(int64) * (n + SIFT_COL_PAD / 8));
	uint64	   *bits = palloc0(sizeof(uint64) * SIFT_COL_NWORDS(n));
	uint64		h = 0x9E3779B97F4A7C15;
	int64		mn = INT64_MAX,
				mx = INT64_MIN,
				sum;

	initStringInfo(&out);
	sift_cc_encode(&out, c->kind, c->v, n, c->nulls, pol, NULL);
	if (pol->mode != SIFT_CCM_LAYER && pol->alg != SIFT_CC_ALG_AUTO)
		h = hash_bytes_extended((unsigned char *) out.data, out.len, h);
	cc = sift_cc_open(CurrentMemoryContext, (uint8 *) out.data, out.len, true);
	sift_cc_decode(cc, dec);
	for (uint32 i = 0; i < n; i++)
	{
		if (!is_null(c, i))
		{
			*bad += dec[i] != c->v[i];
			mn = Min(mn, dec[i]);
			mx = Max(mx, dec[i]);
		}
		*bad += sift_cc_get(cc, i) != dec[i];
	}
	/* the order the chunk claims holds for every slot, and a run of rows decodes to the slots of the whole decode */
	{
		int			ord = sift_cc_order(cc);
		uint32	   *idx = palloc(sizeof(uint32) * (Min(n, 3000) + 1));
		int64	   *part = palloc(sizeof(int64) * (Min(n, 3000) + SIFT_COL_PAD / 8));

		for (uint32 i = 1; i < n; i++)
			*bad += (ord == 1 && dec[i] < dec[i - 1]) || (ord == -1 && dec[i] > dec[i - 1]);
		for (uint32 r = 0; n > 0 && r < 6; r++)
		{
			uint32		from = (r * 2654435761u) % n,
						len = 1 + ((r + 7) * 40503u) % Min(n - from, 3000);

			for (uint32 k = 0; k < len; k++)
				idx[k] = from + k;
			sift_cc_decode_sel(cc, idx, len, part);
			for (uint32 k = 0; k < len; k++)
				*bad += part[k] != dec[from + k];
		}
		/* rows far apart, and a sparse set with chance pairs: the selection is read a level at a time */
		for (uint32 r = 0; n > 0 && r < 4; r++)
		{
			uint32		m = 0;

			for (uint32 i = (r * 7u) % n; i < n && m < 3000; i += r == 0 ? 97 : 1 + (i * 2654435761u >> 7) % (r * 30))
				idx[m++] = i;
			sift_cc_decode_sel(cc, idx, m, part);
			for (uint32 k = 0; k < m; k++)
				*bad += part[k] != dec[idx[k]];
		}
		pfree(idx);
		pfree(part);
	}
	h = hash_bytes_extended((unsigned char *) dec, sizeof(int64) * n, h);
	/* the lanes: the low 32 bits of the keys, and the doubles of the keys (bitwise) */
	{
		uint32	   *d32 = palloc(sizeof(uint32) * SIFT_CC_CAP32(n));
		double	   *df = palloc(sizeof(double) * (n + SIFT_COL_PAD / 8));

		sift_cc_decode_u32(cc, d32);
		sift_cc_decode_f8(cc, df);
		for (uint32 i = 0; i < n; i++)
		{
			double		want = sift_col_f8_from_key(dec[i]);

			*bad += d32[i] != (uint32) dec[i];
			*bad += memcmp(&df[i], &want, sizeof(want)) != 0;
		}
		h = hash_bytes_extended((unsigned char *) d32, sizeof(uint32) * n, h);
		h = hash_bytes_extended((unsigned char *) df, sizeof(double) * n, h);
		pfree(d32);
		pfree(df);
	}
	for (int q = 0; q < 4 && n; q++)
	{
		int64		lo = q == 0 ? mn : dec[(n / 4) * q],
					hi = q == 0 ? mx : (int64) ((uint64) lo + ((uint64) (mx - (uint64) lo) >> (2 * q)));
		uint64		cnt;

		memset(bits, 0, sizeof(uint64) * SIFT_COL_NWORDS(n));
		sift_cc_filter(cc, lo, hi, bits);
		for (uint32 i = 0; i < n; i++)
			*bad += (((bits[i / 64] >> (i % 64)) & 1) != 0) != (dec[i] >= lo && dec[i] <= hi);
		cnt = sift_cc_sum(cc, bits, &sum);
		h = hash_bytes_extended((unsigned char *) bits, sizeof(uint64) * ((n + 63) / 64), h + cnt + (uint64) sum);
	}
	sift_cc_close(cc);
	pfree(dec);
	pfree(bits);
	pfree(out.data);
	return h;
}


static uint64
digest(uint64 seed, int rounds)
{
	pg_prng_state rs;
	uint64		h = 0,
				bad = 0;

	pg_prng_seed(&rs, seed);
	for (int it = 0; it < rounds; it++)
	{
		Chunk		c;
		SiftCcPolicy pol;

		gen_chunk(&rs, &c);
		for (int p = 0; p < NPOL; p++)
			if (policy_at(p, &pol))
				h = h * 31 + chunk_digest(&c, &pol, &bad);
		pfree(c.v);
		pfree(c.nulls);
	}
	SIFT_CHECK(bad == 0);
	return h;
}

/* The kernels of a level: the codec's table */
static void
set_level(SiftSimdLevel level)
{
	sift_cck = sift_cc_kernels_for(level);
}

/* sift._test_cc_equiv(seed int8, iters int4): chunk digests at every level the CPU supports that differ from the scalar level's */
static uint64
equiv(uint64 seed, int rounds)
{
	pg_prng_state rs;
	const SiftCcKernels *saved = sift_cck;
	uint64		mismatches = 0,
				bad = 0;

	pg_prng_seed(&rs, seed);
	for (int it = 0; it < rounds; it++)
	{
		Chunk		c;

		gen_chunk(&rs, &c);
		for (int p = 0; p < NPOL; p++)
		{
			SiftCcPolicy pol;
			uint64		want;

			if (!policy_at(p, &pol))
				continue;
			set_level(SIFT_SIMD_SCALAR);
			want = chunk_digest(&c, &pol, &bad);
			for (int l = SIFT_SIMD_AVX2; l <= sift_cpu.detected; l++)
			{
				set_level((SiftSimdLevel) l);
				mismatches += chunk_digest(&c, &pol, &bad) != want;
			}
		}
		pfree(c.v);
		pfree(c.nulls);
	}
	sift_cck = saved;
	return mismatches + bad;
}

typedef struct Blob
{
	const uint8 *data;
	Size		len;
	bool		verify;
} Blob;

static void
decode_blob(void *arg)
{
	const Blob *b = arg;
	SiftCc	   *cc = sift_cc_open(CurrentMemoryContext, b->data, b->len, b->verify);
	uint32		n = sift_cc_nrows(cc);
	int64		sum;

	if (n <= (1u << 20))
	{
		int64	   *dec = palloc(sizeof(int64) * (n + SIFT_COL_PAD / 8));
		uint64	   *bits = palloc0(sizeof(uint64) * SIFT_COL_NWORDS(n));
		int64		min = sift_cc_min(cc);

		sift_cc_decode(cc, dec);
		sift_cc_filter(cc, min, Min(min, INT64_MAX - 1000) + 1000, bits);
		sift_cc_sum(cc, bits, &sum);
		for (uint32 k = 0; n && k < 16; k++)
			sift_cc_get(cc, (k * 2654435761u) % n);
		pfree(dec);
		pfree(bits);
	}
	sift_cc_close(cc);
}

static void
check_damaged(void)
{
	pg_prng_state rs;
	int			raised = 0, decoded = 0;

	pg_prng_seed(&rs, 3);
	for (int i = 0; i < 40; i++)
	{
		Chunk		c;
		SiftCcPolicy pol;
		StringInfoData out;

		gen_chunk(&rs, &c);
		while (!policy_at(pg_prng_uint32(&rs) % NPOL, &pol))
			;
		initStringInfo(&out);
		sift_cc_encode(&out, c.kind, c.v, c.n, c.nulls, &pol, NULL);
		for (int m = 0; m < 100; m++)
		{
			uint8	   *data = palloc(out.len);
			Size		len = out.len;

			memcpy(data, out.data, len);
			for (int k = 1 + (int) (pg_prng_uint32(&rs) % 3); k; k--)
				data[pg_prng_uint32(&rs) % len] = (uint8) pg_prng_uint32(&rs);
			if (pg_prng_uint32(&rs) % 8 == 0)
				len = (pg_prng_uint32(&rs) % len) & ~(Size) 7;
			Blob		b = {data, len, pg_prng_uint32(&rs) % 4 == 0};

			if (pgshim_try(decode_blob, &b))
				decoded++;
			else
			{
				SIFT_CHECK(pgshim_sqlstate == ERRCODE_DATA_CORRUPTED || pgshim_sqlstate == ERRCODE_FEATURE_NOT_SUPPORTED);
				raised++;
			}
			pfree(data);
		}
		pgshim_reset();
	}
	SIFT_CHECK(raised > 0 && decoded > 0);
}

static void
check_same_blob(void)
{
	enum { COUNT = 5000 };
	int64		keys[COUNT + SIFT_COL_PAD / sizeof(int64)] = {0};
	int64		scalar[COUNT + SIFT_COL_PAD / sizeof(int64)];
	int64		vector[COUNT + SIFT_COL_PAD / sizeof(int64)];
	uint64		a[SIFT_COL_NWORDS(COUNT)] = {0};
	uint64		b[SIFT_COL_NWORDS(COUNT)] = {0};
	SiftCcPolicy pol;
	StringInfoData out;
	SiftCc	   *cc;

	for (int i = 1; i <= COUNT; i++)
		keys[i - 1] = i * 7919 % 3001;
	sift_cc_policy_parse("auto", &pol);
	initStringInfo(&out);
	sift_cc_encode(&out, SIFT_CC_INT, keys, COUNT, NULL, &pol, NULL);
	cc = sift_cc_open(CurrentMemoryContext, (const uint8 *) out.data, out.len, true);
	set_level(SIFT_SIMD_SCALAR);
	sift_cc_decode(cc, scalar);
	sift_cc_filter(cc, 100, 900, a);
	set_level(sift_cpu.detected);
	sift_cc_decode(cc, vector);
	sift_cc_filter(cc, 100, 900, b);
	SIFT_CHECK(memcmp(scalar, vector, COUNT * sizeof(int64)) == 0);
	SIFT_CHECK(memcmp(a, b, sizeof(a)) == 0);
	sift_cc_close(cc);
	pfree(out.data);
}

static void
check_write_kernels(void)
{
	static const uint32 sizes[] = {0, 1, 2, 7, 8, 15, 16, 31, 32, 33, 63, 64, 65, 129, 1025};
	const SiftCcKernels *sc = sift_cc_kernels_for(SIFT_SIMD_SCALAR);
	pg_prng_state rs;

	pg_prng_seed(&rs, 0x51F7141AULL);
	for (int l = SIFT_SIMD_AVX2; l <= sift_cpu.detected; l++)
	{
		const SiftCcKernels *vk = sift_cc_kernels_for((SiftSimdLevel) l);

		for (size_t si = 0; si < lengthof(sizes); si++)
		{
			uint32		n = sizes[si];
			int64	   *v = palloc0((n + 8) * sizeof(int64));
			uint32	   *s_u32 = palloc0((n + 64) * sizeof(uint32));
			uint32	   *v_u32 = palloc0((n + 64) * sizeof(uint32));
			double	   *d = palloc0((n + 8) * sizeof(double));
			uint8	   *s_bss = palloc0((n + 1) * 8);
			uint8	   *v_bss = palloc0((n + 1) * 8);
			uint8	   *flags = palloc0(n + 64);
			uint8	   *s_bm = palloc0((n + 7) / 8 + 8);
			uint8	   *v_bm = palloc0((n + 7) / 8 + 8);
			int64		smn, smx, sdmin, sdmax, vmn, vmx, vdmin, vdmax;
			uint32		sruns, vruns;

			for (uint32 i = 0; i < n; i++)
			{
				uint64		r = pg_prng_uint64(&rs);

				v[i] = (int64) (r & 0xFFFFF) - 500000;
				d[i] = (double) v[i] * 0.125 + (double) (r & 7) * 1e-6;
				flags[i] = (r % 5 == 0) ? 0 : (uint8) (1 + (r & 0x7F));
			}
			sc->i64_stats_delta(v, n, &smn, &smx, &sdmin, &sdmax, &sruns);
			vk->i64_stats_delta(v, n, &vmn, &vmx, &vdmin, &vdmax, &vruns);
			SIFT_CHECK(smn == vmn && smx == vmx && sdmin == vdmin && sdmax == vdmax && sruns == vruns);

			sc->sub_base_u32(v, n, smn, s_u32);
			vk->sub_base_u32(v, n, smn, v_u32);
			SIFT_CHECK(memcmp(s_u32, v_u32, n * sizeof(uint32)) == 0);

			sc->delta_u32(v, n, sdmin, s_u32);
			vk->delta_u32(v, n, sdmin, v_u32);
			SIFT_CHECK(memcmp(s_u32, v_u32, n * sizeof(uint32)) == 0);

			sc->bss_encode_f8(d, n, s_bss);
			vk->bss_encode_f8(d, n, v_bss);
			SIFT_CHECK(memcmp(s_bss, v_bss, (size_t) n * 8) == 0);
			if (n > 0)
			{
				double	   *rt = palloc0((n + 8) * sizeof(double));

				vk->bss_decode_f8(v_bss, n, 0, n, rt);
				SIFT_CHECK(memcmp(d, rt, (size_t) n * sizeof(double)) == 0);
				pfree(rt);
			}

			for (int inv = 0; inv < 2; inv++)
			{
				sc->bytes_to_bits(flags, n, inv != 0, s_bm);
				vk->bytes_to_bits(flags, n, inv != 0, v_bm);
				SIFT_CHECK(memcmp(s_bm, v_bm, (n + 7) / 8) == 0);
			}
			SIFT_CHECK(sc->count_nonzero_u8(flags, n) == vk->count_nonzero_u8(flags, n));

			pfree(v);
			pfree(s_u32);
			pfree(v_u32);
			pfree(d);
			pfree(s_bss);
			pfree(v_bss);
			pfree(flags);
			pfree(s_bm);
			pfree(v_bm);
		}
		for (uint32 W = 0; W <= 32; W++)
		{
			uint32		rows = 35;
			uint32		mask = W >= 32 ? ~0u : (1u << W) - 1;
			uint32	   *src = palloc0(rows * 32 * sizeof(uint32));
			uint32		words = (32 * W + 32 * ((3 * W + 31) / 32));
			uint32	   *sp = palloc0((words + 32) * sizeof(uint32));
			uint32	   *vp = palloc0((words + 32) * sizeof(uint32));

			for (uint32 i = 0; i < rows * 32; i++)
				src[i] = pg_prng_uint32(&rs) & mask;
			sc->pack32(src, W, rows, sp);
			vk->pack32(src, W, rows, vp);
			SIFT_CHECK(memcmp(sp, vp, words * sizeof(uint32)) == 0);
			pfree(src);
			pfree(sp);
			pfree(vp);
		}
	}
}

int
main(void)
{
	uint64		scalar;

	kt_cpu_init();
	set_level(SIFT_SIMD_SCALAR);
	scalar = digest(7, 40);
	for (int l = SIFT_SIMD_AVX2; l <= SIFT_SIMD_TOP; l++)
	{
		set_level((SiftSimdLevel) Min(l, sift_cpu.detected));
		SIFT_CHECK(digest(7, 40) == scalar);
	}
	set_level(sift_cpu.detected);
	SIFT_CHECK(equiv(11, 40) == 0);
	check_write_kernels();
	check_same_blob();
	check_damaged();
	return 0;
}
