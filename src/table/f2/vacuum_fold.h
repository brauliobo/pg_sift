#ifndef SIFT_TABLE_F2_VACUUM_FOLD_H
#define SIFT_TABLE_F2_VACUUM_FOLD_H

#include "postgres.h"
#include "access/transam.h"
#include "utils/relcache.h"

#include "col/f2/f2.h"

extern FullTransactionId sift_vac_cutoff_fx(FullTransactionId next, TransactionId xid);
extern void sift_vac_compact_chunks(Relation rel, SiftF2Store *store, const SiftPartitionEntry *e,
									const SiftPartDesc *parts, int np, const uint64 *gens, int ngens,
									bool keep_dead, FullTransactionId oldest_fx, uint64 *rewrite_left);

#endif
