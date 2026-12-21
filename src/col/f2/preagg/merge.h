#ifndef SIFT_PREAGG_MERGE_H
#define SIFT_PREAGG_MERGE_H

#include "col/f2/preagg/v2.h"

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

#endif
