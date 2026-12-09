#ifndef SIFT_DERIVED_LEDGER_DIR_H
#define SIFT_DERIVED_LEDGER_DIR_H

#include "col/f2/derived/derived.h"

extern void sift_derived_dir_read(Relation index, const SiftColMetaPageData *meta, SiftDerivedLedger *ledger, bool header_only,
								  SiftDerivedRecord *first);
extern BlockNumber sift_derived_dir_write(Relation index, const SiftDerivedLedger *ledger,
										  const SiftDerivedLedger *previous, uint64 gen,
										  SiftUncommittedGuard *guard, BlockNumber **blocks, int *nblocks);

#endif
