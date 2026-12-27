#ifndef SIFT_COL_F2_PORTABLE_H
#define SIFT_COL_F2_PORTABLE_H

#include "core/host.h"
#include "agg/filter_adapt.h"
#include "core/extent.h"

#define SIFT_MSTATS_MCV_MAX		16
#define SIFT_MSTATS_HIST_BINS	16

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

#define SIFT_MCOL_HIST_REST		(UINT16_C(1) << 5)	/* the histogram describes the rows the common values do not count (without it, every non-null row) */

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

typedef struct SiftMStats
{
	const uint8 *base;
	uint64		len;
	SiftMStatsHdr hdr;
	const uint8 *cols;			/* ncols * SiftMStatsCol */
	const uint8 *joints;		/* njoints * SiftMStatsJoint */
} SiftMStats;

/* Reader */
extern const char *sift_mstats_open(const void *blob, uint64 len, uint16 ncols, uint32 ngranules, SiftMStats *ms);
extern SiftMStatsCol sift_mstats_col_get(const SiftMStats *ms, int c);
extern int	sift_mstats_col_mcvs(const SiftMStats *ms, int c, SiftMStatsMcv *out, int max_out);
extern int	sift_mstats_col_hist(const SiftMStats *ms, int c, int64 *fences_out);

/* Merge n serialized SEC_MERGEABLE_STATS blobs into one palloc'd blob (NULL on schema mismatch) */
extern void *sift_mstats_merge(const void *const *blobs, const uint64 *lens, int n, uint64 *len);

/* Writer */
typedef struct SiftMStatsBuilder SiftMStatsBuilder;

extern SiftMStatsBuilder *sift_mstats_begin(uint16 ncols);
extern void sift_mstats_add_int(SiftMStatsBuilder *b, int c, int64 v, uint64 repeat);
extern void *sift_mstats_finish(SiftMStatsBuilder *b, uint32 ngranules, uint64 total_rows, uint64 *len);

#define SIFT_AUX_SKIP_MIN_ROWS		16384
#define SIFT_AUX_EXPLICIT_SKIP_CAP	(UINT64_C(64) << 20)	/* safety cap for user-declared skip_index, exempt from auto 0.5-1% cap */
#define SIFT_AUX_SKIP_AGG_CAP		(UINT64_C(64) << 20)	/* aggregate ceiling on total skip_index section/build footprint */

static inline void
sift_aux_skip_caps(uint64 budget, uint64 off_max, uint64 *auto_cap, uint64 *exp_cap)
{
	uint64		agg_cap = Min(off_max, SIFT_AUX_SKIP_AGG_CAP);

	*auto_cap = Min(budget, agg_cap);
	*exp_cap = Max(Min(Max(budget, SIFT_AUX_EXPLICIT_SKIP_CAP), agg_cap), *auto_cap);
}

typedef struct SiftAuxBudget
{
	uint64		cap;			/* bytes all the sections may take together */
	uint64		rem;			/* what is left after those charged */
	uint64		d_total;
	uint64		d_comp;
	uint32		nrows;
	uint32		ng;
	uint32		level;
} SiftAuxBudget;

/* The bytes the skip index of the part may take: 0 for no skip index; the caller charges what it wrote with sift_aux_charge */
extern uint64 sift_aux_skip_budget(const SiftAuxBudget *b);
/* User-declared sketches = 'kll(...)' are exempt from the auto row/size cap (L0 micro-parts still skip sketches). */
static inline uint32
sift_aux_kll_explicit_k(const SiftAuxBudget *b, uint32 spec_k)
{
	return b->level == 0 ? 0 : spec_k;
}
/* Charges bytes that a section took; false when they were more than what was left (rem is then 0) */
extern bool sift_aux_charge(SiftAuxBudget *b, uint64 bytes);

#define SIFT_COL_STATS_MAGIC	0x41545343U		/* "CSTA" */
#define SIFT_COL_STATS_VERSION	1

typedef struct SiftColStatsHdr
{
	uint32		magic;
	uint16		version;
	uint16		ncols;
	uint32		ngranules;
	uint32		flags;
} SiftColStatsHdr;

StaticAssertDecl(sizeof(SiftColStatsHdr) == 16, "SiftColStatsHdr must be 16 bytes");

typedef struct SiftPartColStat
{
	uint64		total_bytes;	/* the bytes of the chunks of the column over the granules */
	uint32		est_ndv;
	uint16		dominant_enc;	/* the encoding that took most of total_bytes */
	uint16		flags;			/* SIFT_COLSTAT_* */
	uint32		chunks[5];		/* chunk counts by SiftF2CodecClass */
	uint32		pad;
} SiftPartColStat;

StaticAssertDecl(sizeof(SiftPartColStat) == 40, "SiftPartColStat must be 40 bytes");

/* A section that passed sift_col_stats_open: pointers into its bytes */
typedef struct SiftColStats
{
	const SiftColStatsHdr *hdr;
	const uint8 *recs;
	const uint8 *nulls;			/* NULL: the counts are not there */
} SiftColStats;

extern uint64 sift_col_stats_size(uint16 ncols, bool with_nulls);

typedef struct SiftColStatsBuilder SiftColStatsBuilder;

extern SiftColStatsBuilder *sift_col_stats_begin(uint16 ncols);

typedef enum SiftPredShape
{
	SIFT_PS_EQ,					/* nvals equalities of one value each */
	SIFT_PS_RANGE,				/* a range on an ordered column: a third of the values unless the zones say otherwise */
	SIFT_PS_ISNULL,
	SIFT_PS_NOTNULL,
	SIFT_PS_SUBSTRING,
	SIFT_PS_OTHER
} SiftPredShape;

typedef struct SiftLfOps
{
	/* The chunks of the columns that are not yet loaded for granule g; the bytes read (0: they were there) */
	uint64		(*load) (void *ctx, uint32 g, const int *cols, int ncols);
	/* Batch the filter chunks when dense or cheap to read together, and return their bytes read. */
	bool		(*load_whole) (void *ctx, uint32 g, bool dense, uint64 *bytes);
	/* Test conjunct slot on the rows of active, clear the bits of those that fail, and update *nactive; false: the stored form of the chunk cannot be tested (active is not touched) and a decoded test must run it */
	bool		(*eval) (void *ctx, uint32 g, int slot, uint32 nrows, uint64 *active, uint32 *nactive);
	/* A clock in nanoseconds for the granules whose time is read; NULL: no time is read and the priors keep their place */
	double		(*now_ns) (void *ctx);
	/* The bytes of column col's chunk in granule g, for the counters of what was not read; NULL: not counted */
	uint32		(*chunk_len) (void *ctx, uint32 g, int col);
	/* Whether conjunct slot has anything to do in granule g (the zones decided it, or its chunk has exceptions): false leaves it out, its column unread; NULL: every conjunct runs */
	bool		(*runnable) (void *ctx, uint32 g, int slot);
} SiftLfOps;

typedef enum SiftLfMode
{
	SIFT_LF_SKIP,				/* no row is left: nothing of the payload is read */
	SIFT_LF_SPARSE,				/* few rows are: decode them by their index */
	SIFT_LF_DENSE				/* decode the granule */
} SiftLfMode;

typedef struct SiftLfResult
{
	SiftLfMode	mode;
	uint32		n_active;
	uint64		filter_bytes;	/* what the conjuncts read */
	bool		dense_read;		/* the filter chunks were read together */
} SiftLfResult;

typedef struct SiftLfStats
{
	uint64		granules;
	uint64		skipped;		/* granules with no row left after the conjuncts */
	uint64		sparse;
	uint64		dense;
	uint64		filter_bytes;
	uint64		payload_bytes_read;
	uint64		payload_bytes_saved;
	uint64		whole_reads;
	uint64		conjunct_runs;	/* tests that ran */
	uint64		conjunct_skips;	/* tests that did not, as no row was left to give them */
} SiftLfStats;

typedef struct SiftLazyFilter
{
	SiftAdaptiveFilter af;
	const SiftLfOps *ops;
	void	   *ctx;
	SiftLfStats stats;
} SiftLazyFilter;

extern void sift_lf_init(SiftLazyFilter *lf, const SiftLfOps *ops, void *ctx, const SiftConjunctInit *init, int n, bool io_cold);

/*
 * Runs the conjuncts on granule g of nrows rows. active holds the rows that are alive (not deleted, visible) and is cut to those that pass the conjuncts the stored form could test; the result
 * says what to do with the payload.
 */
extern SiftLfResult sift_lf_granule(SiftLazyFilter *lf, uint32 g, uint32 nrows, uint64 *active);

typedef enum SiftTailKind
{
	TAIL_PART = 0,				/* a base part with its deletion vector */
	TAIL_SCOPE,				/* the summary of a scope */
	TAIL_SCOPE_CHUNK
} SiftTailKind;

/* What one holder of blocks spans: the least block and one past the greatest, and the blocks a rewrite of it takes (for a directory, the pages of both chains it rewrites) */
typedef struct SiftTailSpan
{
	SiftTailKind kind;
	BlockNumber lo;
	BlockNumber hi;
	uint64		blocks;
} SiftTailSpan;

typedef struct SiftTailPick
{
	int			top;			/* the index of the span that holds the high-water mark */
	int			run;			/* the holders that reach farthest and must all move for the cut: top is the first of them */
	BlockNumber below_part;		/* its rewrite goes below this block: below the part itself and the others */
	BlockNumber below_cut;		/* when the free space under the part does not hold it: below the block at which a cut saves the share the move already requires */
} SiftTailPick;

/*
 * The holders at the end of the file are rewritten when the ones that reach farthest, k of them, alone pin the high-water mark: what lies between the highest of the others and the mark is at
 * least SIFT_TAIL_RELOCATE_PCT of the file and min_gap blocks, and the free extents hold the k. A directory or a projection part is a holder like any other, and a handful of them near the end
 * (a projection part and its directory pages for each part of a partition) is the usual way a file is pinned, so the pick looks past the first holder. The pick is the highest holder, to be
 * rewritten below below_part or, failing that, below below_cut; the pass asks again after each move and makes as many as the run it was first told (the small parts that a streaming
 * compaction writes at the end of the file are a run of as many moves as it has parts). (sift_f2_wire::tail_plan)
 */
extern bool sift_tail_pick(const SiftTailSpan *span, int n, BlockNumber hw, uint64 free_blocks, BlockNumber min_gap, SiftTailPick *out);

/* The blocks of the extents at or above cut */
static inline uint64
sift_tail_blocks_from(const SiftExtent *ext, int n, BlockNumber cut)
{
	uint64		blocks = 0;

	for (int i = 0; i < n; i++)
		if ((uint64) ext[i].start + ext[i].nblocks > cut)
			blocks += (uint64) ext[i].start + ext[i].nblocks - Max(ext[i].start, cut);
	return blocks;
}

/* What a holder is for the pieces of its stream to be moved: the extents of the stream (none: the holder is not moved piece by piece), the end of its header and extent-list pages and of its deletion vector */
typedef struct SiftTailPart
{
	const SiftExtent *stream;
	int			nstream;
	BlockNumber meta_hi;
	BlockNumber dv_hi;
	uint32		dv_blocks;
} SiftTailPart;

extern bool sift_tail_pick_cut(const SiftTailSpan *span, const SiftTailPart *part, int n, BlockNumber hw, bool require_end, uint64 free_blocks, BlockNumber min_gap,
							   BlockNumber from, BlockNumber *cut);

#define SIFT_PF_BUDGET_PAGES	8192	/* 64 MB of the stream */

typedef struct SiftPfRun
{
	uint64		first;			/* of the part's byte stream, as a page of SIFT_PAGE_PAYLOAD bytes */
	uint32		npages;
} SiftPfRun;

typedef struct SiftPfPlan
{
	SiftPfRun  *runs;
	uint32		nruns;
	uint64		total_pages;
	uint32		cursor_run;		/* batches continue from here */
	uint32		cursor_page;
} SiftPfPlan;

#define SIFT_PF_WINDOW_GRANULES	8		/* the granules a scan asks of the storage ahead of itself when it has no key range to read whole spans of: a window, so that a selective scan reads little more than it uses */

/* Where granule g's record lies in the section that holds the granules: false for a granule that has none */
typedef bool (*SiftPfRange) (void *ctx, uint32 g, uint64 *off, uint32 *len);

/*
 * The plan for the spans [spans[i][0], spans[i][1]) of granules, whose records are bytes of the stream from section_off on (the offsets range gives are from it). NULL when a multi-granule
 * window takes fewer than SIFT_PF_MIN_PAGES pages, or a 1-granule window takes fewer than SIFT_PF_SINGLE_MIN_PAGES pages: a stream for them would cost more than it saves.
 */
extern SiftPfPlan *sift_pf_plan(SiftPfRange range, void *ctx, uint64 section_off, uint32 page_payload, const uint32 spans[][2], int nspans);

/* The next pages of the plan, at most max of them, in ascending order: how many (0 at the end) */
extern uint32 sift_pf_batch(SiftPfPlan *plan, uint32 max, uint64 *pages);

extern void sift_pf_free(SiftPfPlan *plan);

#endif	/* SIFT_COL_F2_PORTABLE_H */
