#ifndef SIFT_PREAGG_CD_STAMP_H
#define SIFT_PREAGG_CD_STAMP_H

#include "col/f2/compact/lineage.h"
#include "col/f2/part/ffi.h"
#include "col/f2/preagg/am.h"
#include "col/f2/rowbuf/rowbuf.h"
#include "core/f2/col_delta/col_delta.h"

typedef struct SiftPreaggCdDigest
{
	uint64		delta_cut;
	uint64		h0;
	uint64		h1;
} SiftPreaggCdDigest;

static inline bool
sift_preagg_cd_equal(SiftPreaggCdDigest a, SiftPreaggCdDigest b)
{
	return a.h0 == b.h0 && a.h1 == b.h1;
}

static inline uint64
sift_preagg_inputs_att_bloom(const Bitmapset *inputs, const SiftF2Store *store)
{
	uint64		bloom = 0;

	for (int leaf = -1; (leaf = bms_next_member(inputs, leaf)) >= 0;)
	{
		bloom |= sift_cd_att_bit(sift_f2_delta_attnum(store, leaf));
		bloom |= sift_cd_att_bit(sift_f2_delta_attnum(store, store->att_first[store->leaf_attno[leaf]]));
	}
	return bloom;
}

extern SiftPreaggCdDigest sift_preagg_cd_granule_digest(const SiftColDeltaGranMap *gm, uint64 att_bloom,
														const Bitmapset *inputs, const SiftF2Store *store);
extern SiftGranuleStateSec *sift_preagg_cd_read(Relation index, const SiftDerivedRecord *record, const SiftPart *part);
extern SiftColDeltaPartMap *sift_preagg_cd_prior_granule(Relation base, const SiftPartitionEntry *entry,
														 const SiftPartTailView *tail, uint64 version,
														 uint64 part_gen, uint32 ngranules, uint32 g, Snapshot snap,
														 uint64 att_bloom, const Bitmapset *inputs,
														 const SiftF2Store *store, SiftPreaggCdDigest applied);

#endif
