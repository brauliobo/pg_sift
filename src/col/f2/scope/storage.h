#ifndef SIFT_F2_SCOPE_STORAGE_H
#define SIFT_F2_SCOPE_STORAGE_H

#include "col/f2/cache.h"
#include "col/f2/cube/meta.h"

typedef struct SiftScopeStorage
{
	Relation	base;
	Relation	summaries;
} SiftScopeStorage;

typedef struct SiftScopeOptions
{
	AttrNumber	member;
	AttrNumber	time;
	const char *dims;
	const char *measures;
	int			topk;
	const char *ring_cols;
	List	   *predicate;
} SiftScopeOptions;

extern const SiftManifestScopeRef *sift_scope_storage_ref(const SiftScopeStorage *storage, const SiftPlanSnapshot *base, int ord);
extern bool sift_scope_storage_open(const SiftScopeStorage *storage, int ord, SiftScopeMeta *meta, uint32 flags);
/* The caller pins the source parts and the scope directory for the duration of its reads. */
extern SiftManifestScopeRef sift_scope_storage_build(const SiftScopeStorage *storage, Relation fact, int ord, const SiftScopeOptions *options,
									 const SiftManifestRead *parts, SiftScopePairMap *pairs, Snapshot snap);

extern bool sift_scope_storage_publish(const SiftScopeStorage *storage, SiftManifestScopeRef *ref, const SiftManifestScopeRef *expected);

#endif
