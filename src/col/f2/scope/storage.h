#ifndef SIFT_F2_SCOPE_STORAGE_H
#define SIFT_F2_SCOPE_STORAGE_H

#include "col/f2/cache.h"
#include "col/f2/cube/meta.h"

typedef struct SiftScopeStorage
{
	Relation	base;
	Relation	summaries;
	uint64		summary_gen;
	struct SiftDerivedBuild *build;
	uint64		publication_cost;
} SiftScopeStorage;

struct SiftF2ScopeCfg;
struct SiftF2Store;

typedef struct SiftScopeOptions
{
	AttrNumber	member;
	AttrNumber	time;
	const char *dims;
	const char *measures;
	int			topk;
	const char *ring_cols;
	List	   *predicate;
	const SiftScopeSpec *spec;
} SiftScopeOptions;

typedef enum SiftScopeRefreshResult
{
	SIFT_SCOPE_REFRESH_REBUILD,
	SIFT_SCOPE_REFRESH_READY,
	SIFT_SCOPE_REFRESH_MORE,
	SIFT_SCOPE_REFRESH_DEFERRED,
	SIFT_SCOPE_REFRESH_FRONTIER	/* ready up to the frontier of its staged build: the parts added since wait for the next refresh */
} SiftScopeRefreshResult;

extern bool sift_scope_storage_open(const SiftScopeStorage *storage, int ord, SiftScopeMeta *meta, uint32 flags);

extern Relation sift_scope_am_owner(const SiftScopeStorage *storage);
extern void sift_scope_am_options(Relation index, SiftScopeOptions *options);
extern bool sift_scope_am_ref(const SiftScopeStorage *storage, SiftManifestScopeRef *ref);
extern bool sift_scope_am_current(Relation base, Relation summary, const SiftScopeMeta *meta);

#endif
