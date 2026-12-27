#ifndef SIFT_COL_F2_PORTABLE_H
#define SIFT_COL_F2_PORTABLE_H
extern void (*const sift_vtbl_agg_exec_host_pg[])(void);
extern void (*const sift_vtbl_f2_storage_host[])(void);
extern void (*const sift_vtbl_f2_storage_host_pg[])(void);
extern void (*const sift_vtbl_f2_storage_host_pg_testing[])(void);
#include "core/host.h"
#include "agg/vec.h"
#include "core/sift.h"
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
extern const char *sift_mstats_open(const void *blob, uint64 len, uint16 ncols, uint32 ngranules, SiftMStats *ms);
#define sift_mstats_col_get ((SiftMStatsCol (*)(const SiftMStats *ms, int c)) sift_vtbl_f2_storage_host[6])
#define sift_mstats_col_mcvs ((int (*)(const SiftMStats *ms, int c, SiftMStatsMcv *out, int max_out)) sift_vtbl_f2_storage_host[8])
#define sift_mstats_col_hist ((int (*)(const SiftMStats *ms, int c, int64 *fences_out)) sift_vtbl_f2_storage_host[7])
#define sift_mstats_merge ((void *(*)(const void *const *blobs, const uint64 *lens, int n, uint64 *len)) sift_vtbl_f2_storage_host[9])
typedef struct SiftMStatsBuilder SiftMStatsBuilder;
extern SiftMStatsBuilder *sift_mstats_begin(uint16 ncols);
#define sift_mstats_add_int ((void (*)(SiftMStatsBuilder *b, int c, int64 v, uint64 repeat)) sift_vtbl_f2_storage_host[5])
extern void *sift_mstats_finish(SiftMStatsBuilder *b, uint32 ngranules, uint64 total_rows, uint64 *len);
#define SIFT_AUX_SKIP_MIN_ROWS		16384
#define SIFT_AUX_EXPLICIT_SKIP_CAP	(UINT64_C(64) << 20)	/* safety cap for user-declared skip_index, exempt from auto 0.5-1% cap */
#define SIFT_AUX_SKIP_AGG_CAP		(UINT64_C(64) << 20)	/* aggregate ceiling on total skip_index section/build footprint */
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
extern uint64 sift_aux_skip_budget(const SiftAuxBudget *b);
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
typedef struct SiftColStats
{
	const SiftColStatsHdr *hdr;
	const uint8 *recs;
	const uint8 *nulls;			/* NULL: the counts are not there */
} SiftColStats;
#define sift_col_stats_size ((uint64 (*)(uint16 ncols, bool with_nulls)) sift_vtbl_f2_storage_host[1])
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
	uint64		(*load) (void *ctx, uint32 g, const int *cols, int ncols);
	bool		(*load_whole) (void *ctx, uint32 g, bool dense, uint64 *bytes);
	bool		(*eval) (void *ctx, uint32 g, int slot, uint32 nrows, uint64 *active, uint32 *nactive);
	double		(*now_ns) (void *ctx);
	uint32		(*chunk_len) (void *ctx, uint32 g, int col);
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
#define sift_lf_init ((void (*)(SiftLazyFilter *lf, const SiftLfOps *ops, void *ctx, const SiftConjunctInit *init, int n, bool io_cold)) sift_vtbl_f2_storage_host_pg[244])
#define sift_lf_granule ((SiftLfResult (*)(SiftLazyFilter *lf, uint32 g, uint32 nrows, uint64 *active)) sift_vtbl_f2_storage_host_pg[243])
typedef enum SiftTailKind
{
	TAIL_PART = 0,				/* a base part with its deletion vector */
	TAIL_SCOPE,				/* the summary of a scope */
	TAIL_SCOPE_CHUNK
} SiftTailKind;
typedef struct SiftTailSpan SiftTailSpan;
typedef struct SiftTailPick
{
	int			top;			/* the index of the span that holds the high-water mark */
	int			run;			/* the holders that reach farthest and must all move for the cut: top is the first of them */
	BlockNumber below_part;		/* its rewrite goes below this block: below the part itself and the others */
	BlockNumber below_cut;		/* when the free space under the part does not hold it: below the block at which a cut saves the share the move already requires */
} SiftTailPick;
extern bool sift_tail_pick(const SiftTailSpan *span, int n, BlockNumber hw, uint64 free_blocks, BlockNumber min_gap, SiftTailPick *out);
static inline uint64
sift_tail_blocks_from(const SiftExtent *ext, int n, BlockNumber cut)
{
	uint64		blocks = 0;
	for (int i = 0; i < n; i++)
		if ((uint64) ext[i].start + ext[i].nblocks > cut)
			blocks += (uint64) ext[i].start + ext[i].nblocks - Max(ext[i].start, cut);
	return blocks;
}
typedef struct SiftTailPart SiftTailPart;
extern bool sift_tail_pick_cut(const SiftTailSpan *span, const SiftTailPart *part, int n, BlockNumber hw, bool require_end, uint64 free_blocks, BlockNumber min_gap, BlockNumber from, BlockNumber *cut);
#define SIFT_PF_BUDGET_PAGES	8192	/* 64 MB of the stream */
typedef struct SiftPfRun SiftPfRun;
typedef struct SiftPfPlan
{
	SiftPfRun  *runs;
	uint32		nruns;
	uint64		total_pages;
	uint32		cursor_run;		/* batches continue from here */
	uint32		cursor_page;
} SiftPfPlan;
#define SIFT_PF_WINDOW_GRANULES	8		/* the granules a scan asks of the storage ahead of itself when it has no key range to read whole spans of: a window, so that a selective scan reads little more than it uses */
typedef bool (*SiftPfRange) (void *ctx, uint32 g, uint64 *off, uint32 *len);
#define sift_pf_plan ((SiftPfPlan *(*)(SiftPfRange range, void *ctx, uint64 section_off, uint32 page_payload, const uint32 spans[][2], int nspans)) sift_vtbl_agg_exec_host_pg[158])
#define sift_pf_batch ((uint32 (*)(SiftPfPlan *plan, uint32 max, uint64 *pages)) sift_vtbl_agg_exec_host_pg[156])
#define sift_pf_free ((void (*)(SiftPfPlan *plan)) sift_vtbl_agg_exec_host_pg[157])
#define SIFT_KEY_COLS_MAX		8		/* SIFT_KEY_ORDER_MAX of core/range.h */
#define SIFT_KEY_BYTES_MAX		40
typedef enum SiftKeyKind
{
	SIFT_KK_BOOL = 1,
	SIFT_KK_INT2,
	SIFT_KK_INT4,
	SIFT_KK_INT8,
	SIFT_KK_FLOAT4,
	SIFT_KK_FLOAT8,
	SIFT_KK_UUID,
	SIFT_KK_NUMERIC,
	SIFT_KK_TEXT
} SiftKeyKind;
typedef struct SiftKeyCol
{
	uint8		kind;			/* SiftKeyKind */
	uint8		flags;			/* SIFT_KEYCOL_* */
} SiftKeyCol;
typedef struct SiftKeySpec
{
	uint8		ncols;			/* 1 .. SIFT_KEY_COLS_MAX */
	uint8		key_bytes;		/* bytes of a tuple kept in a mark: a multiple of 8 in SIFT_KEY_BYTES_MIN .. SIFT_KEY_BYTES_MAX */
	SiftKeyCol	cols[SIFT_KEY_COLS_MAX];
} SiftKeySpec;
typedef struct SiftKeyVal
{
	bool		isnull;
	int64		i;
	double		f;
	const uint8 *p;
	uint32		len;
} SiftKeyVal;
#define SIFT_KEY_MARKS_MAGIC	0x4B4D524BU		/* "KMRK" */
#define SIFT_KEY_MARKS_VERSION	1
#define SIFT_KEY_MARKS_HAS_HI	1U		/* the last key of every granule follows its first; else the marks are the first keys only */
typedef struct SiftKeyMarksHdr
{
	uint32		magic;
	uint16		version;
	uint8		nkey_cols;		/* 1 .. SIFT_KEY_COLS_MAX */
	uint8		key_bytes;		/* the stride of a key: 8 .. 40, a multiple of 8 */
	uint32		ngranules;
	uint32		flags;
} SiftKeyMarksHdr;
StaticAssertDecl(sizeof(SiftKeyMarksHdr) == 16, "SiftKeyMarksHdr must be 16 bytes");
typedef struct SiftKeySubMarksHdr
{
	uint32		total_sub;		/* total 256-row sub-granule marks across all granules */
	uint16		frame_rows;		/* SIFT_KEY_SUBGRAN_ROWS (256) */
	uint16		time_col;		/* 1 + leaf index of primary time column, or 0 */
} SiftKeySubMarksHdr;
StaticAssertDecl(sizeof(SiftKeySubMarksHdr) == 8, "SiftKeySubMarksHdr must be 8 bytes");
typedef struct SiftKeyMarks
{
	const uint8 *base;
	uint32		ngranules;
	uint8		nkey;
	uint8		key_bytes;
	bool		has_hi;
	bool		exact;
	bool		has_sub;
	uint16		sub_frame_rows;
	uint16		sub_time_col;	/* 1 + leaf index of primary time column, or 0 */
	uint32		total_sub;
	uint32		sub_stride;		/* key_bytes * 2 + (sub_time_col > 0 ? 16 : 0) */
	const uint32 *sub_off;		/* ngranules + 1 offsets into sub_base */
	const uint8 *sub_base;
} SiftKeyMarks;
typedef struct SiftKeyMarksBuilder SiftKeyMarksBuilder;
#define SIFT_KEY_PLAN_MAX_RANGES	16
typedef enum SiftKeyOp
{
	SIFT_KOP_EQ = 1,			/* vals[0] */
	SIFT_KOP_LT,
	SIFT_KOP_LE,
	SIFT_KOP_GT,
	SIFT_KOP_GE,
	SIFT_KOP_BETWEEN,			/* vals[0] <= x <= vals[1] */
	SIFT_KOP_IN,				/* nvals values */
	SIFT_KOP_ISNULL,
	SIFT_KOP_NOTNULL,
	SIFT_KEY_PRED_PREFIX				/* TEXT: the bytes of vals[0] are a prefix of the value */
} SiftKeyOp;
typedef struct SiftKeyPred
{
	uint8		col;
	uint8		op;				/* SiftKeyOp */
	bool		nan;
	int			nvals;
	const SiftKeyVal *vals;
} SiftKeyPred;
typedef struct SiftMarkRange
{
	uint8		lo[SIFT_KEY_BYTES_MAX];
	uint8		hi[SIFT_KEY_BYTES_MAX];
	bool		has_lo;
	bool		has_hi;
	bool		hi_exact;
} SiftMarkRange;
typedef enum SiftKeyPlanState
{
	SIFT_KEY_PLAN_FULL,			/* the predicates leave the whole key space: every granule is read */
	SIFT_KEY_PLAN_EMPTY,		/* no row can satisfy them */
	SIFT_KEY_PLAN_RANGES
} SiftKeyPlanState;
struct SiftKeyLeadPlan;
typedef struct SiftKeyPlan
{
	SiftKeyPlanState state;
	int			n;
	SiftMarkRange range[SIFT_KEY_PLAN_MAX_RANGES];	/* ascending by lower bound */
	SiftMarkRange *extra;
	int			cap;
	struct SiftKeyLeadPlan *lead;
	int			prefix_cols;	/* the columns the ranges pin by an equality: how deep the plan went */
	bool		range_col;		/* and the next one is confined by a range */
} SiftKeyPlan;
#define sift_key_plan_build ((void (*)(const SiftKeySpec *spec, const SiftKeyPred *preds, int npreds, SiftKeyPlan *plan)) sift_vtbl_f2_storage_host[3])
#define sift_key_plan_row_bound ((void (*)(const SiftKeySpec *spec, SiftKeyPlan *plan, int op, const SiftKeyVal *vals, int n)) sift_vtbl_f2_storage_host[4])
typedef enum SiftCfResult
{
	SIFT_CF_FALSE,				/* no value passes: out is not written */
	SIFT_CF_TRUE,				/* every value passes: out is not written */
	SIFT_CF_BITS,				/* out holds them */
	SIFT_CF_UNSUPPORTED
} SiftCfResult;
typedef enum SiftCfKind
{
	SIFT_CFT_NONE,				/* no value passes */
	SIFT_CFT_ALL,				/* every non-null value (IS NOT NULL, the part of a NULL test that is on the values) */
	SIFT_CFT_RANGE,				/* lo <= v <= hi */
	SIFT_CFT_NRANGE,			/* not in [lo, hi] */
	SIFT_CFT_SET,				/* v is one of the nset values of set, ascending */
	SIFT_CFT_NSET,
	SIFT_CFT_MEMBER				/* v is a code of 0 .. nmember - 1 whose bit is set in member (the codes of a dictionary that a predicate chose) */
} SiftCfKind;
typedef struct SiftCfTest
{
	SiftCfKind	kind;
	int64		lo;
	int64		hi;
	const int64 *set;
	uint32		nset;
	const uint64 *member;
	uint32		nmember;
} SiftCfTest;
typedef struct SiftCfBounds
{
	bool		known;
	int64		vmin;
	int64		vmax;
} SiftCfBounds;
typedef struct SiftCfFor
{
	int64		base;
	uint8		bits;			/* 0 .. 64: 0 is a column of one value */
	uint32		n;
	const uint8 *packed;		/* the offsets, little endian, bits each, ceil(n * bits / 8) bytes */
	SiftCfBounds range;
	const uint64 *live;			/* optional dense live bitmap (NULL: all values) */
} SiftCfFor;
typedef struct SiftCfDict
{
	uint32		dict_n;
	uint8		bits;			/* of a code: 0 .. 32 */
	uint32		n;
	const uint8 *packed;		/* the codes */
	const uint64 *match;		/* a bit for each code of 0 .. dict_n - 1 that passes: ceil(dict_n / 64) words */
	const uint64 *live;			/* optional dense live bitmap (NULL: all values) */
} SiftCfDict;
typedef struct SiftCfDeltaVert
{
	int64		first;
	int64		step;			/* the least difference, added to each */
	uint8		bits;			/* 0 .. 32 */
	uint32		n;
	const uint8 *check;			/* (n - 1) / 1024 values */
	const uint8 *words;
	SiftCfBounds range;
	const uint64 *live;			/* optional dense live bitmap (NULL: all values) */
} SiftCfDeltaVert;
#define sift_cf_for ((SiftCfResult (*)(const SiftCfFor *c, const SiftCfTest *t, uint64 *out)) sift_vtbl_f2_storage_host_pg[8])
#define sift_cf_delta_vert ((SiftCfResult (*)(const SiftCfDeltaVert *c, const SiftCfTest *t, uint64 *out)) sift_vtbl_f2_storage_host_pg[6])
#define sift_cf_dict ((SiftCfResult (*)(const SiftCfDict *c, uint64 *out)) sift_vtbl_f2_storage_host_pg[7])
#ifdef SIFT_TESTING
typedef enum SiftCfiltStatId
{
	SIFT_CFSTAT_PACKED_PASSES = 0,
	SIFT_CFSTAT_FULL_DECODED_ARRAYS,
	SIFT_CFSTAT_BLOCKS_TOUCHED,
	SIFT_CFSTAT_BLOCKS_DECODED,
	SIFT_CFSTAT_BLOCKS_SKIPPED,
	SIFT_CFSTAT_EMPTY_MASK_EVALS,
	SIFT_CFSTAT_DICT_RECHECK_EMITTED,
	SIFT_CFSTAT_SIMD_VERT_SET,
	SIFT_CFSTAT_SIMD_VERT_BM,
	SIFT_CFSTAT_COUNT
} SiftCfiltStatId;
typedef void (*SiftCfiltStatHook) (SiftCfiltStatId id, uint64 delta);
#define sift_cfilt_stat_add ((void (*)(SiftCfiltStatId id, uint64 delta)) sift_vtbl_f2_storage_host_pg_testing[0])
#define sift_cfilt_stat_set_hook ((void (*)(SiftCfiltStatHook hook)) sift_vtbl_f2_storage_host_pg_testing[4])
#define sift_cfilt_stat_read_local ((void (*)(uint64 out[SIFT_CFSTAT_COUNT], bool reset)) sift_vtbl_f2_storage_host_pg_testing[3])
#define sift_cfilt_stat_framed_begin ((void (*)(void)) sift_vtbl_f2_storage_host_pg_testing[1])
#define sift_cfilt_stat_framed_end ((void (*)(void)) sift_vtbl_f2_storage_host_pg_testing[2])
#define SIFT_CFSTAT_ADD(id, n)	sift_cfilt_stat_add((id), (n))
#define SIFT_CFSTAT_FRAMED_BEGIN()	sift_cfilt_stat_framed_begin()
#define SIFT_CFSTAT_FRAMED_END()	sift_cfilt_stat_framed_end()
#else
#define SIFT_CFSTAT_ADD(id, n)	((void) (n))
#define SIFT_CFSTAT_FRAMED_BEGIN()	((void) 0)
#define SIFT_CFSTAT_FRAMED_END()	((void) 0)
#endif
#endif /* SIFT_COL_F2_PORTABLE_H */
