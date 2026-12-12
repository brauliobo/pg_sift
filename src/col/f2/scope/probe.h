#ifndef SIFT_F2_SCOPE_PROBE_H
#define SIFT_F2_SCOPE_PROBE_H

#include "storage/fileset.h"

#include "col/f2/scope/spool.h"

typedef struct SiftPairRef
{
	FileSet		files;
	uint64		npairs;
	uint32		nkeys;
	uint32		nmembers;
	uint32		nsingle;
	bool		repeat;
	bool		has_multi;
	bool		from_btree;
	uint16		packed;
	int64		first_multi;
} SiftPairRef;

extern SiftScopePairMap *sift_f2s_pair_pages(SiftScopeSpool *pairs, SiftScopeSpool *keys, bool multiset);
extern Size sift_f2s_pair_bytes(const SiftScopePairMap *pm);
extern SiftPairRef sift_f2s_pair_share(const SiftScopePairMap *pm, void *page);
extern SiftScopePairMap sift_f2s_pair_attach(const SiftPairRef *ref, const void *page);

#ifdef SIFT_TESTING
extern void sift_f2s_pair_fold(const SiftScopePairMap *pm, bool begin);
#endif

#endif
