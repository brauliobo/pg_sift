#include "postgres.h"

#include "utils/memutils.h"

#include "col/api/rel.h"
#include "col/f2/agg/preagg_cost_hdr.h"
#include "col/f2/agg/preagg_lattice.h"
#include "col/f2/derived/ledger_dir.h"
#include "col/f2/preagg/v2_soa.h"
#include "core/horizon.h"

#define DERIVED_HDR_CACHE_SIZE	64

enum
{
	HDR_Q_NONE = 0,
	HDR_Q_COLD = 1,
	HDR_Q_HOT = 2
};

typedef struct DerivedHdrCacheEntry
{
	RelFileLocator locator;
	BlockNumber link_blk;
	uint32		nlinks;
	uint64		link_gen;
	SiftDerivedLinkHeader header;
	PreaggCubeStatsCache cube_stats;
	bool		family_meta_loaded;
	bool		family_meta_global;
	bool		has_family_meta;
	SiftPreaggFamilyMeta family_meta;
	int8		prev;
	int8		next;
	uint8		queue;
	bool		valid;
} DerivedHdrCacheEntry;

typedef struct DerivedHdrQueue
{
	int8		head;
	int8		tail;
} DerivedHdrQueue;

static DerivedHdrCacheEntry hdr_entries[DERIVED_HDR_CACHE_SIZE];
static DerivedHdrQueue hdr_cold = {-1, -1};
static DerivedHdrQueue hdr_hot = {-1, -1};
static int	hdr_nused;

static double
hdr_sample_soa_cube_cells(Relation index, const SiftPreaggPart *pp, int k, double fallback)
{
	const SiftPreaggCubeDesc *cd = &pp->cube[k];
	const SiftSecDirEntry *sec = sift_part_section(pp->part, pp->sec_tag);
	const uint32 ng = pp->hdr.ngranules;
	const uint32 nsample = Min(ng, 4u);
	uint64		total_cells = 0;
	uint32		sampled = 0;

	if (sec == NULL || pp->wire_layout != SIFT_PAG_WIRE_SOA || ng == 0)
		return fallback;
	for (uint32 i = 0; i < nsample; i++)
	{
		const uint32 g = nsample == 1 ? 0 : (uint32) (((uint64) i * (ng - 1)) / (nsample - 1));
		uint32		span[2] = {0, 0};
		uint64		wlen;
		uint8		hdr[16];
		uint32		nc = 0;

		if ((uint64) cd->gran_dir_off + ((uint64) g + 2) * sizeof(uint32) > pp->sec_len)
			break;
		sift_part_read_section_bytes(index, pp->part, sec,
									 pp->sec_base + cd->gran_dir_off + (uint64) g * sizeof(uint32),
									 sizeof(span), span);
		if (span[1] < span[0])
			continue;
		wlen = (uint64) (span[1] - span[0]);
		if (wlen == 0)
		{
			sampled++;
			continue;
		}
		if ((uint64) cd->cells_off + (uint64) span[1] > pp->sec_len)
			continue;
		sift_part_read_section_bytes(index, pp->part, sec,
									 pp->sec_base + cd->cells_off + (uint64) span[0],
									 Min(wlen, (uint64) sizeof(hdr)), hdr);
		if (sift_preagg_soa_gran_inspect(cd, hdr, Min(wlen, (uint64) sizeof(hdr)), NULL, &nc, NULL, NULL))
		{
			total_cells += nc;
			sampled++;
		}
	}
	return sampled > 0 ? ((double) total_cells / (double) sampled) * (double) ng : fallback;
}

static void
hdr_sample_cube_stats(Relation index, const SiftColMetaPageData *meta, const SiftDerivedLinkHeader *header,
					  PreaggCubeStatsCache *out)
{
	MemoryContext scratch;
	MemoryContext old;
	SiftDerivedLedger ledger = {0};
	SiftDerivedRecord sample = {0};
	bool		have_sample = false;

	memset(out, 0, sizeof(*out));
	if (header->derived_state != SIFT_DERIVED_READY || header->total_linked_rows == 0 || meta->nderived_links == 0)
		return;
	scratch = AllocSetContextCreate(CurrentMemoryContext, "sift preagg cost sample", ALLOCSET_SMALL_SIZES);
	old = MemoryContextSwitchTo(scratch);
	if (sift_derived_meta_has_dir(meta))
	{
		sift_derived_dir_read(index, meta, &ledger, true, &sample);
		have_sample = sample.link.derived_gen != 0;
	}
	else
	{
		const SiftDerivedRecord *rec;

		sift_derived_ledger_read(index, meta, &ledger, false);
		rec = sift_derived_record(&ledger, SIFT_DERIVED_GLOBAL_GEN);
		if (rec != NULL && rec->link.derived_gen != 0)
		{
			sample = *rec;
			have_sample = true;
		}
		else
		{
			for (int i = 0; i < ledger.n; i++)
			{
				SiftDerivedRecord item;
				const SiftDerivedRecord *r = sift_derived_get(&ledger, i, &item);

				if (r->link.derived_gen != 0)
				{
					sample = *r;
					have_sample = true;
					break;
				}
			}
		}
	}
	if (have_sample)
	{
		const SiftPart *part = sift_part_open_desc(index, &sample.part, sift_derived_part_id(index));
		const SiftPreaggPart *pp = part != NULL ? sift_preagg_part_open(index, part) : NULL;

		if (pp != NULL && pp->hdr.ncubes > 0 && pp->hdr.ncubes <= SIFT_PREAGG_MAX_CUBES)
		{
			out->ncubes = pp->hdr.ncubes;
			for (int k = 0; k < pp->hdr.ncubes; k++)
			{
				const SiftPreaggCubeStats st = sift_preagg_part_cube_stats(pp, k);

				out->cube_bytes[k] = st.bytes;
				out->cube_cells[k] = hdr_sample_soa_cube_cells(index, pp, k, st.est_cells);
				out->total_cube_bytes += st.bytes;
			}
			out->sample_part_bytes = sample.part.nbytes;
			out->valid = true;
		}
	}
	MemoryContextSwitchTo(old);
	MemoryContextDelete(scratch);
}

static void
queue_unlink(DerivedHdrCacheEntry *entries, DerivedHdrQueue *q, int8 slot)
{
	const int8	prev = entries[slot].prev;
	const int8	next = entries[slot].next;

	if (prev >= 0)
		entries[prev].next = next;
	else
		q->head = next;
	if (next >= 0)
		entries[next].prev = prev;
	else
		q->tail = prev;
	entries[slot].prev = -1;
	entries[slot].next = -1;
	entries[slot].queue = HDR_Q_NONE;
}

static void
queue_push_front(DerivedHdrCacheEntry *entries, DerivedHdrQueue *q, uint8 qid, int8 slot)
{
	entries[slot].prev = -1;
	entries[slot].next = q->head;
	if (q->head >= 0)
		entries[q->head].prev = slot;
	else
		q->tail = slot;
	q->head = slot;
	entries[slot].queue = qid;
}

/*
 * Bounded O(1) sweep-resistant header cache: un-reused entries sit on a cold
 * LIFO queue (evicting cold.head prevents cyclic scans larger than the cache
 * from thrashing resident entries), while reused entries are promoted to a hot
 * LRU queue (evicting hot.tail ages out dropped or reindexed locators).
 */
bool
sift_agg_preagg_cached_header(Relation index, const SiftColMetaPageData *meta,
							  SiftDerivedLinkHeader *out, PreaggCubeStatsCache *stats_out)
{
	SiftDerivedLedger ledger;
	PreaggCubeStatsCache stats = {0};
	int8		match_slot = -1;
	int8		slot;

	for (int i = 0; i < hdr_nused; i++)
	{
		if (!hdr_entries[i].valid || !RelFileLocatorEquals(hdr_entries[i].locator, index->rd_locator))
			continue;
		match_slot = (int8) i;
		if (hdr_entries[i].link_blk == meta->derived_link_blk &&
			hdr_entries[i].nlinks == meta->nderived_links &&
			hdr_entries[i].link_gen == meta->derived_link_gen)
		{
			queue_unlink(hdr_entries, hdr_entries[i].queue == HDR_Q_COLD ? &hdr_cold : &hdr_hot, match_slot);
			queue_push_front(hdr_entries, &hdr_hot, HDR_Q_HOT, match_slot);
			*out = hdr_entries[i].header;
			*stats_out = hdr_entries[i].cube_stats;
			return true;
		}
		break;
	}
	sift_derived_ledger_read(index, meta, &ledger, true);
	hdr_sample_cube_stats(index, meta, &ledger.header, &stats);
	*out = ledger.header;
	*stats_out = stats;
	if (match_slot >= 0)
	{
		slot = match_slot;
		queue_unlink(hdr_entries, hdr_entries[slot].queue == HDR_Q_COLD ? &hdr_cold : &hdr_hot, slot);
	}
	else if (hdr_nused < DERIVED_HDR_CACHE_SIZE)
		slot = (int8) hdr_nused++;
	else if (hdr_cold.head >= 0)
	{
		slot = hdr_cold.head;
		queue_unlink(hdr_entries, &hdr_cold, slot);
	}
	else
	{
		slot = hdr_hot.tail;
		queue_unlink(hdr_entries, &hdr_hot, slot);
	}
	hdr_entries[slot] = (DerivedHdrCacheEntry) {
		.locator = index->rd_locator,
		.link_blk = meta->derived_link_blk,
		.nlinks = meta->nderived_links,
		.link_gen = meta->derived_link_gen,
		.header = ledger.header,
		.cube_stats = stats,
		.prev = -1,
		.next = -1,
		.queue = HDR_Q_NONE,
		.valid = true
	};
	if (match_slot >= 0)
		queue_push_front(hdr_entries, &hdr_hot, HDR_Q_HOT, slot);
	else
		queue_push_front(hdr_entries, &hdr_cold, HDR_Q_COLD, slot);
	return false;
}

static bool
hdr_sample_family_meta(Relation index, const SiftColMetaPageData *meta, bool is_global,
					   SiftPreaggFamilyMeta *out)
{
	const bool	guarded = sift_horizon_read_guard(index);
	MemoryContext scratch = AllocSetContextCreate(CurrentMemoryContext, "sift preagg family meta sample", ALLOCSET_SMALL_SIZES);
	MemoryContext old = MemoryContextSwitchTo(scratch);
	SiftDerivedLedger full_ledger = {0};
	uint32		total_parts = 0;
	uint32		sampled = 0;
	bool		has = false;

	memset(out, 0, sizeof(*out));
	sift_derived_ledger_read(index, meta, &full_ledger, false);
	for (uint32 i = 0; full_ledger.records != NULL && i < meta->nderived_links; i++)
	{
		const SiftDerivedRecord *rec = &full_ledger.records[i];
		SiftPart   *dpart;
		SiftPreaggFamilyMeta pm;

		if (rec->link.derived_gen == 0 || rec->part.header_blk == InvalidBlockNumber)
			continue;
		if (is_global && rec->link.src_gen != SIFT_DERIVED_GLOBAL_GEN)
			continue;
		total_parts++;
		if (!is_global && sampled >= 4)
			continue;
		dpart = sift_part_open_desc(index, &rec->part, sift_derived_part_id(index));
		if (dpart != NULL && sift_preagg_family_meta_read(index, dpart, &pm))
		{
			sift_preagg_family_meta_accum(out, &pm);
			has = true;
			sampled++;
		}
	}
	if (has && !is_global && sampled > 0 && total_parts > sampled)
	{
		const double scale = (double) total_parts / (double) sampled;

		out->hdr.total_stream_bytes = (uint64) ((double) out->hdr.total_stream_bytes * scale);
		for (uint16 k = 0; k < out->hdr.ncubes; k++)
		{
			out->cube[k].cell_count = (uint64) ((double) out->cube[k].cell_count * scale);
			out->cube[k].stream_bytes = (uint64) ((double) out->cube[k].stream_bytes * scale);
			out->cube[k].block_count = (uint32) ((double) out->cube[k].block_count * scale);
		}
	}
	MemoryContextSwitchTo(old);
	MemoryContextDelete(scratch);
	sift_horizon_read_unguard(index, guarded);
	return has;
}

bool
sift_agg_preagg_cached_family_meta(Relation index, const SiftColMetaPageData *meta,
								   bool is_global, SiftPreaggFamilyMeta *out)
{
	SiftPreaggFamilyMeta fm;
	int8		match_slot = -1;
	bool		has;

	for (int i = 0; i < hdr_nused; i++)
	{
		if (!hdr_entries[i].valid || !RelFileLocatorEquals(hdr_entries[i].locator, index->rd_locator))
			continue;
		if (hdr_entries[i].link_blk == meta->derived_link_blk &&
			hdr_entries[i].nlinks == meta->nderived_links &&
			hdr_entries[i].link_gen == meta->derived_link_gen)
		{
			match_slot = (int8) i;
			if (hdr_entries[i].family_meta_loaded && hdr_entries[i].family_meta_global == is_global)
			{
				if (hdr_entries[i].has_family_meta)
					*out = hdr_entries[i].family_meta;
				return hdr_entries[i].has_family_meta;
			}
		}
		break;
	}
	has = hdr_sample_family_meta(index, meta, is_global, &fm);
	if (match_slot >= 0)
	{
		hdr_entries[match_slot].family_meta = fm;
		hdr_entries[match_slot].has_family_meta = has;
		hdr_entries[match_slot].family_meta_global = is_global;
		hdr_entries[match_slot].family_meta_loaded = true;
	}
	if (has)
		*out = fm;
	return has;
}
