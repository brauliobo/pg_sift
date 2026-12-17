#ifndef SIFT_TWO_PREAGG_DERIVED_H
#define SIFT_TWO_PREAGG_DERIVED_H

#include "col/f2/agg/two_preagg_int.h"
#include "col/f2/lookup/sec.h"
#include "col/f2/agg/preagg_source.h"

extern void two_preagg_bind_granule(TwoPreaggCtx *ctx, const SiftF2GranOffer *o);
extern bool two_preagg_bind_or_try_granule(TwoPreaggCtx *ctx, const SiftF2GranOffer *o, TwoPreaggTryFn try_fn);
extern void two_preagg_open_stored(TwoPreaggCtx *ctx);
extern void two_preagg_close_stored(TwoPreaggCtx *ctx);
extern void two_preagg_add_derived_cube(TwoPreaggCtx *ctx, const TwoPartBind *cube);
extern int two_preagg_elem_leaf(const TwoPreaggCtx *ctx, const SiftF2GranOffer *o, const TwoPartBind *pb, int col);
extern bool two_preagg_derived_gran_ok(const TwoPartBind *pb, const SiftF2GranOffer *o);
extern bool two_preagg_derived_keys_match(const TwoPreaggCtx *ctx, const SiftF2GranOffer *o, const SiftDerivedListHdr *h);

#endif
