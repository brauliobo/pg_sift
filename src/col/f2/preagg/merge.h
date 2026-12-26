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

extern bool sift_preagg_merge_dictionary(const SiftPartDict *const *source, int n, SiftDictEnc **out);
extern SiftStatus sift_preagg_dist_read_try(void *ctx, const SiftPreaggDistRef *dref,
											const uint8 **out_ptr, bool *out_need_free, SiftErrBuf *err);
extern void sift_preagg_pfree_cb(void *ptr);

/* A missing remap means the source and output use the same dictionary codes. */
extern void *sift_preagg_merge_parts(const SiftPreaggMergePart *parts, int nparts,
									SiftPreaggGranularity granularity, const SiftPreaggMergeDicts *dicts,
									uint64 *len);
struct SiftDerivedLedger;
struct SiftDerivedRecord;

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

typedef SiftStatus (*SiftCorrInternFn) (void *ctx, int leaf, const char *s, uint32 len, bool *ok, SiftErrBuf *err);

#endif
