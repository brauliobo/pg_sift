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

static inline Size
sift_f2s_dim_plan_bytes(const SiftScopeDimPlan *plan)
{
	Size		total = 0;

	if (plan != NULL)
		for (uint32 k = 0; k < plan->ndict; k++)
			total += plan->dict_len[k];
	return total;
}

struct FileSet;
extern void sift_f2s_dim_plan_pack(const SiftScopeDimPlan *plan, uint32 *lens_out, char *data_out);
extern void sift_f2s_dim_plan_unpack(uint32 n, const uint32 *lens, char *data, SiftScopeDimPlan *plan);
extern void sift_f2s_dim_plan_write_fs(struct FileSet *fs, const char *name, const SiftScopeDimPlan *plan);
extern void sift_f2s_dim_plan_read_fs(struct FileSet *fs, const char *name, uint32 n, Size dbytes, SiftScopeDimPlan *plan);

extern bool sift_f2s_dims_append(SiftF2ScopeParts *p, SiftScopeBuildSpec *spec, SiftScopeDimPlan *plan);

/* Discover low-cardinality dims + rollups from the parts of p; updates cfg, spec and plan */
struct SiftScopeCursor;
extern bool sift_f2s_dim_zones(const SiftF2Store *store, const SiftF2ScopeCfg *cfg, int leaf);
extern void sift_f2s_dims_infer(struct SiftScopeCursor *scan, SiftF2ScopeCfg *cfg, SiftScopeBuildSpec *spec, SiftScopeDimPlan *plan);
/* Discover low-cardinality dims + rollups from Phase 1 summary (build_fused.c); false when Phase 1 cannot decide exactly */
struct SiftBuildSharedCodecs;
extern bool sift_f2s_dims_from_p1(const SiftF2Store *store, const struct SiftBuildSharedCodecs *codecs,
								  SiftF2ScopeCfg *cfg, int excl_leaf, SiftScopeBuildSpec *spec, SiftScopeDimPlan *plan);
/* Verify that spec's inferred dims remain exact and valid on the written parts p without reading granules */
extern bool sift_f2s_dims_hold(SiftF2ScopeParts *p, const SiftF2ScopeCfg *cfg, const SiftScopeBuildSpec *spec);
/* Seed b->dict with the canonical dictionary built by sift_f2s_dims_infer */
extern void sift_f2s_dims_seed(SiftScopeBuild *b, const SiftScopeDimPlan *plan);
/* Bind cfg's dims and rollups from a stored SiftScopeMeta (used on open and refresh) */
extern void sift_f2s_dims_of(SiftF2ScopeCfg *cfg, const SiftF2Store *store, const SiftScopeMeta *meta);
/* Whether leaf is read by any candidate scope dimension (for update/delta tracking) */
extern bool sift_f2s_dim_reads(const SiftF2Store *store, const SiftF2ScopeCfg *cfg, int leaf);
/* Mark physical columns needed to decode dims in dim_mask */
extern void sift_f2s_dims_want(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, uint32 dim_mask, bool *want);
/* Decode all dims in dim_mask from granule v into r->dim[] */
extern void sift_f2s_dims_decode(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, const SiftGranuleView *v, const uint16 *at, uint32 nsel, uint32 dim_mask, SiftScopeRows *r);
/* Decode dim d for row of L0 slab rb */
extern int64 sift_f2s_dim_slab(SiftF2ScopeParts *p, const SiftRowBuf *rb, int row, int d);
/* Resolve string (s, len) to its canonical scope dictionary code, or -1 if unseen */
extern int64 sift_f2s_dim_canon_str(SiftF2ScopeParts *p, const char *s, uint32 len);
/* The dims of want whose L0 slab rb values carry no unexpected variant tags */
extern uint32 sift_f2s_dims_slab_exact(const SiftF2ScopeParts *p, const SiftRowBuf *rb, uint32 want);
/* Populate dim/rollup descriptors of SiftF2ScopeLayout from stored SiftScopeMeta */
extern void sift_f2s_dims_layout(const SiftF2Store *store, const SiftScopeMeta *meta, SiftF2ScopeLayout *out);

#endif							/* SIFT_F2_SCOPE_DIMS_H */
