/*
 * col/f2/mstats.h - SEC_MERGEABLE_STATS (0x021C), Format 2.4 optional statistics section
 * (capability bit SIFT_F24_MERGEABLE_STATS = 1 << 50).
 *
 * Persists pure mergeable data summaries per part:
 *   - 256-register HyperLogLog NDV sketch per column
 *   - Space-Saving heavy hitters (top-16 MCVs with raw row counts)
 *   - 16-bin (17-fence) equi-depth histogram fences for ordered integer columns
 *   - Selected column-pair joint 256-register HyperLogLog NDV sketches
 *
 * No optimizer coefficients or costing thresholds live on the wire.
 * Portable (core/host.h only).
 */
#ifndef SIFT_COL_MSTATS_H
#define SIFT_COL_MSTATS_H

#include "core/host.h"

#define SIFT_MSTATS_MAGIC		0x3254534DU		/* "MST2" */
#define SIFT_MSTATS_VERSION		1
#define SIFT_MSTATS_NDV_REGS	256
#define SIFT_MSTATS_MCV_MAX		16
#define SIFT_MSTATS_HIST_BINS	16
#define SIFT_MSTATS_JOINT_MAX	8

typedef struct SiftMStatsHdr
{
	uint32		magic;
	uint16		version;
	uint16		ncols;
	uint32		ngranules;
	uint16		njoints;
	uint16		flags;			/* reserved, 0 */
	uint64		total_rows;
} SiftMStatsHdr;

StaticAssertDecl(sizeof(SiftMStatsHdr) == 24, "SiftMStatsHdr must be 24 bytes");

#define SIFT_MCOL_HAS_NDV		(UINT16_C(1) << 0)
#define SIFT_MCOL_HAS_MCV		(UINT16_C(1) << 1)
#define SIFT_MCOL_HAS_HIST		(UINT16_C(1) << 2)
#define SIFT_MCOL_IS_HASH		(UINT16_C(1) << 3)
#define SIFT_MCOL_NDV_EXACT		(UINT16_C(1) << 4)

typedef struct SiftMStatsCol
{
	uint16		flags;
	uint8		n_mcv;			/* 0..SIFT_MSTATS_MCV_MAX */
	uint8		n_hist;			/* 0 or SIFT_MSTATS_HIST_BINS (n_hist + 1 fences) */
	uint32		est_ndv;
	uint64		nonnull_rows;
	uint32		ndv_off;		/* offset in blob to SIFT_MSTATS_NDV_REGS bytes (0 if absent) */
	uint32		mcv_off;		/* offset in blob to n_mcv * SiftMStatsMcv */
	uint32		hist_off;		/* offset in blob to (n_hist + 1) * int64 */
	uint32		pad;
} SiftMStatsCol;

StaticAssertDecl(sizeof(SiftMStatsCol) == 32, "SiftMStatsCol must be 32 bytes");

typedef struct SiftMStatsMcv
{
	uint64		val_or_hash;	/* int64 value cast to uint64, or 64-bit hash when SIFT_MCOL_IS_HASH */
	uint64		count;			/* raw row count in the part */
} SiftMStatsMcv;

StaticAssertDecl(sizeof(SiftMStatsMcv) == 16, "SiftMStatsMcv must be 16 bytes");

typedef struct SiftMStatsJoint
{
	uint16		col_a;
	uint16		col_b;
	uint32		est_ndv;
	uint32		ndv_off;		/* offset in blob to SIFT_MSTATS_NDV_REGS bytes */
	uint32		pad;
} SiftMStatsJoint;

StaticAssertDecl(sizeof(SiftMStatsJoint) == 16, "SiftMStatsJoint must be 16 bytes");

typedef struct SiftMStatsNdv
{
	uint8		reg[SIFT_MSTATS_NDV_REGS];
} SiftMStatsNdv;

typedef struct SiftMStats
{
	const uint8 *base;
	uint64		len;
	SiftMStatsHdr hdr;
	const uint8 *cols;			/* ncols * SiftMStatsCol */
	const uint8 *joints;		/* njoints * SiftMStatsJoint */
} SiftMStats;

/* Deterministic 64-bit hash for string/byte values (shared by writer and planner) */
extern uint64 sift_mstats_hash_i64(int64 v);
extern uint64 sift_mstats_hash_bytes(const void *p, uint32 len);

/* 256-register mergeable HLL operations */
extern void sift_mstats_ndv_add_hash(SiftMStatsNdv *s, uint64 h);
extern void sift_mstats_ndv_merge(SiftMStatsNdv *dst, const SiftMStatsNdv *src);
extern uint64 sift_mstats_ndv_estimate(const SiftMStatsNdv *s);

/* Reader */
extern const char *sift_mstats_open(const void *blob, uint64 len, uint16 ncols, uint32 ngranules, SiftMStats *ms);
extern SiftMStatsCol sift_mstats_col_get(const SiftMStats *ms, int c);
extern bool sift_mstats_col_ndv(const SiftMStats *ms, int c, SiftMStatsNdv *out);
extern int	sift_mstats_col_mcvs(const SiftMStats *ms, int c, SiftMStatsMcv *out, int max_out);
extern int	sift_mstats_col_hist(const SiftMStats *ms, int c, int64 *fences_out);
extern SiftMStatsJoint sift_mstats_joint_get(const SiftMStats *ms, int j);
extern bool sift_mstats_joint_ndv(const SiftMStats *ms, int j, SiftMStatsNdv *out);

/*
 * The share of the rows of an integer histogram (nb equal-depth buckets, nb + 1 fences) below the position t: a value v spans [v, v + 1), so the first fence starts at its value,
 * the last ends after its value, and an inner fence, a rank inside the rows of its value, sits at its middle
 */
static inline double
sift_hist_below(const int64 *f, int nb, double t)
{
	double		a = (double) f[0];

	if (t <= a)
		return 0.0;
	for (int b = 0; b < nb; b++)
	{
		const double c = (double) f[b + 1] + (b + 1 < nb ? 0.5 : 1.0);

		if (t < c)
			return (b + (t - a) / (c - a)) / nb;
		a = c;
	}
	return 1.0;
}

/* the share of the rows whose value is in [lo, hi] */
static inline double
sift_hist_range(const int64 *f, int nb, int64 lo, int64 hi)
{
	return Max(0.0, sift_hist_below(f, nb, (double) hi + 1.0) - sift_hist_below(f, nb, (double) lo));
}

/* Weighted merge of equi-depth histogram fences across n sources */
extern bool sift_mstats_merge_hists(const int64 *const *fences, const uint8 *nbins, const double *weights, int n, int64 *out_fences);

/* Merge n serialized SEC_MERGEABLE_STATS blobs into one palloc'd blob (NULL on schema mismatch) */
extern void *sift_mstats_merge(const void *const *blobs, const uint64 *lens, int n, uint64 *len);

/* Writer */
typedef struct SiftMStatsBuilder SiftMStatsBuilder;

extern SiftMStatsBuilder *sift_mstats_begin(uint16 ncols);
extern void sift_mstats_add_int(SiftMStatsBuilder *b, int c, int64 v, uint64 repeat);
extern void sift_mstats_add_str(SiftMStatsBuilder *b, int c, const void *p, uint32 len, uint64 repeat);
extern void sift_mstats_add_joint_hashes(SiftMStatsBuilder *b, int col_a, int col_b, uint64 ha, uint64 hb);
extern void sift_mstats_set_ndv_exact(SiftMStatsBuilder *b, int c, uint32 ndv);
extern void *sift_mstats_finish(SiftMStatsBuilder *b, uint32 ngranules, uint64 total_rows, uint64 *len);
extern void sift_mstats_free(SiftMStatsBuilder *b);

#endif							/* SIFT_COL_MSTATS_H */
