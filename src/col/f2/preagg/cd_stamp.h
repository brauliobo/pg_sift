#ifndef SIFT_PREAGG_CD_STAMP_H
#define SIFT_PREAGG_CD_STAMP_H

#include "col/f2/compact/lineage.h"
#include "col/f2/part/granule_state.h"
#include "col/f2/preagg/am.h"
#include "col/f2/rowbuf/rowbuf.h"
#include "core/f2/col_delta/col_delta.h"

#define SIFT_PREAGG_CD_MAGIC UINT32_C(0x50434431)

typedef struct SiftPreaggCdDigest
{
	uint64		delta_cut;
	uint64		h0;
	uint64		h1;
} SiftPreaggCdDigest;

typedef struct SiftPreaggCdEntry
{
	uint32		slot;
	uint32		pad;
	uint64		h0;
	uint64		h1;
} SiftPreaggCdEntry;

typedef struct SiftPreaggCdLegacySec
{
	uint32		magic;
	uint32		count;
	SiftPreaggCdEntry entries[FLEXIBLE_ARRAY_MEMBER];
} SiftPreaggCdLegacySec;

static inline bool
sift_preagg_cd_is_zero(SiftPreaggCdDigest d)
{
	return d.h0 == 0 && d.h1 == 0;
}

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

static inline bool
sift_preagg_input_has_att(const Bitmapset *inputs, const SiftF2Store *store, int attno)
{
	for (int leaf = -1; (leaf = bms_next_member(inputs, leaf)) >= 0;)
		if (store->leaf_attno[leaf] == attno)
			return true;
	return false;
}

extern SiftPreaggCdDigest *sift_preagg_cd_begin(const SiftColDeltaPartMap *cd_map, uint32 ng);
extern SiftPreaggCdDigest sift_preagg_cd_granule_digest(const SiftColDeltaGranMap *gm, uint64 att_bloom,
														const Bitmapset *inputs, const SiftF2Store *store);
extern SiftGranuleStateSec *sift_preagg_cd_read(Relation index, const SiftDerivedRecord *record, const SiftPart *part);
extern SiftPreaggCdDigest sift_preagg_cd_slot(const SiftGranuleStateSec *sec, uint32 slot);
extern void *sift_preagg_cd_serialize(const SiftPreaggCdDigest *digests, const struct SiftDv *dv, uint64 dv_gen,
									  bool dv_settled, uint32 start, uint32 ng, bool *has_delta, uint64 *len);
extern bool sift_preagg_dv_source_aligned(Relation index, const SiftDerivedLedger *previous,
										  const SiftCompactLineageSrc *s);
extern bool sift_preagg_cd_folded_matches(Relation index, const SiftDerivedRecord *r, const SiftCompactLineageSrc *s,
										  uint32 src_gran_base, uint32 start_g, uint32 span,
										  const SiftGranuleStateSec *folded_gs, uint64 att_bloom,
										  bool relevant_fold, bool dv_aligned);
extern SiftColDeltaPartMap *sift_preagg_cd_load_part(Relation base, const SiftPlanSnapshot *plan, uint32 part_id,
													 uint64 part_gen, uint32 ngranules, uint64 att_bloom);
extern SiftColDeltaPartMap *sift_preagg_cd_prior_granule(Relation base, const SiftPartitionEntry *entry,
														 const SiftPartTailView *tail, uint64 version,
														 uint64 part_gen, uint32 ngranules, uint32 g, Snapshot snap,
														 uint64 att_bloom, const Bitmapset *inputs,
														 const SiftF2Store *store, SiftPreaggCdDigest applied);
extern bool sift_preagg_cd_apply_rowbuf(SiftRowBuf *rb, const SiftF2Store *store, const SiftColDeltaGranMap *gm,
										const bool *want, uint32 nrows);
extern bool sift_preagg_cd_record_current(Relation index, const SiftDerivedBase *base, const SiftPreaggIndexSpec *spec,
										  const SiftDerivedRecord *record, const SiftColDeltaPartMap *cd_map,
										  uint32 start, uint32 ng);
extern bool sift_preagg_cd_source_current(Relation index, const SiftDerivedBase *base, const SiftPreaggIndexSpec *spec,
										  const SiftPlanSnapshot *plan, const SiftDerivedLedger *ledger,
										  const SiftDerivedSourcePart *source);
extern uint32 sift_preagg_cd_dirty_granules(Relation index, const SiftDerivedBase *base, const SiftPreaggIndexSpec *spec,
											const SiftPlanSnapshot *plan, const SiftDerivedLedger *ledger,
											const SiftDerivedSourcePart *source, uint64 *dirty_bits);
extern void *sift_preagg_rollup_partials(Relation index, const SiftPreaggIndexSpec *spec, const SiftDictEnc *const *dicts,
										 uint32 ng, uint64 rows, uint32 granule_rows, uint8 level,
										 SiftSecInput partials, uint64 *out_len);
extern const struct SiftDv *sift_preagg_cd_part_dv(Relation index, const SiftDerivedRecord *old,
												   const SiftGranuleDesc *dir, uint32 ng);
extern bool sift_preagg_dicts_match(Relation index, const SiftDerivedRecord *old, const SiftPart *part,
									const SiftPreaggIndexSpec *spec, const Bitmapset *local,
									const SiftDictEnc *const *dicts);
extern bool sift_preagg_image_deletes_preserved(Relation index, const SiftDerivedRecord *old_rec, const SiftPart *part,
												const struct SiftDv *old, uint32 base_g, const struct SiftDv *dv,
												const SiftDerivedBase *base, const SiftPreaggIndexSpec *spec,
												const SiftColDeltaPartMap *cd_map, const Bitmapset *local_dicts,
												const Bitmapset *pred_attrs, uint32 start, uint32 stop);

#endif
