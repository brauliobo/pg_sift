#ifndef SIFT_TWO_PREAGG_DERIVED_H
#define SIFT_TWO_PREAGG_DERIVED_H

#include "col/f2/agg/two_preagg_int.h"
#include "col/f2/lookup/sec.h"
#include "col/f2/agg/preagg_source.h"

typedef struct SiftDerivedListBindCtx
{
	const UnRun *u;
	const SiftTwoExtPlan *ext;
	MemoryContext cache_cx;
	List	   *qual_cache;
	List	   *mvcc_cache;
	bool		static_quals_ready;
	List	   *static_quals_canon;
	List	   *validations;
	SiftMemTracker *validation_mem;
} SiftDerivedListBindCtx;

extern SiftDerivedListPart *sift_derived_list_bind_part(SiftDerivedListBindCtx *lctx, const SiftF2GranOffer *o,
														Relation source, const SiftPart *part,
														const SiftPreaggStored *stored, const SiftDerivedRecord *record);
extern int	sift_derived_list_elem_leaf(const UnRun *u, const SiftTwoExtPlan *ext, const SiftF2GranOffer *o,
										const SiftDerivedListPart *derived, int col);
extern bool sift_derived_list_gran_ok(const SiftDerivedListPart *derived, const SiftPreaggPredBind *pbind,
									  const SiftF2GranOffer *o);
extern bool sift_derived_list_granule_current(SiftDerivedListBindCtx *lctx, SiftDerivedListPart *lookup,
											  const SiftF2GranOffer *o, const SiftDerivedRecord *record);
extern void sift_derived_list_close_validations(List *validations);
extern bool sift_derived_list_mvcc_cached(List **cache, MemoryContext cache_cx, SiftDerivedListPart *dlp, Snapshot snap);
extern void sift_derived_list_close_mvcc_cache(List *mvcc_cache);

extern void two_preagg_bind_granule(TwoPreaggCtx *ctx, const SiftF2GranOffer *o);
extern bool two_preagg_bind_or_try_granule(TwoPreaggCtx *ctx, const SiftF2GranOffer *o, TwoPreaggTryFn try_fn);
extern void two_preagg_open_stored(TwoPreaggCtx *ctx);
extern void two_preagg_close_stored(TwoPreaggCtx *ctx);
extern void two_preagg_add_derived_cube(TwoPreaggCtx *ctx, const TwoPartBind *cube);
extern int two_preagg_elem_leaf(const TwoPreaggCtx *ctx, const SiftF2GranOffer *o, const TwoPartBind *pb, int col);
extern bool two_preagg_derived_gran_ok(const TwoPartBind *pb, const SiftF2GranOffer *o);
extern Relation two_preagg_read_rel(const TwoPartBind *pb, const SiftF2GranOffer *o);

typedef enum TwoLabelNulls
{
	TWO_LABEL_NONE,				/* no group of the granules has the pair's split label NULL */
	TWO_LABEL_UNSELECTED,		/* only groups that the cell filters drop, or the cells must tell */
	TWO_LABEL_SELECTED			/* a group that the cell filters keep */
} TwoLabelNulls;

extern TwoLabelNulls two_preagg_pair_label_nulls(const TwoPreaggCtx *ctx, const TwoPartBind *pb, const SiftF2GranOffer *o);
extern bool two_preagg_derived_keys_match(const UnRun *u, const SiftTwoExtPlan *ext, const SiftF2GranOffer *o, const SiftDerivedListHdr *h);
extern bool two_preagg_prune_stored_static(TwoPreaggCtx *ctx, Relation host);
extern bool two_preagg_cube_has_month(const SiftPreaggCubeDesc *cd);
extern bool two_preagg_stored_has_monthly_dim(const SiftPreaggStored *st);
extern bool two_preagg_ctx_needs_hybrid_month(const TwoPreaggCtx *ctx);

#endif
