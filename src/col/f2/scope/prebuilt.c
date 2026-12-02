/*
 * col/f2/scope/prebuilt.c - the validation of the summaries of a concurrent build. The first pass writes them over its parts as SIFT_SCOPEREF_PREBUILT, which no read opens, keeping the
 * pairs it read (SEC_SCOPE_MEMBER_KEYS): its journals vouch for no edit made before they were validated. The validation pass compares those pairs with the ones it reads (sift_spm_diff)
 * and the parts with the manifest: nothing changed rewrites the header with the stamps of its snapshot, copying every chunk; added parts and changed members are patched in one pass.
 */
#include "postgres.h"

#include "col/f2/scope/scope.h"
#include "col/scope/scope.h"

#include "col/f2/scope/build_int.h"
#include "col/f2/scope/map_meas.h"

/* A prebuilt summary the validation can patch: of the schema and measures of now, with the pairs it was built from kept once each, as an uncoded member reads them */
static SiftScopePairMap *
patchable(const SiftF2Store *store, SiftF2ScopeCfg *cfg, const SiftScopeMeta *old)
{
	if (old->hdr.schema_hash != store->schema->hash || !sift_f2s_maps_of(cfg, store, old) || sift_f2s_stored_measures(cfg, old) != cfg->shape.nmeas ||
		(old->hdr.flags & (SIFT_SMETA_CODED_MEM | SIFT_SMETA_MULTISET)))
		return NULL;
	return sift_scope_member_pairmap(old);
}

SiftManifestScopeRef
sift_f2s_validate_one(Relation heap, Relation rel, SiftF2Store *store, const SiftF2ScopeCfg *base, const SiftManifestRead *mr, Snapshot snap)
{
	SiftF2ScopeCfg cfg = *base;
	SiftScopeMeta old;
	SiftScopePairMap *then;
	SiftF2PartDiff diff;
	SiftConnKeys changed = {0};
	SiftManifestScopeRef ref;

	if (!sift_f2s_prebuilt(rel, base->ord, &old))
	{
		sift_f2_scope_refreshes.prebuilt_rebuilt++;
		return sift_f2s_build_one(heap, rel, store, base, mr, snap);
	}
	then = patchable(store, &cfg, &old);
	sift_f2s_diff_parts(rel, &old, mr, &diff);
	if (then == NULL || diff.added_rows > diff.kept_rows)
	{
		sift_scope_meta_close(&old);
		sift_f2_scope_refreshes.prebuilt_rebuilt++;
		return sift_f2s_build_one(heap, rel, store, base, mr, snap);
	}
	(void) sift_f2s_refresh_write(heap, rel, store, &cfg, mr, snap, &old, &diff, &changed, then, &ref);
	if (changed.n == 0 && diff.nadded == 0 && diff.nretired == 0)
		sift_f2_scope_refreshes.prebuilt_flipped++;
	else
		sift_f2_scope_refreshes.prebuilt_patched++;
	sift_spm_free(then);
	sift_scope_meta_close(&old);
	return ref;
}
