/*
 * col/f2/gbuf/dv.c - the deletion vector of a part pin (col/f2/gbuf/gbuf.h), decoded when a holder first asks for it after its pin was opened with a descriptor that moved it.
 * Every holder of the pin shares one vector: a reload keeps the one it replaces until the last holder lets go of the pin (sift_f2_pin_release), as a holder may still read
 * its granules.
 */
#include "postgres.h"

#include "utils/memutils.h"

#include "col/f2/del/delvec_delta.h"
#include "col/f2/del/delvec_v2.h"
#include "col/f2/gbuf/gbuf.h"
#include "col/f2/gbuf/int.h"
#include "core/cachebudget.h"

/* A holder may still read the granules of the vector a reload replaces: it is kept under dv_old, which the last release frees; a pin with one holder frees it now */
static void
pin_retire_dv(SiftF2PartPin *pin)
{
	if (pin->refcnt <= 1)
		sift_cache_delete_context(pin->dv_cx);
	else if (pin->dv_old == NULL)
		pin->dv_old = pin->dv_cx;
	else if (pin->dv_cx != NULL)
		sift_cache_adopt_in(pin->dv_cx, pin->dv_old);
}

static bool
desc_dv_older(const SiftPartDesc *d, const SiftPartDesc *cur)
{
	if (d->dv_gen != cur->dv_gen)
		return d->dv_gen < cur->dv_gen;
	if (d->dv_blk != cur->dv_blk)
		return d->dv_blk == InvalidBlockNumber || cur->dv_blk != InvalidBlockNumber;
	return d->dv_nblocks < cur->dv_nblocks || d->ndead < cur->ndead;
}

void
sift_f2_pin_take_desc(SiftF2PartPin *pin, const SiftPartDesc *d)
{
	if (pin->refcnt > 1 && desc_dv_older(d, &pin->desc))
		return;
	pin->desc = *d;
	pin->dv_current = false;
}

static void
pin_load_dv(Relation rel, SiftF2PartPin *pin, const SiftPartDesc *d)
{
	MemoryContext cx = NULL;
	SiftDv	   *dv = NULL;
	uint32		len = 0;

	if (d->dv_blk != InvalidBlockNumber)
	{
		/* MEM[MEM-IDLE-06]: cachebudget f2 part pin lazy dv_cx (0 B if no delvec; 1 KB min on first load) */
		MemoryContext old;
		uint16	   *rows;

		cx = sift_cache_create_context_in(CurrentMemoryContext, "sift cache f2 part pin dv");
		old = MemoryContextSwitchTo(cx);
		rows = palloc(sizeof(uint16) * pin->part->hdr.ngranules);
		for (uint32 g = 0; g < pin->part->hdr.ngranules; g++)
			rows[g] = pin->gdir[g].nrows;
		dv = sift_dv_read_stream(rel, d, pin->part_id, rows, &len);
#ifdef SIFT_TESTING
		sift_test_dv_full_loads++;
#endif
		pfree(rows);
		MemoryContextSwitchTo(old);
		sift_cache_adopt_in(cx, pin->cx);
	}
	pin_retire_dv(pin);
	pin->dv_cx = cx;
	pin->dv = dv;
	pin->dv_gen = d->dv_gen;
	pin->dv_blk = d->dv_blk;
	pin->dv_len = len;
	if (pin->dv_cov_valid &&
		(pin->dv_cov_gen != d->dv_gen || pin->dv_cov_blk != d->dv_blk || pin->dv_cov_len != len))
	{
		if (pin->dv_cov_bits != NULL)
		{
			pfree(pin->dv_cov_bits);
			pin->dv_cov_bits = NULL;
		}
		pin->dv_cov_valid = false;
	}
}

static const SiftDv *
pin_dv_ensure(Relation rel, SiftF2PartPin *pin, bool have_slen, uint32 cur_slen)
{
	const SiftPartDesc *d = &pin->desc;

	if (!pin->dv_current)
	{
		if (d->dv_gen != pin->dv_gen || d->dv_blk != pin->dv_blk ||
			(sift_dvd_part_takes(d) &&
			 (have_slen ? cur_slen : sift_dv_stream_len(rel, d->dv_blk)) != pin->dv_len))
		{
			pin_load_dv(rel, pin, d);
			if (!pin->uncached)
			{
				sift_cache_resync_context(pin->cx);
				if (!sift_cache_commit())
					sift_f2_pin_uncache(pin);
			}
		}
		pin->dv_current = true;
	}
	return pin->dv;
}

const SiftDv *
sift_f2_pin_dv(Relation rel, SiftF2PartPin *pin)
{
	return pin_dv_ensure(rel, pin, false, 0);
}

static bool
pin_dv_cov_clean(Relation rel, SiftF2PartPin *pin, uint32 g, bool *have_slen, uint32 *slen_out)
{
	const SiftPartDesc *d = &pin->desc;
	bool		takes;

	if (d->dv_blk == InvalidBlockNumber)
		return true;
	takes = sift_dvd_part_takes(d);
	/*
	 * When the full DV is already loaded for (dv_gen, dv_blk), probe the
	 * delta-tail stream length at most once and reuse it for both coverage
	 * and full-DV freshness so a warm dirty granule never reads dv_blk twice.
	 */
	if (pin->dv != NULL && pin->dv_gen == d->dv_gen && pin->dv_blk == d->dv_blk)
	{
		uint32		cur_len = pin->dv_len;

		if (takes)
		{
			cur_len = sift_dv_stream_len(rel, d->dv_blk);
			*have_slen = true;
			*slen_out = cur_len;
		}
		if (cur_len == pin->dv_len)
		{
			pin->dv_current = true;
			if (pin->dv_cov_valid && pin->dv_cov_gen == d->dv_gen && pin->dv_cov_blk == d->dv_blk &&
				(!takes || pin->dv_cov_len == cur_len) &&
				(g >> 6) < pin->dv_cov_nwords &&
				((pin->dv_cov_bits[g >> 6] >> (g & 63)) & 1) == 0)
			{
#ifdef SIFT_TESTING
				sift_test_dv_v2_neg_hits++;
#endif
				return true;
			}
			return false;
		}
	}
	if (!pin->dv_cov_valid || pin->dv_cov_gen != d->dv_gen || pin->dv_cov_blk != d->dv_blk ||
		(takes && (*have_slen ? *slen_out : (*have_slen = true, *slen_out = sift_dv_stream_len(rel, d->dv_blk))) != pin->dv_cov_len))
	{
		MemoryContext old = MemoryContextSwitchTo(pin->cx);
		uint64	   *bits = NULL;
		uint32		nwords = 0;
		uint32		slen = 0;
		bool		ok = sift_dv_read_coverage(rel, d, &bits, &nwords, &slen);

		MemoryContextSwitchTo(old);
		if (pin->dv_cov_bits != NULL)
		{
			pfree(pin->dv_cov_bits);
			pin->dv_cov_bits = NULL;
		}
		pin->dv_cov_valid = ok;
		pin->dv_cov_bits = bits;
		pin->dv_cov_nwords = nwords;
		pin->dv_cov_gen = d->dv_gen;
		pin->dv_cov_blk = d->dv_blk;
		pin->dv_cov_len = slen;
		if (ok)
		{
			*have_slen = true;
			*slen_out = slen;
		}
	}
	if (!pin->dv_cov_valid)
		return false;
	if ((g >> 6) < pin->dv_cov_nwords && ((pin->dv_cov_bits[g >> 6] >> (g & 63)) & 1) == 0)
	{
#ifdef SIFT_TESTING
		sift_test_dv_v2_neg_hits++;
#endif
		return true;
	}
	return false;
}

const SiftDvGran *
sift_f2_pin_dv_granule(Relation rel, SiftF2PartPin *pin, uint32 g)
{
	const SiftDv *dv;
	bool		have_slen = false;
	uint32		cur_slen = 0;

	if (!pin->dv_current)
	{
		if (pin_dv_cov_clean(rel, pin, g, &have_slen, &cur_slen))
			return NULL;
	}
	else if (pin->dv == NULL)
		return NULL;
	else if (pin->dv_cov_valid && (g >> 6) < pin->dv_cov_nwords &&
			 ((pin->dv_cov_bits[g >> 6] >> (g & 63)) & 1) == 0)
	{
#ifdef SIFT_TESTING
		sift_test_dv_v2_neg_hits++;
#endif
		return NULL;
	}
	dv = pin_dv_ensure(rel, pin, have_slen, cur_slen);
	return dv != NULL ? sift_dv_granule(dv, g) : NULL;
}
