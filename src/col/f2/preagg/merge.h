#ifndef SIFT_PREAGG_MERGE_H
#define SIFT_PREAGG_MERGE_H

#include "col/f2/preagg/v2.h"
#include "core/sift_rs_ffi.h"

typedef enum SiftPreaggGranularity
{
	SIFT_PREAGG_PART,
	SIFT_PREAGG_GRANULE,
	SIFT_PREAGG_GLOBAL
} SiftPreaggGranularity;

typedef uint32 (*SiftPreaggRemapCode)(const void *arg, uint16 leaf, uint32 code);

typedef struct SiftPreaggMergePart
{
	Relation	rel;
	const SiftPreaggPart *part;
	int			cube;
	uint32		first_gran;
	uint32		ngrans;
	SiftPreaggRemapCode remap;
	const void *remap_arg;
} SiftPreaggMergePart;

typedef struct SiftPreaggMergeDicts
{
	const SiftDictEnc *const *base;
	const SiftDictEnc *const *derived;
	int			ncols;
	int			nderived;
} SiftPreaggMergeDicts;

typedef SiftPreaggMergePart (*SiftPreaggMergeRead)(const void *arg, int at);

/* How a section built in memory (granule partials, a spilled run) is opened as a part of the index for a merge */
typedef struct SiftPreaggSectionOpener
{
	Relation	index;
	int			ncols;
	uint8		level;
	uint32		granule_rows;
} SiftPreaggSectionOpener;

extern SiftPreaggPart *sift_preagg_section_open(const SiftPreaggSectionOpener *opener, const void *data, uint64 len,
												uint64 rows, uint32 ngranules);

/* A granule without cells in a cube is one the cube does not cover: an output granule that folds it has no cells either */
extern void *sift_preagg_merge_inputs(SiftPreaggMergeRead read, const void *arg, int n, uint64 ng, uint32 flags,
									 SiftPreaggGranularity granularity, const SiftPreaggMergeDicts *dicts, uint64 *len);

extern bool sift_preagg_sort_dictionary(const SiftPartDict *source, SiftDictEnc **out);
extern bool sift_preagg_merge_dictionary(const SiftPartDict *const *source, int n, SiftDictEnc **out);
extern bool sift_preagg_union_part_dicts(Relation index, int leaf, const SiftPart *const *parts, int n,
										 bool image, SiftDictEnc **out, const uint32 **part_codes);
extern bool sift_preagg_cell_merge(const SiftPreaggCubeDesc *cd, SiftPreaggGroupHdr *out, const SiftPreaggGroupHdr *in);
extern bool sift_preagg_plan_keeps_fact_lists(const SiftPreaggPlan *plan);
extern bool sift_preagg_cell_subtract(const SiftPreaggCubeDesc *cd, SiftPreaggGroupHdr *out, const SiftPreaggGroupHdr *in);
extern SiftStatus sift_preagg_dist_read_try(void *ctx, const SiftPreaggDistRef *dref,
											const uint8 **out_ptr, bool *out_need_free, SiftErrBuf *err);
extern void sift_preagg_pfree_cb(void *ptr);

/* A missing remap means the source and output use the same dictionary codes. */
extern void *sift_preagg_merge_parts(const SiftPreaggMergePart *parts, int nparts,
									SiftPreaggGranularity granularity, const SiftPreaggMergeDicts *dicts,
									uint64 *len);
struct SiftDerivedLedger;
struct SiftDerivedRecord;
extern const SiftPart *sift_preagg_global_subtract_ledger(Relation index, const struct SiftDerivedLedger *previous,
														  const struct SiftDerivedLedger *current,
														  const struct SiftDerivedRecord *prior, int nret,
														  int ncols, uint64 total_nrows, bool write_direct,
														  struct SiftDerivedRecord *out_record, SiftPartDesc *out_desc);

struct SiftCompactLineageGran;
struct SiftPreaggRange;

typedef struct SiftWriteCubePlanC
{
	bool		batch_dv;
	bool		base_dict_ref;
	bool		need_dict_sec;
	bool		need_dv_sec;
	uint32		out_ngranules;
	uint32		extra_flags;
} SiftWriteCubePlanC;

typedef struct SiftWriteRangesPlanC
{
	uint32		whole_ngranules;
	uint32		whole_flags;
	bool		complete;
	bool		part_partials;
	bool		should_merge;
} SiftWriteRangesPlanC;

extern SiftStatus sift_rs_preagg_merge_gran_dv_clean(uint64 rec_src_dv_gen, uint32 rec_src_ndead,
													 uint32 gran_flags, bool has_folded_entry,
													 uint16 folded_entry_flags, bool *out_clean,
													 SiftErrBuf *err);
extern SiftStatus sift_rs_preagg_validate_col_lineage_grans(const struct SiftCompactLineageGran *grans,
															const uint64 *gran_att_bloom, uint32 ng,
															uint32 nsources, uint64 spec_att_bloom,
															bool *out_ok, uint32 *out_src_idx,
															SiftErrBuf *err);
extern SiftStatus sift_rs_preagg_compose_dict_remap(const uint32 *inner, uint32 n_inner,
													const uint32 *outer, uint32 n_outer,
													uint32 *out, bool *out_ok, SiftErrBuf *err);
extern SiftStatus sift_rs_preagg_range_clean_in_plan(const uint64 *dirty_bits, uint32 start,
													 uint32 end, bool *out_clean, SiftErrBuf *err);
extern SiftStatus sift_rs_preagg_carried_slice_flags(uint32 record_flags, uint32 kept_flags,
													 uint64 kept_src_dv_gen, uint32 *out_flags,
													 SiftErrBuf *err);
extern SiftStatus sift_rs_preagg_write_cube_plan(uint8 granularity, uint8 link_mode,
												 uint16 sec_tag, bool has_sec_data,
												 uint16 partials_tag, bool has_partials_data,
												 bool has_dict_leaves, bool has_local_dicts,
												 bool has_remap, bool has_dv, bool has_lookup,
												 uint32 record_granule, uint32 record_flags,
												 uint32 ng, uint32 desc_ngranules,
												 SiftWriteCubePlanC *out_plan, SiftErrBuf *err);
extern SiftStatus sift_rs_preagg_plan_write_ranges(uint8 granularity, uint8 link_mode,
												   uint32 part_ngranules,
												   const struct SiftPreaggRange *ranges, int n,
												   SiftWriteRangesPlanC *out_plan, SiftErrBuf *err);
extern SiftStatus sift_rs_preagg_filter_selected_rows(const bool *selected, uint32 sel_len,
													  const uint16 *diff_buf, uint16 ndiff,
													  uint16 *out_rows, uint16 *out_n,
													  SiftErrBuf *err);
extern SiftStatus sift_rs_preagg_sort_dictionary(const SiftPartDict *source, uint32 max_dict,
												 SiftDictEnc **out, bool *out_ok, SiftErrBuf *err);
extern SiftStatus sift_rs_preagg_merge_dictionary(const SiftPartDict *const *sources, int n,
												  uint32 max_dict, SiftDictEnc **out, bool *out_ok,
												  SiftErrBuf *err);

struct SiftTransformCorrection;
struct SiftPreaggCorrFilter;
struct SiftPreaggCostSynopsis;
struct SiftPreaggFamilyMeta;

typedef struct SiftContribPatchInputC
{
	const uint8 *sec_data;
	uint64		sec_len;
	const SiftPartDict *const *dicts;
	int			ndicts;
} SiftContribPatchInputC;

extern SiftStatus sift_rs_preagg_apply_corrections(const uint8 *pa_data, uint64 pa_len,
												   int group_leaf, const SiftDictEnc *const *dicts,
												   int ncols, uint32 ngranules, bool by_granule,
												   const struct SiftTransformCorrection *corrs,
												   uint32 ncorrs, const uint8 *payload,
												   uint32 payload_bytes,
												   const struct SiftPreaggCorrFilter *filters,
												   int nfilters, void **out_data, uint64 *out_len,
												   bool *out_ok, SiftErrBuf *err);
extern SiftStatus sift_rs_preagg_contrib_patch_sections(const SiftContribPatchInputC *prior,
														const SiftContribPatchInputC *added,
														int nadded,
														const SiftContribPatchInputC *retired,
														int nretired, void **out_data,
														uint64 *out_len, SiftErrBuf *err);
extern SiftStatus sift_rs_preagg_combine_cell(const SiftPreaggCubeDesc *cd, uint8 *dst,
											  const uint8 *src, bool subtract, bool *out_ok,
											  SiftErrBuf *err);
extern SiftStatus sift_rs_preagg_synopsis_cube_wire_size(uint16 version, uint16 ncubes,
														 size_t tail_len, size_t *out_sz,
														 SiftErrBuf *err);
extern SiftStatus sift_rs_preagg_synopsis_to_family_meta(const struct SiftPreaggCostSynopsis *syn,
														 struct SiftPreaggFamilyMeta *out,
														 SiftErrBuf *err);

typedef SiftStatus (*SiftCorrInternFn) (void *ctx, int leaf, const char *s, uint32 len, bool *ok, SiftErrBuf *err);
extern SiftStatus sift_rs_preagg_scan_corr_missing_dicts(const struct SiftTransformCorrection *corrs, uint32 ncorrs,
														 const uint8 *payload, uint32 payload_bytes,
														 const SiftDictEnc *const *dicts, const bool *is_dict_leaf,
														 int ncols, SiftCorrInternFn intern_cb, void *cb_ctx,
														 bool *out_ok, SiftErrBuf *err);
extern SiftStatus sift_rs_preagg_build_dict_remap(const SiftDictEnc *old_d, const SiftDictEnc *new_d,
												  uint32 *remap_out, bool *out_ok, SiftErrBuf *err);

#endif
