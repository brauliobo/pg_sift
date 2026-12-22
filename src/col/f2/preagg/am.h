#ifndef SIFT_PREAGG_AM_H
#define SIFT_PREAGG_AM_H

#include "col/f2/derived/derived.h"
#include "col/f2/preagg/cond_stream.h"
#include "col/f2/preagg/contrib_tree.h"
#include "col/f2/preagg/merge.h"
#include "col/f2/lookup/decl.h"

#define SIFT_DERIVED_SRC_PATCHED (UINT32_C(1) << 5)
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

typedef struct SiftPreaggDvGran
{
	uint32		granule;
	uint16		nrows;
	uint16	   *rows;
} SiftPreaggDvGran;

typedef struct SiftPreaggDvPart
{
	SiftPartDesc desc;
	uint32		part_id;
	int			ngrans;
	SiftPreaggDvGran *grans;
} SiftPreaggDvPart;

typedef struct SiftPreaggDvState
{
	Relation	base_rel;
	int			ndeltas;
	int			cap;
	SiftPreaggDvPart *deltas;
} SiftPreaggDvState;

extern void sift_preagg_validate_measures(const char *value);
extern void sift_preagg_validate_sketches(const char *value);
extern void sift_preagg_validate_unnest(const char *value);
extern void sift_preagg_validate_dims(const char *value);
extern void sift_preagg_validate_grouping_sets(const char *value);

extern const SiftDerivedOps sift_preagg_derived_ops;
extern SiftPreaggGranularity sift_preagg_index_granularity(Relation index);
extern bool sift_preagg_index_uses_part_partials(const SiftDerivedBase *base, Relation index);
extern const char *sift_preagg_index_base_error(Relation heap, Relation index, const SiftDerivedBase *base);
extern void *sift_preagg_index_prepare(Relation heap, Relation index, const SiftDerivedBase *base, bool creating);
extern void sift_preagg_spec_mark_inputs(SiftPreaggIndexSpec *s, const SiftDerivedBase *base);
extern void sift_preagg_index_part(Relation heap, Relation index, const SiftDerivedBase *base, const void *spec,
								  const SiftDerivedSourcePart *source, SiftDerivedBuild *build);

extern SiftDictEnc *sift_preagg_index_dictionary(Relation rel, const SiftPart *part, int leaf);
extern Bitmapset *sift_preagg_part_dicts(Relation rel, const SiftPart *part, const struct SiftColRemap *remap,
										 const SiftPreaggIndexSpec *spec, const SiftDictEnc **dicts);
extern bool sift_preagg_dv_subtract_section(Relation index, Relation base_rel, const SiftPreaggIndexSpec *spec,
											const SiftDerivedRecord *target, const SiftPreaggDvPart *deltas, int ndeltas,
											SiftSecInput sec[2], int *nsections);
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
extern bool sift_preagg_apply_corrections(Relation index, const SiftPreaggIndexSpec *spec,
										  const void *pa_data, uint64 pa_len,
										  const SiftDictEnc *const *dicts, int ncols,
										  uint32 ngranules, bool by_granule,
										  const struct SiftTransformPreaggCorrs *corrs,
										  const SiftPreaggCorrFilter *filters, int nfilters,
										  void **out_data, uint64 *out_len);
extern bool sift_preagg_index_merge(Relation heap, Relation index, const SiftDerivedBase *base, const void *spec,
								   const SiftDerivedSourcePart *source, const SiftDerivedLedger *previous, SiftDerivedBuild *build);
struct SiftDv;
struct SiftDvGran;
extern struct SiftDv *sift_preagg_packed_dv(Relation index, const SiftDerivedRecord *record, const SiftPart *part,
											uint32 ng, uint64 rows, const SiftGranuleDesc *dir);
extern bool sift_preagg_dv_slice(const struct SiftDv *dv, uint32 start, uint32 ng,
								 struct SiftDv *out, struct SiftDvGran **grans_out);
struct SiftLookupPartImpact;
struct SiftLookupPlanCtx;
struct SiftDerivedListBuildView;
extern bool sift_preagg_validate_lookup(Relation index, const SiftDerivedBase *base, const SiftPreaggIndexSpec *spec,
										const SiftDerivedSourcePart *source, const SiftDerivedLedger *ledger,
										struct SiftDerivedListBuildView *lookup_view, struct SiftJournalVerdict *verdict,
										struct SiftLookupPlanCtx *lctx, bool note_stats, uint64 *dirty_bits,
										struct SiftLookupPartImpact *impact);
extern void sift_preagg_request_lookup(Relation journal);
extern struct SiftJournalVerdict *sift_preagg_verdict(Relation index);
extern void sift_preagg_verdict_certify(struct SiftJournalVerdict *verdict, bool certified, const SiftConnStamp stamps[2]);
extern bool sift_preagg_certified_lookup_current(Relation index, const SiftColMetaPageData *meta, const SiftDerivedLedger *ledger);
extern bool sift_preagg_index_source_current(Relation index, const SiftDerivedBase *base, const SiftDerivedRecord *old, struct SiftJournalVerdict *verdict);
extern void sift_preagg_index_finish(Relation index, const void *spec, const SiftDerivedLedger *previous, SiftDerivedBuild *build);

#endif
