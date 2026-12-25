/*
 * col/f2/scope/dims_int.h - internal helpers shared between dims.c (parts-based) and dims_p1.c (Phase 1 summary).
 */
#ifndef SIFT_F2_SCOPE_DIMS_INT_H
#define SIFT_F2_SCOPE_DIMS_INT_H

#include "col/f2/scope/dims.h"
#include "host_pg/ffi_pg.h"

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

/* The part and granule a dimension read stands on: the parts of a cursor (scan) or the resident ones of a refresh */
typedef struct F2bDimReader
{
	struct SiftScopeCursor *scan;
	SiftF2ScopeParts *resident;
	MemoryContext scratch;
	MemoryContext seen_cx;
	SiftF2ScopeParts *p;
	struct SiftF2ScopeSlot *s;
	struct SiftPart *part;
	int			phys;
	int			pphys;
} F2bDimReader;

typedef struct F2bDimStats
{
	uint64		nrows;
	uint64		nnull;
	int64		min;
	int64		max;
	uint32		nsamples;
	bool		range;
} F2bDimStats;

typedef enum F2bDimPartState
{
	F2B_DIM_PART_SKIP,
	F2B_DIM_PART_UNREADABLE,
	F2B_DIM_PART_DICTIONARY,
	F2B_DIM_PART_GRANULES,
} F2bDimPartState;

typedef struct F2bDimPart
{
	const char *dict_bytes;
	const uint32 *dict_off;
	uint32		len;
	uint8		state;
} F2bDimPart;

typedef struct F2bDimInfer
{
	const struct DimColMetaFfi *cols;
	const int32 *explicit_leaves;
	uint32		ncols;
	uint32		nexplicit;
	Size		dict_budget;
	int32		member_leaf;
	int32		time_leaf;
	int32		dual_excl_leaf;
	uint32		max_candidates;
	bool		explicit_dims;
	bool		is_table;
} F2bDimInfer;

StaticAssertDecl(sizeof(F2bDimStats) == 40, "F2bDimStats Rust ABI parity");
StaticAssertDecl(sizeof(F2bDimPart) == 24, "F2bDimPart Rust ABI parity");
StaticAssertDecl(sizeof(F2bDimInfer) == 56, "F2bDimInfer Rust ABI parity");

extern SiftStatus sift_f2b_dim_stats(F2bDimReader *r, uint32 leaf, F2bDimStats *out, SiftErrBuf *err);
extern SiftStatus sift_f2b_dim_sample(F2bDimReader *r, uint32 sample, uint32 leaf, const int64 **vals, const bool **nulls, uint32 *n, bool *readable, SiftErrBuf *err);
extern uint32 sift_f2b_dim_nparts(const F2bDimReader *r);
extern SiftStatus sift_f2b_dim_part(F2bDimReader *r, uint32 i, uint32 leaf, bool is_child, F2bDimPart *out, SiftErrBuf *err);
extern SiftStatus sift_f2b_dim_granule(F2bDimReader *r, uint32 off, const struct SiftStrCell **cells, uint32 *n, SiftErrBuf *err);
extern SiftStatus sift_f2b_dim_stored_str(F2bDimReader *r, uint32 code, const char **s, uint32 *len, SiftErrBuf *err);
extern SiftStatus sift_f2b_dim_seen_begin(F2bDimReader *r, struct SiftCDict **seen, SiftErrBuf *err);
extern void sift_f2b_dim_seen_end(F2bDimReader *r);

extern SiftStatus sift_rs_f2b_dims_infer(const F2bDimInfer *in, F2bDimReader *r, SiftDimCand *raw, uint32 *nraw, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_dims_append(F2bDimReader *r, const uint32 *leaves, uint32 nleaves, uint32 stored, struct SiftCDict *seen, SiftDimStrVec *vec, bool *ok, SiftErrBuf *err);

extern Size sift_f2s_dim_dict_budget(const SiftF2ScopeCfg *cfg);
extern void sift_f2s_dim_vec_init(SiftDimStrVec *v, uint32 max_items, Size max_bytes);
/* Select dims and build the shared dictionary; false when dictionary bytes exceed the build memory budget */
extern bool sift_f2s_dims_finalize(SiftDimCand *raw, uint32 nraw, SiftF2ScopeCfg *cfg,
								   SiftScopeBuildSpec *spec, SiftScopeDimPlan *plan);
extern bool sift_f2s_dim_leaf_exact_all(SiftF2ScopeParts *p, int leaf);
extern bool sift_f2s_dim_key_exists_selective(SiftF2ScopeParts *p, int leaf);
extern int64 sift_f2s_plan_dict_find(const SiftScopeDimPlan *plan, const char *s, uint32 len);
extern void sift_f2s_dims_reset(SiftF2ScopeCfg *cfg, SiftScopeBuildSpec *spec, SiftScopeDimPlan *plan);

#endif							/* SIFT_F2_SCOPE_DIMS_INT_H */
