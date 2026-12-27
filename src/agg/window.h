#ifndef SIFT_AGG_WINDOW_H
#define SIFT_AGG_WINDOW_H
#include "agg/kern/kern.h"
#define SIFT_WIN_MAX_OFFSET		4096
typedef enum SiftWinFuncKind
{
	SWIN_ROW_NUMBER,
	SWIN_RANK,
	SWIN_DENSE_RANK,
	SWIN_LAG,
	SWIN_LEAD,
	SWIN_FIRST_VALUE,
	SWIN_LAST_VALUE,
	SWIN_NTH_VALUE,
	SWIN_NTILE,
	SWIN_PERCENT_RANK,
	SWIN_CUME_DIST,
	SWIN_COUNT_STAR,
	SWIN_COUNT,
	SWIN_SUM,
	SWIN_AVG,
	SWIN_MIN,
	SWIN_MAX
} SiftWinFuncKind;
typedef enum SiftWinFrameMode
{
	SWIN_FRAME_RANGE = 0,
	SWIN_FRAME_ROWS,
	SWIN_FRAME_GROUPS
} SiftWinFrameMode;
typedef enum SiftWinBoundKind
{
	SWIN_BND_UNBOUNDED_PRECEDING = 0,
	SWIN_BND_OFFSET_PRECEDING,
	SWIN_BND_CURRENT_ROW,
	SWIN_BND_OFFSET_FOLLOWING,
	SWIN_BND_UNBOUNDED_FOLLOWING
} SiftWinBoundKind;
typedef enum SiftWinExcludeKind
{
	SWIN_EXCL_NONE = 0,
	SWIN_EXCL_CURRENT_ROW,
	SWIN_EXCL_GROUP,
	SWIN_EXCL_TIES
} SiftWinExcludeKind;
typedef struct SiftWinFrame
{
	SiftWinFrameMode mode;
	SiftWinBoundKind start_kind;
	SiftWinBoundKind end_kind;
	SiftWinExcludeKind exclude;
	int64		start_off;
	int64		end_off;
} SiftWinFrame;
typedef enum SiftWinMode
{
	SWIN_MODE_WINDOW,
	SWIN_MODE_DISTINCT_FIRST,
	SWIN_MODE_DISTINCT_LAST
} SiftWinMode;
typedef struct SiftWinNum
{
	uint64		coef_lo;
	int32		coef_hi;
	int32		scale;
} SiftWinNum;
typedef union SiftWinVal
{
	int64		i;
	double		f;
	SiftI128	w;
	SiftWinNum	num;
} SiftWinVal;
typedef struct SiftWinFuncSpec
{
	SiftWinFuncKind kind;
	SiftVecType arg_type;		/* vector type of the argument column; unused by ranks, COUNT(*), PERCENT_RANK, CUME_DIST */
	bool		range_frame;	/* COUNT .. MAX: RANGE (the default with an ORDER BY) and not ROWS; needs n_ord > 0 */
	bool		rows_frame;		/* FIRST_VALUE, COUNT .. MAX: bounded/custom ROWS BETWEEN frame_start AND frame_end */
	int32		frame_start;	/* SIFT_WIN_FRAME_UNBOUNDED or signed offset (-N PRECEDING, 0 CURRENT ROW, +N FOLLOWING) */
	int32		frame_end;		/* signed offset (-M PRECEDING, 0 CURRENT ROW, +M FOLLOWING) */
	uint32		offset;			/* LAG, LEAD: the offset (1 where the SQL has none), 0 .. SIFT_WIN_MAX_OFFSET */
	bool		has_default;	/* LAG, LEAD: default_val is the value of a row outside the partition, NULL otherwise */
	SiftWinVal	default_val;
	bool		nth_const;		/* NTILE, NTH_VALUE: constant/param n is in nth_null / nth_val (else from batch arg/arg2) */
	bool		nth_null;
	int64		nth_val;
	uint32		arg_typid;		/* PostgreSQL type OID when arg_type is SVEC_STRVIEW / SVEC_DATUM / SVEC_NUM* */
	int16		arg_scale;		/* numeric scale for SVEC_NUM64 / SVEC_NUM128 */
} SiftWinFuncSpec;
typedef struct SiftWinTopK
{
	bool		active;
	int			func;			/* the ROW_NUMBER, RANK or DENSE_RANK function */
	int64		k;				/* rows (ranks) <= k are wanted */
} SiftWinTopK;
typedef struct SiftWindowSpec
{
	SiftWinMode mode;
	int			n_part;
	int			n_ord;
	int			n_funcs;
	SiftWinFuncSpec *funcs;
	SiftWinTopK topk;
	bool		has_frame;
	SiftWinFrame frame;
	uint64		offset;			/* rows skipped before the first one emitted */
	uint64		limit;			/* rows emitted, SIFT_WIN_NO_LIMIT for all: the source is not read past them */
} SiftWindowSpec;
typedef struct SiftWinBatch
{
	uint16		n;
	const SiftVec **part;
	const SiftVec **ord;
	const SiftVec **arg;	/* the argument column of each function that has one, NULL for the others */
	const SiftVec **arg2;	/* NTH_VALUE: non-constant second argument column, NULL when constant */
	const uint64 *tag;			/* a number per row, given back with it (the row of the input, a row id): NULL = none */
	const uint64 *mask;			/* the rows taken, NULL = all n */
} SiftWinBatch;
typedef struct SiftWinRow
{
	uint64		tag;
	uint64		part_idx;		/* the row's place in its partition, from 0 */
	SiftWinVal	res[FLEXIBLE_ARRAY_MEMBER];
} SiftWinRow;
typedef bool (*SiftWinNext) (void *src, SiftWinBatch *out);
typedef void (*SiftWinSkip) (void *src, const int64 *part_key, const bool *part_nulls);
typedef void (*SiftWinEmit) (void *arg, const SiftWinRow *row);
typedef struct SiftWindowExec SiftWindowExec;
extern SiftWindowExec *sift_window_create(MemoryContext cxt, const SiftWindowSpec *spec, uint64 max_bytes, SiftWinNext next, SiftWinSkip skip, void *src,
										  SiftWinEmit emit, void *emit_arg);
#endif							/* SIFT_AGG_WINDOW_H */
