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

#endif							/* SIFT_F2_SCOPE_DIMS_INT_H */
