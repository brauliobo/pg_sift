/*
 * col/f2/scope/dims_int.h - internal helpers shared between dims.c (parts-based) and dims_p1.c (Phase 1 summary).
 */
#ifndef SIFT_F2_SCOPE_DIMS_INT_H
#define SIFT_F2_SCOPE_DIMS_INT_H

#include "col/f2/scope/dims.h"

#define SIFT_DIM_RAW_CAP (SIFT_SCOPE_DIMS_CAP * 2)

typedef struct SiftDimStrItem
{
	char	   *s;
	uint32		len;
	uint64		freq;
} SiftDimStrItem;

typedef struct SiftDimStrVec
{
	SiftDimStrItem *items;
	uint32		n;
	uint32		cap;
	Size		bytes;
	Size		max_bytes;
	uint32		max_items;
} SiftDimStrVec;

typedef struct SiftDimCand
{
	SiftScopeDimDesc desc;
	uint32		card;
	uint8		nflags;
	char		flag_str[3][SIFT_F2S_DIM_STR_MAX + 1];
	uint32		flag_len[3];
	uint32		ndict;
	SiftDimStrItem *dict;
} SiftDimCand;

extern Size sift_f2s_dim_dict_budget(const SiftF2ScopeCfg *cfg);
extern void sift_f2s_dim_vec_init(SiftDimStrVec *v, uint32 max_items, Size max_bytes);
extern bool sift_f2s_dim_vec_add(struct SiftCDict *seen, SiftDimStrVec *v, const char *s, uint32 len, uint64 freq, bool allow_overflow);
extern SiftDimCand sift_f2s_dim_build_arr_flags(int leaf, SiftDimStrItem *items, uint32 nitems);
extern SiftDimCand sift_f2s_dim_build_dict_cand(int leaf, const SiftDimStrItem *items, uint32 nitems);
/* Select dims and build the shared dictionary; false when dictionary bytes exceed the build memory budget */
extern bool sift_f2s_dims_finalize(SiftDimCand *raw, uint32 nraw, SiftF2ScopeCfg *cfg,
								   SiftScopeBuildSpec *spec, SiftScopeDimPlan *plan);
extern bool sift_f2s_dim_leaf_exact_all(SiftF2ScopeParts *p, int leaf);
extern bool sift_f2s_dim_key_exists_selective(SiftF2ScopeParts *p, int leaf);
extern int64 sift_f2s_plan_dict_find(const SiftScopeDimPlan *plan, const char *s, uint32 len);
extern void sift_f2s_dims_reset(SiftF2ScopeCfg *cfg, SiftScopeBuildSpec *spec, SiftScopeDimPlan *plan);

#endif							/* SIFT_F2_SCOPE_DIMS_INT_H */
