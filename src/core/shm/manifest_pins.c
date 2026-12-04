/*
 * core/shm/manifest_pins.c - the snapshots of the registry a backend pins for the lifetime of its caches (core/shm/manifest.h sift_shm_snap_pin_cache), counted so that the exit of
 * the backend lets go of every one.
 */
#include "postgres.h"

#include "core/shm/manifest_int.h"

/* Backend-local tracker for active cache-lifetime snapshot pins so area_leave never leaks refcounts on FATAL */
#define CACHE_PIN_MAX 64
static struct
{
	const SiftShmManifestSnap *snap;
	dsa_pointer dp;
	uint32		refs;
} cache_pins[CACHE_PIN_MAX];
static int ncache_pins;

const SiftShmManifestSnap *
sift_shm_snap_pin_cache(const RelFileLocator *locator, uint64 version)
{
	const SiftShmManifestSnap *snap;
	dsa_pointer dp;

	snap = sift_shm_snap_pin_raw(locator, version);
	if (snap == NULL)
		return NULL;
	dp = snap->self_dp;
	for (int i = 0; i < ncache_pins; i++)
		if (cache_pins[i].dp == dp)
		{
			cache_pins[i].refs++;
			return snap;
		}
	if (ncache_pins < CACHE_PIN_MAX)
	{
		cache_pins[ncache_pins].snap = snap;
		cache_pins[ncache_pins].dp = dp;
		cache_pins[ncache_pins].refs = 1;
		ncache_pins++;
		return snap;
	}
	/* Over backend active-pin limit: fall back to private copy cleanly */
	sift_shm_snap_decref_raw(dp);
	return NULL;
}

void
sift_shm_snap_unpin_cache(const SiftShmManifestSnap *snap)
{
	/* Never dereference snap after area_leave() has detached DSA and drained cache_pins during backend exit. */
	if (snap == NULL || ncache_pins == 0 || !sift_shm_area_attached())
		return;
	for (int i = 0; i < ncache_pins; i++)
		if (cache_pins[i].snap == snap)
		{
			dsa_pointer dp = cache_pins[i].dp;

			if (--cache_pins[i].refs == 0)
				cache_pins[i] = cache_pins[--ncache_pins];
			sift_shm_snap_decref_raw(dp);
			return;
		}
}

void
sift_shm_cache_pins_release_all(void)
{
	while (ncache_pins > 0)
	{
		dsa_pointer dp = cache_pins[ncache_pins - 1].dp;
		uint32		refs = cache_pins[ncache_pins - 1].refs;

		ncache_pins--;
		while (refs-- > 0)
			sift_shm_snap_decref_raw(dp);
	}
}
