/*
 * col/f2/preagg/overlay_rs.h - the sift-f2-preagg entry points behind the condition, correction, quantile and global rollup glue.
 */
#ifndef SIFT_PREAGG_OVERLAY_RS_H
#define SIFT_PREAGG_OVERLAY_RS_H

#include "col/f2/derived/derived.h"
#include "col/f2/preagg/cond_stream.h"
#include "col/f2/preagg/v2.h"

typedef enum SiftCondLiteralKind
{
	SIFT_LIT_NONE = 0,
	SIFT_LIT_INT,
	SIFT_LIT_BOOL,
	SIFT_LIT_TEMPORAL,
	SIFT_LIT_NUMERAL,
	SIFT_LIT_FLOAT,
	SIFT_LIT_TEXT
} SiftCondLiteralKind;

typedef struct SiftCondLiteral
{
	int			kind;			/* SiftCondLiteralKind */
	int64		i;
	double		f;
	const char *s;
	size_t		len;
} SiftCondLiteral;

typedef struct SiftGlobalTally
{
	uint64		total_nrows;
	uint64		largest;
	int			retained;
	int			added;
} SiftGlobalTally;

typedef enum SiftGlobalStep
{
	SIFT_GLOBAL_DROP = 0,
	SIFT_GLOBAL_REUSE,
	SIFT_GLOBAL_SUBTRACT_MEMBERS,
	SIFT_GLOBAL_SUBTRACT_ROWS
} SiftGlobalStep;

extern uint8 sift_preagg_cond_op(const char *name, bool flipped);
extern bool sift_preagg_cond_value(SiftPreaggCondTerm *term, uint8 store, uint8 type, const SiftCondLiteral *lit);
extern uint16 sift_preagg_excluded_cap(uint32 nrows);
extern int	sift_preagg_merge_excluded(const uint16 *a, int na, const uint16 *b, int nb, uint32 nrows, uint16 *out);
extern void sift_preagg_mask_rows(const uint16 *rows, int n, uint64 *dead);
extern int	sift_preagg_quantile_sketch_column(const SiftPreaggCubeDesc *cube, const SiftPreaggSketchSpec *specs, int leaf);
extern bool sift_preagg_quantile_granules(const SiftDerivedRecord *record, uint32 ngranules, uint32 *first, uint32 *end);
extern bool sift_preagg_quantile_record(const SiftDerivedRecord *record, bool granule_links, uint32 *granule, int *members);
extern bool sift_preagg_quantile_global_covers(const SiftDerivedRecord *global, int members, int parts, uint64 linked_rows);
extern bool sift_preagg_global_keep_root(bool missing, bool invalidated, int repacked, int deltas);
extern bool sift_preagg_global_partial_carries(const SiftDerivedRecord *record, bool keep_root);
extern void sift_preagg_global_tally_add(SiftGlobalTally *tally, const SiftDerivedRecord *record);
extern bool sift_preagg_global_incremental(const SiftGlobalTally *tally, int old_members, int repacked, bool has_prior);
extern int	sift_preagg_global_step(const SiftGlobalTally *tally, bool incremental, bool has_prior, bool merge_only,
									int old_members, int deltas);
extern int	sift_preagg_global_merge_inputs(const SiftGlobalTally *tally, bool incremental);

#endif							/* SIFT_PREAGG_OVERLAY_RS_H */
