#ifndef SIFT_F2_SCOPE_SIBLING_PREAGG_H
#define SIFT_F2_SCOPE_SIBLING_PREAGG_H

#include "postgres.h"
#include "utils/rel.h"

#include "col/f2/cube/meta.h"
#include "col/f2/f2.h"
#include "col/f2/scope/int.h"

typedef struct SiftF2ScopeSiblingPreagg SiftF2ScopeSiblingPreagg;

struct SiftPreaggCubeDesc;
struct SiftPreaggGroupHdr;

extern SiftF2ScopeSiblingPreagg *sift_f2s_sibling_preagg_open(Relation heap, Relation base, const SiftF2Store *store,
															  const SiftF2ScopeCfg *sc, int excl_leaf);
extern void sift_f2s_sibling_preagg_close(SiftF2ScopeSiblingPreagg *sp);
extern bool sift_f2s_part_preagg(void *arg, uint32 base_gidx, uint32 ngranules, SiftScopePreaggCellFn emit, void *ctx);
extern void sift_f2s_preagg_measures_to_leaves(const struct SiftPreaggCubeDesc *cd, const struct SiftPreaggGroupHdr *grp,
											   const int *meas_map, const SiftScopeShape *shape,
											   uint8 extra_zflags, SiftScopeLeafAgg *leaves);

#endif
