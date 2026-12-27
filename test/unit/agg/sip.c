#include "postgres.h"

#include "agg/planning.h"
#include "core/cachebudget.h"
#include "test/common/testrng.h"

static SiftRng rng;

static uint64
rnd(void)
{
	return sift_rng_next(&rng);
}

/* is there a key of the sorted array in [lo, hi] */
static bool
has_key_in(const int64 *keys, int n, int64 lo, int64 hi)
{
	int			a = 0,
				b = n;

	while (a < b)
	{
		const int	mid = (a + b) / 2;

		if (keys[mid] < lo)
			a = mid + 1;
		else
			b = mid;
	}
	return a < n && keys[a] <= hi;
}

typedef struct Batch
{
	SiftVec		v;
	int64	   *k64;
	int32	   *k32;
	uint64		valid[SIFT_VEC_WORDS];
	uint64		mask[SIFT_VEC_WORDS];
} Batch;

static void
batch_init(Batch *b, SiftVecType type, uint16 n)
{
	memset(b, 0, sizeof(*b));
	b->k64 = MemoryContextAllocAligned(CurrentMemoryContext, SIFT_VEC_LEN * 8 + SIFT_VEC_PAD, SIFT_VEC_ALIGN, MCXT_ALLOC_ZERO);
	b->k32 = MemoryContextAllocAligned(CurrentMemoryContext, SIFT_VEC_LEN * 4 + SIFT_VEC_PAD, SIFT_VEC_ALIGN, MCXT_ALLOC_ZERO);
	b->v.data = type == SVEC_I32 ? (void *) b->k32 : (void *) b->k64;
	b->v.valid = b->valid;
	b->v.len = n;
	b->v.dense = true;
	b->v.type = type;
}

static void
batch_free(Batch *b)
{
	pfree(b->k64);
	pfree(b->k32);
}

static int
count_bits(const uint64 *m, int n)
{
	int			c = 0;

	for (int i = 0; i < n; i++)
		c += (int) ((m[i >> 6] >> (i & 63)) & 1);
	return c;
}

static int
sip_case(void)
{
	static const int ndvs[] = {0, 1, 3, 64, 65, 300, 5000, 60000};
	const int	ndv = ndvs[rnd() % lengthof(ndvs)];
	const SiftVecType type = rnd() % 2 ? SVEC_I32 : SVEC_I64;
	const int64 base = type == SVEC_I32 ? (int64) (rnd() % 1000) - 500 : (int64) rnd() % 1000000 - 500000;
	const int64 span = rnd() % 2 ? Max(ndv, 1) : (int64) Max(ndv, 1) * 997;
	const uint64 est = rnd() % 4 ? ndv : ndv / 8;
	const uint64 cap = rnd() % 5 ? sift_sip_budget_bytes() : (rnd() % 2 ? 1024 : 4096);
	SiftSipFilter *sip = sift_sip_create(CurrentMemoryContext, type, est, cap),
			   *parts[4];
	int64	   *keys = palloc(Max(ndv, 1) * sizeof(int64)),
			   *uniq = palloc(Max(ndv, 1) * sizeof(int64));
	int			nuniq = 0,
				bad = 0;
	Batch		b;
	SiftSipStats st = {0};
	uint32		flags;

	for (int i = 0; i < 4; i++)
		parts[i] = sift_sip_create(CurrentMemoryContext, type, est, cap);
	for (int i = 0; i < ndv; i++)
	{
		keys[i] = base + (int64) (rnd() % span);
		sift_sip_insert_i64(sip, keys[i]);
		sift_sip_insert_i64(parts[i % 4], keys[i]);
	}
	memcpy(uniq, keys, ndv * sizeof(int64));
	qsort(uniq, ndv, sizeof(int64), sift_cmp_i64);
	for (int i = 0; i < ndv; i++)
		if (i == 0 || uniq[i] != uniq[i - 1])
			uniq[nuniq++] = uniq[i];

	/* a filter that is not finalized passes everything */
	batch_init(&b, type, 64);
	for (int i = 0; i < 64; i++)
		b.k64[i] = b.k32[i] = (int32) i;
	memset(b.valid, 0xFF, sizeof(b.valid));
	b.v.all_valid = false;
	memset(b.mask, 0xFF, sizeof(b.mask));
	bad += sift_sip_probe_vec(sip, &b.v, b.mask, NULL) != 64;
	bad += !sift_sip_probe_granule(sip, 0, 10, NULL);

	sift_sip_finalize(sip);
	for (int i = 0; i < 4; i++)
		sift_sip_finalize(parts[i]);
	flags = sift_sip_flags(sip);
	bad += !(flags & SIFT_SIP_FLAG_READY);
	bad += ((flags & SIFT_SIP_FLAG_EMPTY) != 0) != (ndv == 0);
	bad += ndv > 0 && ((flags & SIFT_SIP_FLAG_HAS_EXACT) != 0) != (nuniq <= SIFT_SIP_EXACT_MAX);
	bad += ndv > 0 && (!(flags & SIFT_SIP_FLAG_HAS_RANGE) || sip->min_key != uniq[0] || sip->max_key != uniq[nuniq - 1]);
	bad += sift_sip_is_empty(sip) != (ndv == 0);
	bad += sift_sip_fpr(sip) > SIFT_SIP_MAX_FPR && (flags & SIFT_SIP_FLAG_HAS_BLOOM);

	/* four builders merged: the Bloom bits, the range and the count of one builder */
	{
		SiftSipFilter *m = sift_sip_create(CurrentMemoryContext, type, est, cap);

		for (int i = 0; i < 4; i++)
			sift_sip_merge_atomic(m, parts[i]);
		sift_sip_finalize(m);
		bad += memcmp(sift_sip_blocks(m), sift_sip_blocks(sip), (size_t) sip->n_blocks * SIFT_SBBF_BLOCK_BYTES) != 0;
		bad += m->n_inserted != sip->n_inserted || m->min_key != sip->min_key || m->max_key != sip->max_key;
		bad += (sift_sip_flags(m) & SIFT_SIP_FLAG_HAS_EXACT) != 0;
		sift_sip_free(m);
	}

	/* zones: a zone with a key in it is never pruned, and an exact filter prunes every zone without one */
	for (int z = 0; z < 400; z++)
	{
		const int64 lo = base + (int64) (rnd() % (span + 40)) - 20,
					hi = lo + (rnd() % 3 ? (int64) (rnd() % 8) : (int64) (rnd() % (span + 1)));
		const bool	present = has_key_in(uniq, nuniq, lo, hi),
					pass = sift_sip_probe_granule(sip, lo, hi, &st);

		bad += present && !pass;
		bad += (flags & SIFT_SIP_FLAG_EMPTY) && pass;
		bad += (flags & SIFT_SIP_FLAG_HAS_EXACT) && present != pass;
	}
	bad += st.granules_probed != 400;

	/* rows: the present keys pass, the NULLs and the rows outside the mask do not */
	{
		const int	n = 1 + (int) (rnd() % SIFT_VEC_LEN);
		int			absent = 0,
					fp = 0;

		batch_free(&b);
		batch_init(&b, type, (uint16) n);
		memset(b.mask, 0, sizeof(b.mask));
		for (int i = 0; i < n; i++)
		{
			const bool	hit = nuniq > 0 && rnd() % 2;
			const int64 x = hit ? uniq[rnd() % nuniq] : base + (int64) (rnd() % (span * 3 + 7)) - span;

			b.k64[i] = x;
			b.k32[i] = (int32) x;
			if (rnd() % 8)
				b.valid[i >> 6] |= UINT64CONST(1) << (i & 63);
			if (rnd() % 8)
				b.mask[i >> 6] |= UINT64CONST(1) << (i & 63);
		}
		{
			uint64		in[SIFT_VEC_WORDS];
			uint16		left;

			memcpy(in, b.mask, sizeof(in));
			left = sift_sip_probe_vec(sip, &b.v, b.mask, NULL);
			bad += left != count_bits(b.mask, n);
			for (int i = 0; i < n; i++)
			{
				const bool	was = (in[i >> 6] >> (i & 63)) & 1,
							valid = (b.valid[i >> 6] >> (i & 63)) & 1,
							now = (b.mask[i >> 6] >> (i & 63)) & 1,
							key_in = has_key_in(uniq, nuniq, type == SVEC_I32 ? b.k32[i] : b.k64[i], type == SVEC_I32 ? b.k32[i] : b.k64[i]);

				bad += now && !was;
				bad += now && !valid;
				bad += was && valid && key_in && !now;
				if (was && valid && !key_in)
				{
					absent++;
					fp += now;
				}
			}
			bad += (flags & SIFT_SIP_FLAG_EMPTY) && left != 0;
			bad += (flags & SIFT_SIP_FLAG_HAS_EXACT) && fp != 0;
			bad += fp > absent * (sift_sip_fpr(sip) * 2 + 0.05) + 8 && (flags & SIFT_SIP_FLAG_HAS_BLOOM);
		}
	}
	batch_free(&b);
	sift_sip_free(sip);
	for (int i = 0; i < 4; i++)
		sift_sip_free(parts[i]);
	pfree(keys);
	pfree(uniq);
	return bad;
}
#include "test/common/check.h"

static void
check_semijoin(SiftVecType type, int count)
{
	enum { KEYS = 5000 };
	bool		member[KEYS] = {0};
	SiftSipFilter *filter = sift_sip_create(CurrentMemoryContext, type, count + (count == 65), sift_sip_budget_bytes());
	int			passed = 0, absent = 0, false_positives = 0;

	for (int i = 1; i <= count; i++)
	{
		int			key = i * 13 % KEYS;

		member[key] = true;
		sift_sip_insert_i64(filter, key);
	}
	sift_sip_finalize(filter);
	for (int from = 0; from < KEYS; from += SIFT_VEC_LEN)
	{
		Batch		b;

		batch_init(&b, type, Min(SIFT_VEC_LEN, KEYS - from));
		for (int i = 0; i < b.v.len; i++)
		{
			int			row = from + i + 1;

			b.k64[i] = b.k32[i] = row * 7919 % KEYS;
			b.valid[i / 64] |= (uint64) (row % 17 != 0) << (i % 64);
			b.mask[i / 64] |= UINT64CONST(1) << (i % 64);
		}
		passed += sift_sip_probe_vec(filter, &b.v, b.mask, NULL);
		for (int i = 0; i < b.v.len; i++)
		{
			bool		pass = (b.mask[i / 64] >> (i % 64)) & 1;
			bool		valid = (b.valid[i / 64] >> (i % 64)) & 1;
			bool		match = member[b.k32[i]];

			SIFT_CHECK(!pass || valid);
			SIFT_CHECK(!valid || !match || pass);
			absent += valid && !match;
			false_positives += valid && !match && pass;
		}
		batch_free(&b);
	}
	SIFT_CHECK(passed < KEYS);
	SIFT_CHECK(count <= 64 ? false_positives == 0 : 20 * false_positives < absent);
	sift_sip_free(filter);
}

/* a parallel join filter is built again on a rescan in the blocks of its shared segment, whatever work_mem is then: sized within those bytes, it has as many blocks */
static void
check_segment_size(void)
{
	static const int mems[] = {64, 1024, 65536, 1048576};
	static const uint64 ndvs[] = {1, 1000, 1000000, 100000000};
	const int	saved = work_mem;

	for (size_t a = 0; a < lengthof(mems); a++)
		for (size_t n = 0; n < lengthof(ndvs); n++)
		{
			SiftSipFilter *built;

			work_mem = mems[a];
			built = sift_sip_create(CurrentMemoryContext, SVEC_I64, ndvs[n], sift_sip_budget_bytes());
			for (size_t b = 0; b < lengthof(mems); b++)
			{
				SiftSipFilter *again;

				work_mem = mems[b];
				again = sift_sip_create(CurrentMemoryContext, SVEC_I64, ndvs[n], (uint64) built->n_blocks * SIFT_SBBF_BLOCK_BYTES);
				SIFT_CHECKF(again->n_blocks == built->n_blocks, "work_mem %d then %d, %llu keys: %u blocks, then %u", mems[a], mems[b], (unsigned long long) ndvs[n],
							built->n_blocks, again->n_blocks);
				sift_sip_free(again);
			}
			sift_sip_free(built);
		}
	work_mem = saved;
}

int
main(void)
{
	static const int dims[] = {0, 1, 10, 64, 65, 1000, 4000};

	sift_cpu_init();
	sift_aggkern_init();
	for (uint64 seed = 1; seed <= 8; seed++)
	{
		sift_rng_seed(&rng, seed);
		for (int i = 0; i < 8; i++)
			SIFT_CHECKF(sip_case() == 0, "seed %llu case %d", (unsigned long long) seed, i);
	}
	for (size_t i = 0; i < lengthof(dims); i++)
	{
		check_semijoin(SVEC_I32, dims[i]);
		check_semijoin(SVEC_I64, dims[i]);
	}
	check_segment_size();
	return sift_check_summary();
}
