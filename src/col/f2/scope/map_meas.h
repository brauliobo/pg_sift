#ifndef SIFT_F2_SCOPE_MAP_MEAS_H
#define SIFT_F2_SCOPE_MAP_MEAS_H

#include "utils/tuplesort.h"

#include "col/f2/scope/int.h"

extern int sift_f2s_map_key_leaf(const SiftF2Store *store, int val);
extern bool sift_f2s_maps_possible(const SiftF2Store *store, const SiftF2ScopeCfg *cfg);
extern bool sift_f2s_map_reads(const SiftF2Store *store, const SiftF2ScopeCfg *cfg, int leaf);
extern bool sift_f2s_bind_maps(SiftF2ScopeCfg *cfg, const SiftF2Store *store, const SiftScopeMapMeasures *maps);
extern bool sift_f2s_map_cuts_match(const SiftF2ScopeCfg *cfg, const SiftScopeMapMeasures *maps);
extern bool sift_f2s_maps_of(SiftF2ScopeCfg *cfg, const SiftF2Store *store, const SiftScopeMeta *meta);
extern bool sift_f2s_maps_match(const SiftF2ScopeCfg *cfg, const List *maps);
struct SiftScopeCursor;
extern void sift_f2s_maps_infer(struct SiftScopeCursor *scan, SiftF2ScopeCfg *cfg, SiftScopeMapMeasures *maps);
/* The inference in steps, for the participants of a parallel build: each counts the map keys of its parts into a sink, the leader sorts what they all counted and picks */
typedef void (*SiftF2sMapSink) (void *arg, const SiftScopeMapMeasure *m, uint64 count);
extern void sift_f2s_maps_count(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, SiftF2sMapSink sink, void *arg);
extern Tuplesortstate *sift_f2s_maps_sort(const SiftF2ScopeCfg *cfg);
extern void sift_f2s_maps_sort_put(void *sort, const SiftScopeMapMeasure *m, uint64 count);
extern void sift_f2s_maps_pick(Tuplesortstate *sort, const SiftF2Store *store, SiftF2ScopeCfg *cfg, SiftScopeMapMeasures *maps);
struct SiftBuildSharedCodecs;
extern bool sift_f2s_maps_from_p1(const SiftF2Store *store, const struct SiftBuildSharedCodecs *codecs, SiftF2ScopeCfg *cfg, SiftScopeMapMeasures *maps);
extern void sift_f2s_maps_want(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, uint32 map_mask, bool *want);
extern void sift_f2s_maps_decode(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, const SiftGranuleView *v, const uint16 *at, uint32 map_mask, SiftScopeRows *r);
extern bool sift_f2s_map_part_exact(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, const SiftScopeMapMeasure *m);
extern bool sift_f2s_maps_slot_complete(SiftF2ScopeParts *p, SiftF2ScopeSlot *s);
struct SiftF2PartDiff;
extern bool sift_f2s_maps_added_parts_ok(Relation rel, SiftF2Store *store, const SiftF2ScopeCfg *cfg,
										 const SiftManifestRead *mr, const struct SiftF2PartDiff *diff,
										 const SiftScopeMapMeasures *maps);
extern uint32 sift_f2s_maps_slab_exact(const SiftF2ScopeParts *p, const SiftRowBuf *rb, uint32 want, const SiftScopeSpan *span);
extern bool sift_f2s_maps_slab_complete(const SiftF2ScopeParts *p, const SiftRowBuf *rb, const SiftScopeSpan *span);
extern void sift_f2s_map_slab(const SiftF2ScopeParts *p, const SiftRowBuf *rb, int row, int m, int64 *value, uint8 *isnull);

#endif
