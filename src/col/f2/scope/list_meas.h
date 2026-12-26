#ifndef SIFT_F2_SCOPE_LIST_MEAS_H
#define SIFT_F2_SCOPE_LIST_MEAS_H

#include "col/f2/scope/int.h"

extern bool sift_f2s_list_value_leaf(const SiftF2Store *store, int leaf);
extern bool sift_f2s_lists_possible(const SiftF2Store *store, const SiftF2ScopeCfg *cfg);
extern bool sift_f2s_lists_of(SiftF2ScopeCfg *cfg, const SiftF2Store *store, const SiftScopeMeta *meta);
struct SiftScopeCursor;
struct SiftBuildSharedCodecs;

#endif
