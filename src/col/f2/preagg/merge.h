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

extern void *sift_preagg_merge_inputs(SiftPreaggMergeRead read, const void *arg, int n, uint64 ng, uint32 flags,
									 SiftPreaggGranularity granularity, const SiftPreaggMergeDicts *dicts, uint64 *len);

extern bool sift_preagg_sort_dictionary(const SiftPartDict *source, SiftDictEnc **out);
extern bool sift_preagg_merge_dictionary(const SiftPartDict *const *source, int n, SiftDictEnc **out);

/* A missing remap means the source and output use the same dictionary codes. */
extern void *sift_preagg_merge_parts(const SiftPreaggMergePart *parts, int nparts,
									SiftPreaggGranularity granularity, const SiftPreaggMergeDicts *dicts,
									uint64 *len);
/* Subtract retired global member parts from an invertible global rollup section. */
extern void *sift_preagg_global_subtract_parts(Relation rel, const SiftPreaggPart *prior,
											   const SiftPreaggPart *const *retired, int nretired, uint64 *len);
struct SiftDerivedLedger;
struct SiftDerivedRecord;
extern const SiftPart *sift_preagg_global_subtract_ledger(Relation index, const struct SiftDerivedLedger *previous,
														  const struct SiftDerivedLedger *current,
														  const struct SiftDerivedRecord *prior, int nret,
														  int ncols, uint64 total_nrows, bool write_direct,
														  struct SiftDerivedRecord *out_record, SiftPartDesc *out_desc);

#endif
