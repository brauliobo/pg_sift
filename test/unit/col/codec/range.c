/*
 * col/codec/range.c - a run of consecutive rows of a chunk, decoded by sift_cc_decode_range and by sift_cc_decode_sel of the same rows, equals the rows of a
 * whole decode, for every root of the cascade (ALP over a delta chain, bytes and byte planes and constants among them), in the 2048-row slices a vector
 * cursor reads and at random. A slice of an ALP chunk over deltas is decoded in the time of its rows: the slices of a chunk cost about one decode of it.
 */
#include "postgres.h"

#include <time.h>

#include "col/codec/int.h"
#include "core/testrng.h"
#include "test/common/pgshim.h"
#include "test/common/check.h"

typedef SiftRng CcgRng;
#define ccg_next sift_rng_next
#include "col/codec/gen.h"

extern void kt_cpu_init(void);

#define SLICE		2048
#if defined(__SANITIZE_ADDRESS__) || defined(__SANITIZE_THREAD__)
#define TIMED_ROWS	4096
#define TIMED_REPS	20
#else
#define TIMED_ROWS	8192
#define TIMED_REPS	200
#endif

static const uint32 sizes[] = {700, 2048, 8192, 60000};
static const char *const policies[] = {"auto", "lz4", "zstd", "for+delta+rle+dict+alp+scale+zstd:3"};

static int	roots[16];
static int	alp_delta;

static SiftCc *
encode(SiftCcKind kind, const int64 *v, uint32 n, const char *pol, StringInfo s)
{
	SiftCcPolicy p;

	SIFT_CHECK(sift_cc_policy_parse(pol, &p) == NULL);
	initStringInfo(s);
	sift_cc_encode(s, kind, v, n, NULL, &p, NULL);
	return sift_cc_open(CurrentMemoryContext, (const uint8 *) s->data, s->len, true);
}

static bool
alp_over_delta(const SiftCc *cc)
{
	const CcNode *nd = unwrap(cc->root);

	return nd->tag == SIFT_CCN_ALP && (unwrap(nd->a)->tag == SIFT_CCN_DELTA || unwrap(nd->a)->tag == SIFT_CCN_DELTA_BYTE);
}

static void
note_root(const SiftCc *cc)
{
	roots[unwrap(cc->root)->tag]++;
	alp_delta += alp_over_delta(cc);
}

/* rows [s, s + len) by a range and by a selection of the same rows equal the whole decode */
static void
check_run(const SiftCc *cc, const int64 *all, uint32 s, uint32 len, int64 *got, uint32 *idx)
{
	sift_cc_decode_range(cc, s, len, got);
	SIFT_CHECKF(memcmp(got, all + s, (Size) len * sizeof(int64)) == 0, "range [%u, %u) of %u rows, root %d", s, s + len, cc->n, unwrap(cc->root)->tag);
	for (uint32 i = 0; i < len; i++)
		idx[i] = s + i;
	sift_cc_decode_sel(cc, idx, len, got);
	SIFT_CHECKF(memcmp(got, all + s, (Size) len * sizeof(int64)) == 0, "selection [%u, %u) of %u rows, root %d", s, s + len, cc->n, unwrap(cc->root)->tag);
}

static void
check_chunk(SiftRng *r, const SiftCc *cc)
{
	uint32		n = cc->n;
	int64	   *all = palloc(((Size) n + 64) * sizeof(int64));
	int64	   *got = palloc(((Size) n + 64) * sizeof(int64));
	uint32	   *idx = palloc(((Size) n + 1) * sizeof(uint32));

	sift_cc_decode(cc, all);
	for (uint32 s = 0; s < n; s += SLICE)
		check_run(cc, all, s, Min(SLICE, n - s), got, idx);
	for (int k = 0; k < 16; k++)
	{
		uint32		s = sift_rng_below(r, n);

		check_run(cc, all, s, 1 + sift_rng_below(r, n - s), got, idx);
	}
	pfree(all);
	pfree(got);
	pfree(idx);
}

/* Prices of a shop: two decimals, ascending by a cent or a few, the doubles of an ALP chunk whose integers are a delta chain */
static void
fill_prices(uint32 n, int64 *v)
{
	for (uint32 i = 0; i < n; i++)
		v[i] = sift_col_f8_key(1000.0 + (double) (7 * i + i % 5) / 100.0);
}

static double
seconds(void)
{
	struct timespec ts;

	clock_gettime(CLOCK_MONOTONIC, &ts);
	return ts.tv_sec + ts.tv_nsec / 1e9;
}

/* The 2048-row slices of an ALP chunk over deltas against whole decodes of it: the ratio is the read amplification of a vector cursor */
static void
time_slices(void)
{
	int64	   *v = palloc((TIMED_ROWS + 64) * sizeof(int64));
	int64	   *out = palloc((TIMED_ROWS + 64) * sizeof(int64));
	uint32	   *idx = palloc(SLICE * sizeof(uint32));
	StringInfoData s;
	SiftCc	   *cc;
	double		t0,
				whole,
				sliced;

	fill_prices(TIMED_ROWS, v);
	cc = encode(SIFT_CC_F8, v, TIMED_ROWS, "zstd", &s);
	SIFT_CHECKF(alp_over_delta(cc), "root %d", unwrap(cc->root)->tag);
	t0 = seconds();
	for (int rep = 0; rep < TIMED_REPS; rep++)
		sift_cc_decode(cc, out);
	whole = seconds() - t0;
	t0 = seconds();
	for (int rep = 0; rep < TIMED_REPS; rep++)
		for (uint32 at = 0; at < TIMED_ROWS; at += SLICE)
		{
			for (uint32 i = 0; i < SLICE; i++)
				idx[i] = at + i;
			sift_cc_decode_sel(cc, idx, SLICE, out + at);
		}
	sliced = seconds() - t0;
	SIFT_CHECK(memcmp(out, v, TIMED_ROWS * sizeof(int64)) == 0);
	printf("alp over deltas, %d rows: the %d slices of %d rows take %.2fx a whole decode\n", TIMED_ROWS, TIMED_ROWS / SLICE, SLICE, sliced / whole);
	sift_cc_close(cc);
}

int
main(int argc, char **argv)
{
	SiftRng		r;
	int			chunks = 0;

	sift_rng_seed(&r, argc > 1 ? strtoull(argv[1], NULL, 10) : 91);
	kt_cpu_init();
	sift_col_kernels_init();
	sift_cc_kernels_init();
	pgshim_keep();
	for (int g = 0; g <= CCG_NGEN; g++)
		for (size_t si = 0; si < lengthof(sizes); si++)
			for (size_t p = 0; p < lengthof(policies); p++)
			{
				uint32		n = sizes[si];
				int64	   *v = palloc(((Size) n + 64) * sizeof(int64));
				SiftCcKind	kind = SIFT_CC_INT;
				StringInfoData s;
				SiftCc	   *cc;

				if (g == CCG_NGEN)
				{
					fill_prices(n, v);
					kind = SIFT_CC_F8;
				}
				else
					ccg_fill(&r, g, n, v, &kind);
				cc = encode(kind, v, n, policies[p], &s);
				note_root(cc);
				check_chunk(&r, cc);
				sift_cc_close(cc);
				pfree(s.data);
				pfree(v);
				chunks++;
			}
	SIFT_CHECKF(roots[SIFT_CCN_CONST] > 0 && roots[SIFT_CCN_FORBYTE] > 0 && roots[SIFT_CCN_BSS] > 0 && alp_delta > 0,
				"roots: const %d, forbyte %d, bss %d, alp over deltas %d", roots[SIFT_CCN_CONST], roots[SIFT_CCN_FORBYTE], roots[SIFT_CCN_BSS], alp_delta);
	time_slices();
	printf("test_codec_range: ok: %d chunks; roots const %d forbyte %d bss %d alp %d (over deltas %d) delta %d rle %d dict %d\n", chunks, roots[SIFT_CCN_CONST],
		   roots[SIFT_CCN_FORBYTE], roots[SIFT_CCN_BSS], roots[SIFT_CCN_ALP], alp_delta, roots[SIFT_CCN_DELTA], roots[SIFT_CCN_RLE], roots[SIFT_CCN_DICT]);
	return sift_check_summary();
}
