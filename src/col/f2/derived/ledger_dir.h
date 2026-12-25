#ifndef SIFT_DERIVED_LEDGER_DIR_H
#define SIFT_DERIVED_LEDGER_DIR_H

#include "col/f2/derived/derived.h"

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

extern bool sift_derived_epochs_current(Relation index, const SiftDerivedLedger *ledger, const SiftDerivedLedger *check);
extern void sift_derived_previous(Relation index, const SiftColMetaPageData *meta, SiftDerivedLedger *ledger);
extern void sift_derived_output_put(SiftDerivedOutput *out, const SiftDerivedRecord *r);
extern void sift_derived_output_end(SiftDerivedBuild *build);
extern void sift_derived_dir_read(Relation index, const SiftColMetaPageData *meta, SiftDerivedLedger *ledger, bool header_only,
								  SiftDerivedRecord *first);
struct SiftU64Set;

extern bool sift_derived_dir_wants_v4(const SiftDerivedLedger *ledger, const SiftDerivedLedger *previous);
extern BlockNumber sift_derived_dir_write(Relation index, const SiftDerivedLedger *ledger,
										  const SiftDerivedLedger *previous, uint64 gen,
										  SiftUncommittedGuard *guard, BlockNumber **blocks, int *nblocks,
										  BlockNumber below);
extern uint32 sift_derived_dir_touched_pages(const SiftDerivedLedger *previous,
											 const SiftDerivedRecord *records,
											 const struct SiftU64Set *moved_gens,
											 BlockNumber below);

#endif
