#include "postgres.h"

#include "core/shm/budget.h"
#include "core/shm/manifest_int.h"

dsa_pointer
sift_shm_snap_build(Table *t, dsa_area *a, const RelFileLocator *locator, const SiftShmSnapSpec *spec)
{
	Size		entries = (Size) spec->npartitions * spec->part_entry_size;
	Size		scopes = (Size) spec->nscopes * spec->scope_entry_size;
	Size		lists = (Size) spec->npartitions * sizeof(pg_atomic_uint64);
	Size		entries_at = MAXALIGN(sizeof(SiftShmManifestSnap));
	Size		scopes_at = entries_at + MAXALIGN(entries);
	Size		lists_at = scopes_at + MAXALIGN(scopes);
	Size		total = lists_at + MAXALIGN(lists);
	dsa_pointer self;
	SiftShmManifestSnap *snap;

	if (!sift_shm_reserve_shared(SIFT_SHM_MANIFEST, total) && !sift_shm_snap_evict(t, a, locator, total))
		return InvalidDsaPointer;
	/* MEM[MEM-SHM-04]: DSA manifest snapshot single contiguous alloc (charged to SIFT_SHM_MANIFEST) */
	self = dsa_allocate_extended(a, total, DSA_ALLOC_ZERO | DSA_ALLOC_NO_OOM);
	if (self == InvalidDsaPointer)
	{
		sift_shm_release_shared(SIFT_SHM_MANIFEST, total);
		return InvalidDsaPointer;
	}
	snap = dsa_get_address(a, self);
	pg_atomic_init_u32(&snap->refcount, 1);
	pg_atomic_init_u32(&snap->retired, 0);
	snap->locator = *locator;
	snap->snap_uid = pg_atomic_fetch_add_u64(&t->next_snap_uid, 1);
	snap->manifest_version = spec->manifest_version;
	snap->scope_dir_gen = spec->scope_dir_gen;
	snap->npartitions = spec->npartitions;
	snap->nscopes = spec->nscopes;
	snap->part_entry_size = spec->part_entry_size;
	snap->scope_entry_size = spec->scope_entry_size;
	snap->part_entries_dp = entries > 0 ? self + entries_at : InvalidDsaPointer;
	snap->part_lists_dp = lists > 0 ? self + lists_at : InvalidDsaPointer;
	snap->scopes_dp = scopes > 0 ? self + scopes_at : InvalidDsaPointer;
	snap->self_dp = self;
	snap->base_bytes = total;
	pg_atomic_init_u64(&snap->snap_bytes, total);
	if (entries > 0)
		memcpy((char *) snap + entries_at, spec->part_entries, entries);
	if (scopes > 0)
		memcpy((char *) snap + scopes_at, spec->scopes, scopes);
	for (uint32 p = 0; p < spec->npartitions; p++)
		pg_atomic_init_u64(&((pg_atomic_uint64 *) ((char *) snap + lists_at))[p], InvalidDsaPointer);
	pg_atomic_fetch_add_u32(&t->snaps_live, 1);
	pg_atomic_fetch_add_u64(&t->snap_bytes, total);
	return self;
}
