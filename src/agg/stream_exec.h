#ifndef SIFT_AGG_STREAM_EXEC_H
#define SIFT_AGG_STREAM_EXEC_H
#include "agg/kern/kern.h"
#define SIFT_STREAM_NO_LIMIT	UINT64_MAX
typedef struct SiftStreamBatch
{
	uint16		n;
	const SiftVec *const *keys;
	int			nvals;			/* the aggregate slots */
	const SiftVec *const *val;	/* SVEC_I32, SVEC_I64 or SVEC_F64; NULL: the slot counts rows */
	const uint64 *const *filter;	/* the rows that pass the slot's FILTER, NULL: every row */
	const uint64 *mask;			/* the active rows, NULL: all n */
} SiftStreamBatch;
typedef bool (*SiftStreamNext) (void *src, SiftStreamBatch *out);
typedef struct SiftStreamVal
{
	uint64		n;
	uint64		n_nan;			/* of n, the NaNs of a numeric: its sum, its average and its max are NaN, and its min when every value is */
	SiftI128	sum;
	int64		min;
	int64		max;
	double		fsum;
	bool		fsum_overflow;	/* the sum of finite values overflowed: float8 sum and avg raise, count, min and max do not */
	double		fmin;
	double		fmax;
} SiftStreamVal;
typedef struct SiftStreamGroup
{
	int64		   *key;
	bool	   *key_nulls;
	uint64		rows;
	SiftStreamVal *v;
} SiftStreamGroup;
typedef struct SiftStreamRow
{
	int64		   *key;
	bool	   *key_nulls;
	int64		val;
	bool		val_null;
} SiftStreamRow;
typedef struct SiftPartCursor
{
	SiftStreamNext next;
	void	   *src;
	SiftStreamBatch batch;
	uint16		pos;
	bool		live;
} SiftPartCursor;
typedef struct SiftStreamExec
{
	SiftPartCursor *cursors;
	uint32		n_parts;
	int			nkeys;
	int			nvals;
	SiftStreamRow scratch[3];
	bool		descending;
	bool		rows_mode;		/* Top-N: every row is emitted, not grouped */
	bool		done;
	SiftStreamGroup cur_group;
	bool		has_cur_group;
	uint64		offset_count;
	uint64		limit_count;
	uint64		emitted;		/* the groups or rows out, those of the offset included */
	void		(*emit_group) (void *arg, const SiftStreamGroup *g);
	void		(*emit_row) (void *arg, const SiftStreamRow *r);
	void	   *arg;
} SiftStreamExec;
extern void sift_stream_init(SiftStreamExec *se, int nkeys, int nvals, bool descending, bool rows_mode, uint64 offset, uint64 limit,
							 void (*emit_group) (void *, const SiftStreamGroup *), void (*emit_row) (void *, const SiftStreamRow *),
							 void *arg);
extern void sift_stream_add_source(SiftStreamExec *se, SiftStreamNext next, void *src);
extern void sift_stream_free(SiftStreamExec *se);
#endif							/* SIFT_AGG_STREAM_EXEC_H */
