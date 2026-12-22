#ifndef SIFT_F2_SCOPE_LIST_CUBE_H
#define SIFT_F2_SCOPE_LIST_CUBE_H

#include "col/f2/cube/list_cube.h"
#include "col/f2/scope/int.h"

struct SiftScopeCursor;

extern uint16 sift_f2s_list_cube_detect(const SiftF2Store *store, const SiftF2ScopeCfg *cfg,
										SiftScopeListCubeGroup *groups);
extern void sift_f2s_list_cube_attach(struct SiftScopeCursor *scan, SiftScopeBuild *b, bool legacy_f2,
									  int excl_leaf, uint32 first, uint32 end,
									  uint32 key_shard_id, uint32 key_shard_n, StringInfo buf);
extern void sift_f2s_list_cube_layout(const SiftScopeMeta *meta, SiftF2ScopeLayout *out);

#endif
