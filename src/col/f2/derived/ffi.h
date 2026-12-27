#ifndef SIFT_COL_F2_DERIVED_FFI_H
#define SIFT_COL_F2_DERIVED_FFI_H

#include "col/f2/drop/parts.h"
#include "table/f2/vm/vm.h"
#include "col/f2/derived/derived.h"
#include "col/f2/proj/proj.h"

extern SiftColValue sift_derived_cell_value(const SiftCell *cell, int kind);

typedef struct SiftDerivedOutput
{
	struct SiftSpool *records;
	struct SiftBlockSort *sort;
	struct SiftSpool *pending;
	int			written;
	uint64 last_gen;
	bool lookup_refs;
	bool has_slices;
	bool has_contrib_nodes;
} SiftDerivedOutput;

typedef struct SiftDerivedCursor SiftDerivedCursor;

extern SiftDerivedCursor *sift_derived_cursor_open(Relation index, const SiftColMetaPageData *meta, SiftDerivedLedger *ledger);
extern const SiftDerivedRecord *sift_derived_cursor_find(SiftDerivedCursor *cursor, const SiftDerivedLedger *ledger,
														uint64 gen, uint32 granule, bool baseline);

extern void sift_derived_dir_read(Relation index, const SiftColMetaPageData *meta, SiftDerivedLedger *ledger, bool header_only,
								  SiftDerivedRecord *first);
struct SiftU64Set;

extern bool sift_derived_proj_spec(Relation index, const SiftDerivedBase *base, const SiftProjColumns *cols, SiftProjSpec *spec, bool creating);

#endif
