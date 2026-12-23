#ifndef SIFT_F2_SCOPE_LIST_MEAS_H
#define SIFT_F2_SCOPE_LIST_MEAS_H

#include "col/f2/scope/int.h"

extern bool sift_f2s_list_value_leaf(const SiftF2Store *store, int leaf);
extern bool sift_f2s_lists_possible(const SiftF2Store *store, const SiftF2ScopeCfg *cfg);
extern bool sift_f2s_list_reads(const SiftF2Store *store, const SiftF2ScopeCfg *cfg, int leaf);
extern bool sift_f2s_bind_lists(SiftF2ScopeCfg *cfg, const SiftF2Store *store, const SiftScopeListMeasures *lists);
extern bool sift_f2s_lists_buckets_match(const SiftF2Store *store, const SiftF2ScopeCfg *base, const SiftScopeMeta *meta);
extern bool sift_f2s_lists_of(SiftF2ScopeCfg *cfg, const SiftF2Store *store, const SiftScopeMeta *meta);
struct SiftScopeCursor;
extern void sift_f2s_lists_infer(struct SiftScopeCursor *scan, SiftF2ScopeCfg *cfg, SiftScopeListMeasures *lists);
struct SiftBuildSharedCodecs;
extern bool sift_f2s_lists_from_p1(const SiftF2Store *store, const struct SiftBuildSharedCodecs *codecs, SiftF2ScopeCfg *cfg, SiftScopeListMeasures *lists);
extern void sift_f2s_lists_want(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, SiftMeasMask list_mask, bool *want);
extern void sift_f2s_lists_decode(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, const SiftGranuleView *v, const uint16 *at, SiftMeasMask list_mask, SiftScopeRows *r);
extern bool sift_f2s_leaf_path_exact(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, int leaf);
extern bool sift_f2s_list_part_exact(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, SiftMeasMask list_mask);
extern SiftMeasMask sift_f2s_lists_slab_exact(const SiftF2ScopeParts *p, const SiftRowBuf *rb, SiftMeasMask want, const SiftScopeSpan *span);
extern void sift_f2s_list_slab(const SiftF2ScopeParts *p, const SiftRowBuf *rb, int row, int m, int64 *value, uint8 *isnull);

#endif
