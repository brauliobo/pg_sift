/*
 * col/f2/part/pin_scan.c - what the scan of an index keeps of a part with its pin (col/f2/part/pin_scan.h).
 *
 * check-memory: allow-allocs every array follows the leaves or the granules of one part, and the pins around them are bounded by the pin cache
 */
#include "postgres.h"

#include "utils/memutils.h"

#include "col/f2/part/pin_scan.h"
#include "col/f2/gbuf/int.h"
#include "col/f2/point_dir.h"
#include "col/granule/part/range_zone.h"
#include "core/cachebudget.h"
#include "core/cmp.h"

SiftF2PartPin *
sift_f2_scan_pin(Relation rel, const SiftPartDesc *d, uint32 part_id)
{
	return sift_f2_pin_open(rel, sift_f2_store_open(rel), d, part_id);
}

bool
sift_f2_exc_has(const SiftVariantExcSummary *ex, int nex, uint32 g, int col)
{
	int			lo = 0,
				hi = nex;

	while (lo < hi)
	{
		int			mid = lo + ((hi - lo) >> 1);

		if (ex[mid].granule < g || (ex[mid].granule == g && ex[mid].col < col))
			lo = mid + 1;
		else
			hi = mid;
	}
	return lo < nex && ex[lo].granule == g && ex[lo].col == col;
}

static void
pin_sync_growth(SiftF2PartPin *pin)
{
	if (!pin->uncached)
	{
		sift_cache_resync_context(pin->cx);
		if (!sift_cache_commit())
			sift_f2_pin_uncache(pin);
	}
}

/* what a read in the current context gave, kept in the context of the pin: a read that fails leaves nothing there */
static void *
pin_keep(SiftF2PartPin *pin, void *read, uint64 len)
{
	void	   *kept;

	if (read == NULL)
		return NULL;
	kept = memcpy(MemoryContextAlloc(pin->cx, Max(len, 1)), read, len);
	pfree(read);
	return kept;
}

const SiftVariantExcSummary *
sift_f2_pin_exc(Relation rel, SiftF2PartPin *pin, int *nexc)
{
	if (!pin->exc_read)
	{
		uint64		len = 0;
		void	   *read = sift_part_read_section(rel, pin->part, SEC_VARIANT_EXC, &len);

		pin->exc = pin_keep(pin, read, len);
		pin->nexc = pin->exc != NULL ? len / sizeof(SiftVariantExcSummary) : 0;
		pin->exc_read = true;
		pin_sync_growth(pin);
	}
	*nexc = pin->nexc;
	return pin->exc;
}

const SiftZone *
sift_f2_pin_zones(Relation rel, SiftF2PartPin *pin, int leaf)
{
	const SiftSecDirEntry *zs = sift_part_section(pin->part, SEC_ZONES);
	const uint32 ng = pin->part->hdr.ngranules;
	SiftZone   *z;

	if (zs == NULL || leaf < 0 || leaf >= pin->part->hdr.ncols || zs->len != (uint64) pin->part->hdr.ncols * ng * sizeof(SiftZone))
		return NULL;
	if (pin->zones != NULL && pin->zones[leaf] != NULL)
		return pin->zones[leaf];
	z = sift_part_read_section_kept(rel, pin->part, zs, (uint64) leaf * ng * sizeof(SiftZone), (uint64) ng * sizeof(SiftZone), pin->cx);
	if (pin->zones == NULL)
		pin->zones = MemoryContextAllocZero(pin->cx, (uint64) pin->part->hdr.ncols * sizeof(SiftZone *));
	pin->zones[leaf] = z;
	pin_sync_growth(pin);
	return z;
}

const SiftPointDir *
sift_f2_pin_point(Relation rel, SiftF2PartPin *pin)
{
	if (!pin->point_read)
	{
		pin->point = sift_point_dir_open(rel, pin->part, pin->cx);
		pin->point_read = true;
		pin_sync_growth(pin);
	}
	return pin->point;
}

const SiftRangeZone *
sift_f2_pin_range_zone(Relation rel, SiftF2PartPin *pin, uint32 g, int col, Oid type)
{
	int			lo = 0,
				hi;
	const SiftRangeZone *zones;

	if (!pin->range_zones_read)
	{
		int			n = 0;
		void	   *read = (void *) sift_range_zone_read(rel, pin->part, &n);

		pin->range_zones = pin_keep(pin, read, (uint64) n * sizeof(SiftRangeZone));
		pin->nrange_zones = n;
		pin->range_zones_read = true;
		pin_sync_growth(pin);
	}
	zones = pin->range_zones;
	hi = pin->nrange_zones;
	SIFT_BISECT(int, m, lo, hi, zones[m].granule < g || (zones[m].granule == g && zones[m].col < col));
	return lo < pin->nrange_zones && zones[lo].granule == g && zones[lo].col == col && zones[lo].type == type ? &zones[lo] : NULL;
}
