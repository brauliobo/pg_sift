/*
 * col/f2/part/pin_scan.c - what the scan of an index keeps of a part with its pin (col/f2/part/pin_scan.h).
 *
 * check-memory: allow-allocs every array follows the leaves or the granules of one part, and the pins around them are bounded by the pin cache
 */
#include "postgres.h"

#include "utils/memutils.h"

#include "col/f2/daymask.h"
#include "col/f2/part/pin_scan.h"
#include "col/f2/gbuf/int.h"
#include "col/f2/point_dir.h"
#include "col/granule/part/range_zone.h"
#include "core/cachebudget.h"
#include "col/shred/dyn.h"
#include "col/shred/shred.h"
#include "core/cmp.h"

SiftF2PartPin *
sift_f2_scan_pin(Relation rel, const SiftPartDesc *d, uint32 part_id)
{
	SiftF2PartPin *pin = sift_f2_pin_open(rel, sift_f2_store_open(rel), d, part_id);

	sift_f2_pin_mark_scan(pin);
	return pin;
}

static int
exc_find_idx(const SiftVariantExcSummary *ex, int nex, uint32 g, int col)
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
	return lo < nex && ex[lo].granule == g && ex[lo].col == col ? lo : -1;
}

bool
sift_f2_exc_has(const SiftVariantExcSummary *ex, int nex, uint32 g, int col)
{
	return exc_find_idx(ex, nex, g, col) >= 0;
}

/* Format 2.1 per-(granule, col) exception classification cache */
#define EXC_CLS_LOADED		UINT8_C(1 << 0)
#define EXC_CLS_WIDE_BLOB	UINT8_C(1 << 1)
#define EXC_CLS_SHORT_STR	UINT8_C(1 << 2)

typedef struct ExcClassEntry
{
	uint16		tag_mask;
	uint8		flags;
	uint8		pad;
} ExcClassEntry;

static ExcClassEntry
classify_granule_exc(Relation rel, const SiftPart *part, const SiftGranuleDesc *gdir, uint32 g, int col)
{
	ExcClassEntry cls = {.flags = EXC_CLS_LOADED};
	const SiftGranuleDesc *gd;
	bool	   *want;
	char	   *rec;
	SiftGranuleView v;
	SiftExcReader er = {0};

	if (gdir == NULL || g >= part->hdr.ngranules || col < 0 || col >= part->hdr.ncols)
	{
		cls.tag_mask = (uint16) (1u << SIFT_COLTAG_UNKNOWN);
		return cls;
	}
	gd = &gdir[g];
	want = palloc0((Size) part->hdr.ncols * sizeof(bool));
	rec = palloc(gd->data_len);
	want[col] = true;
	sift_part_read_granule_into(rel, part, g, want, gd, rec);
	v = sift_granule_open_part(rel, part, rec, gd->data_len, gd);
	sift_exc_reader_open(&v, col, &er);
	if (er.entries == NULL || er.n_entries == 0)
	{
		/* SEC_VARIANT_EXC advertised exceptions for this granule/col, so stay conservative */
		cls.tag_mask |= (uint16) (1u << SIFT_COLTAG_UNKNOWN);
	}
	else
	{
		for (uint32 i = 0; i < er.n_entries; i++)
		{
			uint8		t = er.entries[i].reserved;

			if (t == SIFT_COLTAG_WIDE_BLOB)
				cls.flags |= EXC_CLS_WIDE_BLOB;
			else if (t == 0 || t == SIFT_COLTAG_UNSURE)
				/* Non-JSONB exceptions (e.g. numeric NaN / overflow) carry tag 0 or SIFT_COLTAG_UNSURE */
				cls.tag_mask |= (uint16) (1u << SIFT_COLTAG_UNKNOWN);
			else if (t <= SIFT_COLTAG_ROOTKEY)
			{
				cls.tag_mask |= (uint16) (1u << t);
				if (t == SIFT_COLTAG_STRING)
				{
					uint32		plen = er.entries[i + 1].payload_off - er.entries[i].payload_off;

					/* Payload kept and <= SIFT_SHRED_DEFAULT_TEXT -> short string; empty payload is >4 KB overflow */
					if (plen > 0 && plen <= SIFT_SHRED_DEFAULT_TEXT)
						cls.flags |= EXC_CLS_SHORT_STR;
				}
			}
			else
				cls.tag_mask |= (uint16) (1u << SIFT_COLTAG_UNKNOWN);
		}
	}
	sift_exc_reader_close(&er);
	pfree(rec);
	pfree(want);
	return cls;
}

static bool
pred_short_noncontainer_str(const SiftColPred *pred)
{
	if (pred->op != SIFT_COLOP_EQ && pred->op != SIFT_COLOP_IN)
		return false;
	for (int i = 0; i < pred->nvals; i++)
	{
		uint32		len = pred->vals[i].len;
		const char *s = pred->vals[i].v.s;

		if (len >= SIFT_SHRED_DEFAULT_TEXT)
			return false;
		if (len > 0 && s != NULL && (s[0] == '{' || s[0] == '['))
			return false;
	}
	return pred->nvals > 0;
}

static bool
class_blocks_pred(const ExcClassEntry *cls, const SiftColDef *def, const SiftColPred *pred)
{
	if (def == NULL || pred == NULL || pred->exc_pass)
		return true;
	/* Never bypass exceptions for NULL-ness, inequality, key-exists or json_typeof checks */
	switch (pred->op)
	{
		case SIFT_COLOP_EQ:
		case SIFT_COLOP_LT:
		case SIFT_COLOP_LE:
		case SIFT_COLOP_GT:
		case SIFT_COLOP_GE:
		case SIFT_COLOP_IN:
			break;
		default:
			return true;
	}
	if (def->type == SIFT_COLT_BOOL)
		return (cls->tag_mask & ((1u << SIFT_COLTAG_BOOLEAN) | (1u << SIFT_COLTAG_UNKNOWN))) != 0 ||
			(cls->flags & EXC_CLS_WIDE_BLOB) != 0;
	if (def->store == SIFT_COLS_INT || def->store == SIFT_COLS_F4 || def->store == SIFT_COLS_F8)
		return (cls->tag_mask & ((1u << SIFT_COLTAG_NUMBER) | (1u << SIFT_COLTAG_UNKNOWN))) != 0 ||
			(cls->flags & EXC_CLS_WIDE_BLOB) != 0;
	if (def->store == SIFT_COLS_STR && pred_short_noncontainer_str(pred))
	{
		if ((cls->tag_mask & ((1u << SIFT_COLTAG_UNKNOWN) | (1u << SIFT_COLTAG_NUMBER) | (1u << SIFT_COLTAG_BOOLEAN))) != 0)
			return true;
		if ((cls->flags & EXC_CLS_SHORT_STR) != 0)
			return true;
		/* Only >4 KB strings/wide blobs or containers exist -> cannot equal short non-container literal */
		return false;
	}
	return true;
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

static inline ExcClassEntry
exc_class_from_flags(uint16 cf)
{
	return (ExcClassEntry) {
		.tag_mask = cf & SIFT_EXC_CLS_TAG_MASK,
		.flags = EXC_CLS_LOADED |
			((cf & SIFT_EXC_CLS_WIDE_BLOB) ? EXC_CLS_WIDE_BLOB : 0) |
			((cf & SIFT_EXC_CLS_SHORT_STR) ? EXC_CLS_SHORT_STR : 0)
	};
}

bool
sift_f2_exc_blocks_pred(Relation rel, SiftF2PartPin *pin, const SiftPart *part,
						const SiftColDef *def, const SiftColPred *pred,
						const SiftVariantExcSummary *ex, int nex, uint32 g, int col)
{
	int			idx = exc_find_idx(ex, nex, g, col);
	ExcClassEntry *cache;
	ExcClassEntry cls;

	if (idx < 0)
		return false;
	if (part == NULL || part->hdr.version < SIFT_PARTHDR_VERSION_2_1)
		return true;
	if ((ex[idx].class_flags & SIFT_EXC_CLS_VALID) != 0)
	{
		cls = exc_class_from_flags(ex[idx].class_flags);
		return class_blocks_pred(&cls, def, pred);
	}
	/* Fast path when using pin's own SEC_VARIANT_EXC array: cache classification in pin->cx */
	if (pin != NULL && ex == pin->exc && idx < pin->nexc)
	{
		if (pin->exc_class == NULL)
		{
			pin->exc_class = MemoryContextAllocZero(pin->cx, (Size) Max(pin->nexc, 1) * sizeof(ExcClassEntry));
			pin_sync_growth(pin);
		}
		cache = (ExcClassEntry *) pin->exc_class;
		if (!(cache[idx].flags & EXC_CLS_LOADED))
			cache[idx] = classify_granule_exc(rel, part, pin->gdir, g, col);
		return class_blocks_pred(&cache[idx], def, pred);
	}
	{
		const SiftGranuleDesc *gdir = pin != NULL ? pin->gdir : sift_part_granule_dir(rel, part);

		cls = classify_granule_exc(rel, part, gdir, g, col);
		if (pin == NULL && gdir != NULL)
			pfree((void *) gdir);
		return class_blocks_pred(&cls, def, pred);
	}
}

bool
sift_f2_exc_blocks_part_pred(Relation rel, const SiftPart *part, const SiftColDef *def,
							 const SiftColPred *pred, const SiftVariantExcSummary *ex, int nex, int col)
{
	const SiftGranuleDesc *gdir = NULL;
	bool		blocked = false;

	for (int i = 0; i < nex; i++)
	{
		if (ex[i].col != col)
			continue;
		if (part == NULL || part->hdr.version < SIFT_PARTHDR_VERSION_2_1)
		{
			blocked = true;
			break;
		}
		if ((ex[i].class_flags & SIFT_EXC_CLS_VALID) != 0)
		{
			ExcClassEntry cls = exc_class_from_flags(ex[i].class_flags);

			if (class_blocks_pred(&cls, def, pred))
			{
				blocked = true;
				break;
			}
			continue;
		}
		if (gdir == NULL)
			gdir = sift_part_granule_dir(rel, part);
		{
			ExcClassEntry cls = classify_granule_exc(rel, part, gdir, ex[i].granule, col);

			if (class_blocks_pred(&cls, def, pred))
			{
				blocked = true;
				break;
			}
		}
	}
	if (gdir != NULL)
		pfree((void *) gdir);
	return blocked;
}

bool
sift_f2_exc_has_wide_blob(Relation rel, const SiftPart *part)
{
	uint64		len = 0;
	SiftVariantExcSummary *ex = sift_part_read_section(rel, part, SEC_VARIANT_EXC, &len);
	const SiftGranuleDesc *gdir;
	int			nex;
	bool		found = false;

	if (ex == NULL || len == 0)
		return false;
	nex = (int) (len / sizeof(SiftVariantExcSummary));
	gdir = NULL;
	for (int i = 0; i < nex && !found; i++)
	{
		if ((ex[i].class_flags & SIFT_EXC_CLS_VALID) != 0)
		{
			if ((ex[i].class_flags & SIFT_EXC_CLS_WIDE_BLOB) != 0)
				found = true;
			continue;
		}
		if (gdir == NULL)
			gdir = sift_part_granule_dir(rel, part);
		{
			ExcClassEntry cls = classify_granule_exc(rel, part, gdir, ex[i].granule, ex[i].col);

			if ((cls.flags & EXC_CLS_WIDE_BLOB) != 0)
				found = true;
		}
	}
	if (gdir != NULL)
		pfree((void *) gdir);
	pfree(ex);
	return found;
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
	{
		sift_cache_stats_note(SIFT_CACHE_CLS_ZONE, true);
		return pin->zones[leaf];
	}
	sift_cache_stats_note(SIFT_CACHE_CLS_ZONE, false);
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

const struct SiftDynPart *
sift_f2_pin_dyn(Relation rel, SiftF2PartPin *pin)
{
	if (!pin->dyn_read)
	{
		if (sift_part_section(pin->part, SEC_DYN_JSONB) != NULL)
		{
			uint64		len = 0;
			void	   *volatile buf = sift_part_read_section(rel, pin->part, SEC_DYN_JSONB, &len);

			if (buf != NULL && len > 0)
			{
				MemoryContext volatile old = CurrentMemoryContext;
				SiftDynPart *dp = NULL;

				PG_TRY();
				{
					MemoryContextSwitchTo(pin->cx);
					dp = sift_dyn_deserialize(buf, len);
					MemoryContextSwitchTo(old);
				}
				PG_CATCH();
				{
					MemoryContextSwitchTo(old);
					pfree(buf);
					PG_RE_THROW();
				}
				PG_END_TRY();
				pfree(buf);
				pin->dyn = dp;
				pin_sync_growth(pin);
			}
		}
		pin->dyn_read = true;
	}
	return pin->dyn;
}

const struct SiftDaymask *
sift_f2_pin_daymask(Relation rel, SiftF2PartPin *pin)
{
	if (!pin->daymask_read)
	{
		if (sift_part_section(pin->part, SEC_TIME_DAYMASK) != NULL)
		{
			uint64		len = 0;
			void	   *blob = sift_part_read_section(rel, pin->part, SEC_TIME_DAYMASK, &len);

			if (blob != NULL && len > 0)
			{
				void	   *kept = pin_keep(pin, blob, len);
				SiftDaymask dm;

				if (sift_daymask_open(kept, len, pin->part->hdr.ngranules, &dm) == NULL)
				{
					SiftDaymask *copy = MemoryContextAlloc(pin->cx, sizeof(SiftDaymask));

					*copy = dm;
					pin->daymask = copy;
				}
				pin_sync_growth(pin);
			}
			else if (blob != NULL)
				pfree(blob);
		}
		pin->daymask_read = true;
	}
	return pin->daymask;
}
