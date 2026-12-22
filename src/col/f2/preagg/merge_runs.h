#ifndef SIFT_PREAGG_MERGE_RUNS_H
#define SIFT_PREAGG_MERGE_RUNS_H

#include "col/f2/compact/lineage.h"
#include "col/f2/compact/transform_log.h"
#include "col/f2/derived/ledger_dir.h"
#include "col/f2/preagg/am.h"
#include "col/f2/preagg/merge_lookup.h"

typedef struct SiftMergeGranRun
{
	SiftDerivedRecord rec;
	SiftDerivedRecord out_rec;
	uint64		src_gen;
	uint32		src_idx, src_gran, out_gran, slot_off, span;
	bool		needs_rewrite, needs_corr, apply_dv, apply_cd, route_changed, dirty;
} SiftMergeGranRun;

/*
 * Build contiguous dirty and exact pass-through runs from a granule map.
 * Non-exact slots (lacking SIFT_CLNG_GRAN_EXACT) become dirty runs to rebuild;
 * exact runs are checked for lookup state, DV/CD alignment, and dict remaps.
 */
extern bool sift_merge_gran_dv_clean(const SiftDerivedRecord *r, const SiftCompactLineageGran *gmap,
									 uint32 out_gran, const SiftGranuleStateSec *folded_gs, uint32 src_gran_idx);
extern bool sift_merge_gran_clean(Relation index, const SiftDerivedRecord *r, const SiftCompactLineageSrc *src,
								  const SiftCompactLineageGran *gmap, uint32 out_gran, uint32 src_base, uint32 src_gran,
								  const SiftGranuleStateSec *folded_gs, uint64 att_bloom, bool relevant_fold, bool dv_miss);

extern bool sift_merge_sources_sliced(const SiftCompactLineageView *lin, const SiftDerivedLedger *previous);
extern int sift_merge_build_gran_runs(Relation index, const SiftPreaggIndexSpec *spec,
									  const SiftCompactLineageView *lin,
									  const SiftCompactLineageGran *gmap,
									  uint32 ng, uint32 ns,
									  const SiftGranuleStateSec *folded_gs,
									  bool relevant_fold,
									  const SiftTransformPreaggCorrs *corrs,
									  const SiftDerivedLedger *previous,
									  SiftMergeLookupPlan *lplan,
									  SiftMergeGranRun *runs,
									  bool *any_rewrite_out);
extern void sift_merge_emit_carried_run(Relation base_rel, const SiftPart *base_part,
										const SiftPartDesc *desc, const SiftGranuleDesc **dir,
										const SiftMergeGranRun *run, SiftDerivedBuild *build);
extern bool sift_merge_try_col_lineage_carry(const SiftPreaggIndexSpec *spec, const SiftPartDesc *desc,
											 const SiftCompactLineageView *lin, const SiftDerivedLedger *previous,
											 SiftDerivedBuild *build);

#endif
