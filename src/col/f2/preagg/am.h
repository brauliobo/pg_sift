#ifndef SIFT_PREAGG_AM_H
#define SIFT_PREAGG_AM_H

#include "col/f2/derived/derived.h"
#include "col/f2/preagg/cond_stream.h"
#include "col/f2/preagg/contrib_tree.h"
#include "col/f2/preagg/merge.h"
#include "col/f2/lookup/decl.h"

#define SIFT_DERIVED_BATCH_DV (UINT32_C(1) << 8)
#define SIFT_DERIVED_BATCH_CD (UINT32_C(1) << 12)
#define SIFT_DERIVED_PART_PARTIALS (UINT32_C(1) << 11)

typedef struct SiftPreaggIndexOptions
{
	SiftDerivedOptions common;
	int         measures;
	int         sketches;
	int         unnest;
	int         dims;
	int         list_lookup;
	int         element_enum;
	int         grouping_sets;
	int         granularity;
} SiftPreaggIndexOptions;

typedef struct SiftPreaggIndexSpec
{
	SiftPreaggGranularity granularity;
	SiftPreaggPlan plan;
	int         group_leaf;
	Bitmapset  *dict_leaves;
	Bitmapset  *image_leaves;
	Bitmapset  *input_leaves;
	List       *predicate;
	uint64      att_bloom;
	SiftPreaggStreamCaps stream_caps;
	SiftListLookupSource lookup;
	int         ncond_streams;
	SiftPreaggCondStreamDesc cond_streams[SIFT_PREAGG_COND_MAX_STREAMS];
} SiftPreaggIndexSpec;

extern void sift_preagg_validate_measures(const char *value);
extern void sift_preagg_validate_sketches(const char *value);
extern void sift_preagg_validate_unnest(const char *value);
extern void sift_preagg_validate_dims(const char *value);
extern void sift_preagg_validate_grouping_sets(const char *value);

extern const SiftDerivedOps sift_preagg_derived_ops;
extern SiftPreaggGranularity sift_preagg_index_granularity(Relation index);
extern const char *sift_preagg_index_base_error(Relation heap, Relation index, const SiftDerivedBase *base);
extern void *sift_preagg_index_prepare(Relation heap, Relation index, const SiftDerivedBase *base, bool creating);
extern void sift_preagg_index_part(Relation heap, Relation index, const SiftDerivedBase *base, const void *spec,
								  const SiftDerivedSourcePart *source, SiftDerivedBuild *build);

typedef struct SiftPreaggCorrFilter
{
	uint64		src_gen;
	uint32		gran_lo;
	uint32		gran_hi;
	uint32		out_base;
	bool		apply_dv;
	bool		apply_cd;
	bool		reject_dv;
} SiftPreaggCorrFilter;
struct SiftTransformPreaggCorrs;
extern bool sift_preagg_index_merge(Relation heap, Relation index, const SiftDerivedBase *base, const void *spec,
								   const SiftDerivedSourcePart *source, const SiftDerivedLedger *previous, SiftDerivedBuild *build);
struct SiftDv;
struct SiftDvGran;
extern struct SiftDv *sift_preagg_packed_dv(Relation index, const SiftDerivedRecord *record, const SiftPart *part,
											uint32 ng, uint64 rows, const SiftGranuleDesc *dir);
struct SiftLookupPartImpact;
struct SiftLookupPlanCtx;
struct SiftDerivedListBuildView;
extern bool sift_preagg_index_source_current(Relation index, const SiftDerivedBase *base, const SiftDerivedRecord *old, struct SiftJournalVerdict *verdict);
extern void sift_preagg_index_finish(Relation index, const void *spec, const SiftDerivedLedger *previous, SiftDerivedBuild *build);

#endif
