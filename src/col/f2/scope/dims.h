/*
 * col/f2/scope/dims.h - low-cardinality scope dimensions (INT, DICT, KEY_EXISTS, ARR_FLAGS)
 * and multi-column rollups: discovery from parts, canonical dictionary seeding, granule/slab
 * decoding, and SiftF2ScopeLayout population.
 */
#ifndef SIFT_F2_SCOPE_DIMS_H
#define SIFT_F2_SCOPE_DIMS_H

#include "col/f2/scope/int.h"
#include "core/store/ops.h"

#define SIFT_F2S_DIM_MAX_CARD		SIFT_SCOPE_DIM_VALUES
/* Memory budget bounds for the shared scope dimension dictionary (default: min(build_mem / 16, 4 MiB)) */
#define SIFT_F2S_DIM_DICT_MEM_MAX	(UINT64CONST(4) << 20)
#define SIFT_F2S_DIM_DICT_MEM_MIN	((Size) (384 * SIFT_F2S_DIM_STR_MAX))
#define SIFT_F2S_ROLLUP_MAX_PROD	128
#define SIFT_F2S_DIM_CELL_BUDGET	128
#define SIFT_F2S_CUBE_CELL_BUDGET	320
#define SIFT_F2S_AUTO_ROLLUPS_CAP	3
#define SIFT_F2S_DIM_STR_MAX		63

/* Discovered canonical dictionary for pre-seeding SiftScopeBuild (serial & parallel) */
typedef struct SiftScopeDimPlan
{
	uint32		ndict;
	char	  **dict_str;
	uint32	   *dict_len;
	struct SiftCDict *lookup;	/* code of a string when dict_str is in code order rather than sorted */
} SiftScopeDimPlan;

struct FileSet;

extern bool sift_f2s_dims_append(SiftF2ScopeParts *p, SiftScopeBuildSpec *spec, SiftScopeDimPlan *plan);

/* Discover low-cardinality dims + rollups from the parts of p; updates cfg, spec and plan */
struct SiftScopeCursor;
/* Discover low-cardinality dims + rollups from Phase 1 summary (build_fused.c); false when Phase 1 cannot decide exactly */
struct SiftBuildSharedCodecs;
/* Bind cfg's dims and rollups from a stored SiftScopeMeta (used on open and refresh) */
extern void sift_f2s_dims_of(SiftF2ScopeCfg *cfg, const SiftF2Store *store, const SiftScopeMeta *meta);

#endif							/* SIFT_F2_SCOPE_DIMS_H */
