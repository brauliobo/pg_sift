#include "postgres.h"
#include "core/bounds.h"

#include "common/hashfn.h"
#include "utils/memutils.h"

#include "col/f2/del/delvec_delta.h"
#include "col/f2/part/format.h"
#include "col/f2/preagg/cd_stamp.h"
#include "col/f2/preagg/merge.h"
#include "col/f2/preagg/v2.h"
#include "core/maint/vacuum.h"
#include "core/memtrack.h"
#include "core/page_io.h"
#include "table/f2/col_delta/col_delta.h"
#include "table/f2/col_delta/io.h"

StaticAssertDecl(SEC_PREAGG_CD_STAMPS > SEC_COMPACT_LINEAGE,
				 "column delta stamps must follow compaction lineage in the part tag range");
StaticAssertDecl((SIFT_DERIVED_BATCH_CD & (SIFT_DERIVED_RETAINED | SIFT_DERIVED_PART_PARTIALS)) == 0,
				 "column delta batches require a distinct derived record flag");

static inline int
patch_leaf(const SiftF2Store *store, int16 attnum)
{
	if (attnum <= 0 || store == NULL)
		return -1;
	if (store->host->host_kind == SIFT_F2_HOST_TABLE)
		return attnum <= store->natts ? store->att_first[attnum] : -1;
	return attnum - 1 < store->ncols ? (int) (attnum - 1) : -1;
}

static inline bool
patch_relevant(const SiftColDeltaPatch *p, uint64 att_bloom, const Bitmapset *inputs, const SiftF2Store *store)
{
	int			leaf;

	if (p->attnum == SIFT_CD_ATT_TID_REMAP || (sift_cd_att_bit(p->attnum) & att_bloom) == 0)
		return false;
	if (inputs == NULL || store == NULL)
		return true;
	leaf = patch_leaf(store, p->attnum);
	return leaf >= 0 && bms_is_member(leaf, inputs);
}

static inline void
mix_bytes(uint64 *h0, uint64 *h1, const void *data, int len)
{
	*h0 = DatumGetUInt64(hash_bytes_extended((const unsigned char *) data, len, *h0));
	*h1 = DatumGetUInt64(hash_bytes_extended((const unsigned char *) data, len, *h1));
}

SiftPreaggCdDigest *
sift_preagg_cd_begin(const SiftColDeltaPartMap *cd_map, uint32 ng)
{
	sift_phase_visit(sift_resource_id(col_preagg_refresh, begin_visits, count));
	return cd_map != NULL ? palloc0_array(SiftPreaggCdDigest, Max(ng, 1)) : NULL;
}

SiftPreaggCdDigest
sift_preagg_cd_granule_digest(const SiftColDeltaGranMap *gm, uint64 att_bloom,
							  const Bitmapset *inputs, const SiftF2Store *store)
{
	SiftColDeltaPatchIter it;
	uint64		h0 = UINT64CONST(0x9e3779b97f4a7c15);
	uint64		h1 = UINT64CONST(0xbf58476d1ce4e5b9);
	bool		any = false;

	sift_phase_visit(sift_resource_id(col_preagg_refresh, granule_digest_visits, count));

	if (gm == NULL || att_bloom == 0 || (gm->attnum_bloom & att_bloom) == 0)
		return (SiftPreaggCdDigest) {0, 0};
	sift_col_delta_patches_all(&it, gm);
	for (const SiftColDeltaPatch *p; (p = sift_col_delta_patch_next(&it)) != NULL;)
	{
		struct
		{
			int16		attnum;
			uint16		row;
			uint8		flags;
			uint8		tag;
			uint16		pad;
		}			hdr;

		if (!patch_relevant(p, att_bloom, inputs, store))
			continue;
		any = true;
		hdr.attnum = p->attnum;
		hdr.row = p->row_ordinal;
		hdr.flags = p->flags;
		hdr.tag = p->tag;
		hdr.pad = 0;
		mix_bytes(&h0, &h1, &hdr, (int) sizeof(hdr));
		if (!(p->flags & SIFT_CDCOL_IS_NULL))
		{
			const SiftCellKind kind = SIFT_CDCOL_KIND(p->flags);

			if (kind == SIFT_CELL_INT)
				mix_bytes(&h0, &h1, &p->val.i, (int) sizeof(p->val.i));
			else if (kind == SIFT_CELL_F8)
				mix_bytes(&h0, &h1, &p->val.f, (int) sizeof(p->val.f));
			else
			{
				mix_bytes(&h0, &h1, &p->vlen, (int) sizeof(p->vlen));
				if (p->vlen > 0)
					mix_bytes(&h0, &h1, p->val.s, (int) p->vlen);
			}
		}
	}
	if (!any)
		return (SiftPreaggCdDigest) {0, 0};
	if (h0 == 0 && h1 == 0)
		h0 = 1;
	return (SiftPreaggCdDigest) {h0, h1};
}

SiftPreaggCdSec *
sift_preagg_cd_read(Relation index, const SiftDerivedRecord *record, const SiftPart *part)
{
	uint64		len = 0;
	SiftPreaggCdSec *sec;

	if (record == NULL || !(record->link.flags & SIFT_DERIVED_BATCH_CD))
		return NULL;
	sec = sift_part_read_section(index, part, SEC_PREAGG_CD_STAMPS, &len);
	if (sec == NULL)
		return NULL;
	if (len < offsetof(SiftPreaggCdSec, entries) || sec->magic != SIFT_PREAGG_CD_MAGIC ||
		(len - offsetof(SiftPreaggCdSec, entries)) != (uint64) sec->count * sizeof(SiftPreaggCdEntry))
		SIFT_SEG_CORRUPT(index, part->hdr.part_gen, "The pre-aggregate column delta stamp section is invalid.");
	return sec;
}

SiftPreaggCdDigest
sift_preagg_cd_slot(const SiftPreaggCdSec *sec, uint32 slot)
{
	uint32		lo = 0;
	uint32		hi;

	sift_phase_visit(sift_resource_id(col_preagg_refresh, slot_visits, count));

	if (sec == NULL || sec->count == 0)
		return (SiftPreaggCdDigest) {0, 0};
	hi = sec->count;
	while (lo < hi)
	{
		uint32		mid = lo + (hi - lo) / 2;

		if (sec->entries[mid].slot < slot)
			lo = mid + 1;
		else if (sec->entries[mid].slot > slot)
			hi = mid;
		else
			return (SiftPreaggCdDigest) {sec->entries[mid].h0, sec->entries[mid].h1};
	}
	return (SiftPreaggCdDigest) {0, 0};
}

void *
sift_preagg_cd_serialize(const SiftPreaggCdDigest *digests, uint32 ng, uint64 *len)
{
	uint32		count = 0;
	Size		bytes;
	SiftPreaggCdSec *sec;

	sift_phase_visit(sift_resource_id(col_preagg_refresh, serialize_visits, count));

	*len = 0;
	if (digests == NULL)
		return NULL;
	for (uint32 g = 0; g < ng; g++)
		if (!sift_preagg_cd_is_zero(digests[g]))
			count++;
	if (count == 0)
		return NULL;
	bytes = offsetof(SiftPreaggCdSec, entries) + (Size) count * sizeof(SiftPreaggCdEntry);
	sec = palloc(bytes);
	sec->magic = SIFT_PREAGG_CD_MAGIC;
	sec->count = count;
	count = 0;
	for (uint32 g = 0; g < ng; g++)
		if (!sift_preagg_cd_is_zero(digests[g]))
			sec->entries[count++] = (SiftPreaggCdEntry) {
				.slot = g, .pad = 0, .h0 = digests[g].h0, .h1 = digests[g].h1
			};
	*len = bytes;
	return sec;
}

SiftColDeltaPartMap *
sift_preagg_cd_load_part(Relation base, const SiftPlanSnapshot *plan, uint32 part_id,
						 uint64 part_gen, uint32 ngranules, uint64 att_bloom)
{
	Snapshot	snap;
	SiftTblVis	vis;
	SiftColDeltaPrune prune = {.part_gen = part_gen, .attnum_bloom = att_bloom};

	sift_phase_visit(sift_resource_id(col_preagg_refresh, load_part_visits, count));

	if (plan == NULL || plan->tails == NULL || att_bloom == 0)
		return NULL;
	for (int i = 0; i < plan->npartitions; i++)
	{
		if ((uint32) plan->partitions[i].part_id != part_id)
			continue;
		if (!plan->tails[i].has_col_delta)
			return NULL;
		snap = sift_vacuum_maint_snap(true);
		if (snap == NULL)
			return NULL;
		sift_tbl_f2_vis_begin(&vis, base, snap);
		return sift_col_delta_load_map_pruned(base, &plan->partitions[i], &plan->tails[i],
											  &prune, ngranules, &vis, plan->manifest_version, NULL);
	}
	return NULL;
}

bool
sift_preagg_cd_apply_rowbuf(SiftRowBuf *rb, const SiftF2Store *store, const SiftColDeltaGranMap *gm,
							const bool *want, uint32 nrows)
{
	sift_phase_visit(sift_resource_id(col_preagg_refresh, apply_rowbuf_visits, count));
	if (gm == NULL)
		return true;
	for (int leaf = 0; leaf < rb->ncols; leaf++)
	{
		SiftColDeltaPatchIter it;
		int16		attnum;

		if (!want[leaf])
			continue;
		attnum = sift_f2_delta_attnum(store, leaf);
		if ((gm->attnum_bloom & sift_cd_att_bit(attnum)) == 0)
			continue;
		sift_col_delta_patches_of(&it, gm, attnum);
		for (const SiftColDeltaPatch *p; (p = sift_col_delta_patch_next(&it)) != NULL;)
		{
			const uint16 r = p->row_ordinal;
			const bool	isnull = (p->flags & SIFT_CDCOL_IS_NULL) != 0;

			if ((rb->parent != NULL && rb->parent[leaf] >= 0) || r >= nrows)
				return false;
			if (!isnull && SIFT_CDCOL_KIND(p->flags) != rb->kinds[leaf])
				return false;
			rb->isnull[leaf][r] = isnull;
			if (p->tag != 0 && rb->tag[leaf] == NULL)
				rb->tag[leaf] = MemoryContextAllocZero(rb->cx, rb->max);
			if (rb->tag[leaf] != NULL)
				rb->tag[leaf][r] = p->tag;
			switch (rb->kinds[leaf])
			{
				case SIFT_CELL_INT:
					rb->i[leaf][r] = isnull ? 0 : p->val.i;
					break;
				case SIFT_CELL_F8:
					rb->f[leaf][r] = isnull ? 0.0 : p->val.f;
					break;
				default:
					rb->slen[leaf][r] = isnull ? 0 : p->vlen;
					if (isnull)
						rb->s[leaf][r] = NULL;
					else
					{
						MemoryContext prev = MemoryContextSwitchTo(rb->cx);

						rb->s[leaf][r] = pnstrdup(p->val.s, p->vlen);
						MemoryContextSwitchTo(prev);
					}
					break;
			}
		}
	}
	return true;
}

bool
sift_preagg_cd_record_current(Relation index, const SiftDerivedBase *base, const SiftPreaggIndexSpec *spec,
							  const SiftDerivedRecord *record, const SiftColDeltaPartMap *cd_map,
							  uint32 start, uint32 ng)
{
	MemoryContext cx;
	MemoryContext old_cx;
	SiftPart   *part;
	SiftPreaggCdSec *sec;
	bool		ok = true;

	sift_phase_visit(sift_resource_id(col_preagg_refresh, record_current_visits, count));

	if (!(record->link.flags & SIFT_DERIVED_BATCH_CD))
	{
		if (cd_map == NULL)
			return true;
		for (uint32 g = start; g < start + ng; g++)
		{
			const SiftColDeltaGranMap *gm = sift_col_delta_gran_map(cd_map, g);

			if (!sift_preagg_cd_is_zero(sift_preagg_cd_granule_digest(gm, spec->att_bloom, spec->input_leaves, base->store)))
				return false;
		}
		return true;
	}
	cx = sift_mem_allocset_create(CurrentMemoryContext, "sift preagg cd check");
	old_cx = MemoryContextSwitchTo(cx);
	part = sift_part_open_desc(index, &record->part, SIFT_DERIVED_PART_ID);
	sec = sift_preagg_cd_read(index, record, part);
	for (uint32 g = start; g < start + ng; g++)
	{
		const SiftColDeltaGranMap *gm = cd_map != NULL ? sift_col_delta_gran_map(cd_map, g) : NULL;
		const SiftPreaggCdDigest cur = sift_preagg_cd_granule_digest(gm, spec->att_bloom, spec->input_leaves, base->store);
		const SiftPreaggCdDigest applied = sift_preagg_cd_slot(sec, g - start);

		if (!sift_preagg_cd_equal(cur, applied))
		{
			ok = false;
			break;
		}
	}
	MemoryContextSwitchTo(old_cx);
	MemoryContextDelete(cx);
	return ok;
}

bool
sift_preagg_cd_source_current(Relation index, const SiftDerivedBase *base, const SiftPreaggIndexSpec *spec,
							  const SiftPlanSnapshot *plan, const SiftDerivedLedger *ledger,
							  const SiftDerivedSourcePart *source)
{
	const uint64 gen = source->part.part_gen;
	const bool	by_granule = ledger->header.link_mode == SIFT_DERIVED_GRANULE_LINKS;
	SiftColDeltaPartMap *cd_map;
	int			pos = sift_derived_lower(ledger, gen);
	SiftDerivedRecord item;
	bool		ok = true;

	if (base == NULL || spec == NULL || plan == NULL)
		return false;
	sift_phase_visit(sift_resource_id(col_preagg_refresh, source_current_visits, count));
	cd_map = sift_preagg_cd_load_part(base->rel, plan, source->part_id, gen, source->part.ngranules, spec->att_bloom);
	while (sift_derived_next_record(ledger, gen, &pos, &item))
	{
		const uint32 start = by_granule ? item.granule : 0;
		const uint32 ng = by_granule ? sift_derived_granule_span(&item) : source->part.ngranules;

		if (item.link.derived_gen == 0 ||
			!sift_preagg_cd_record_current(index, base, spec, &item, cd_map, start, ng))
		{
			ok = false;
			break;
		}
		if (!by_granule)
			break;
	}
	if (cd_map != NULL)
		sift_col_delta_part_map_free(cd_map);
	return ok;
}

uint32
sift_preagg_cd_dirty_granules(Relation index, const SiftDerivedBase *base, const SiftPreaggIndexSpec *spec,
							  const SiftPlanSnapshot *plan, const SiftDerivedLedger *ledger,
							  const SiftDerivedSourcePart *source)
{
	const uint64 gen = source->part.part_gen;
	const bool	by_granule = ledger->header.link_mode == SIFT_DERIVED_GRANULE_LINKS;
	SiftColDeltaPartMap *cd_map;
	int			pos = sift_derived_lower(ledger, gen);
	SiftDerivedRecord item;
	uint32		dirty = 0;

	if (base == NULL || spec == NULL || plan == NULL)
		return Max(source->part.ngranules, 1);
	sift_phase_visit(sift_resource_id(col_preagg_refresh, dirty_granules_visits, count));
	cd_map = sift_preagg_cd_load_part(base->rel, plan, source->part_id, gen, source->part.ngranules, spec->att_bloom);
	while (sift_derived_next_record(ledger, gen, &pos, &item))
	{
		const uint32 start = by_granule ? item.granule : 0;
		const uint32 ng = by_granule ? sift_derived_granule_span(&item) : source->part.ngranules;
		MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift preagg cd dirty");
		MemoryContext old_cx = MemoryContextSwitchTo(cx);
		SiftPreaggCdSec *sec = NULL;

		if (item.link.derived_gen != 0 && (item.link.flags & SIFT_DERIVED_BATCH_CD))
		{
			SiftPart   *part = sift_part_open_desc(index, &item.part, SIFT_DERIVED_PART_ID);

			sec = sift_preagg_cd_read(index, &item, part);
		}
		for (uint32 g = start; g < start + ng; g++)
		{
			const SiftColDeltaGranMap *gm = cd_map != NULL ? sift_col_delta_gran_map(cd_map, g) : NULL;
			const SiftPreaggCdDigest cur = sift_preagg_cd_granule_digest(gm, spec->att_bloom, spec->input_leaves, base->store);
			const SiftPreaggCdDigest applied = sift_preagg_cd_slot(sec, g - start);

			if (!sift_preagg_cd_equal(cur, applied))
				dirty++;
		}
		MemoryContextSwitchTo(old_cx);
		MemoryContextDelete(cx);
		if (!by_granule)
			break;
	}
	if (cd_map != NULL)
		sift_col_delta_part_map_free(cd_map);
	return dirty;
}

void *
sift_preagg_rollup_partials(Relation index, const SiftPreaggIndexSpec *spec, const SiftDictEnc *const *dicts,
							uint32 ng, uint64 rows, uint32 granule_rows, uint8 level,
							SiftSecInput partials, uint64 *out_len)
{
	SiftSecInput in_secs[1] = {{.tag = SEC_PREAGG, .data = partials.data, .len = partials.len}};
	SiftPartIn	in = {.part_id = SIFT_DERIVED_PART_ID, .level = level, .ncols = spec->plan.ncols,
		.nrows = rows, .ngranules = ng, .granule_rows = granule_rows,
		.sections = in_secs, .nsections = 1, .inline_extent_cap = -1};
	SiftPartDesc desc;
	const SiftPart *tmp;
	SiftPreaggMergePart mp;
	const SiftPreaggMergeDicts dictionaries = {.base = dicts, .ncols = spec->plan.ncols};

	*out_len = 0;
	if (partials.data == NULL || partials.len == 0)
		return NULL;
	tmp = sift_part_in_memory(index, &in, &desc);
	mp = (SiftPreaggMergePart) {.rel = index, .part = sift_preagg_part_open(index, tmp)};
	if (mp.part == NULL)
		return NULL;
	return sift_preagg_merge_parts(&mp, 1, SIFT_PREAGG_PART, &dictionaries, out_len);
}

const SiftDv *
sift_preagg_cd_part_dv(Relation index, const SiftDerivedRecord *old, const SiftGranuleDesc *dir, uint32 ng)
{
	SiftPart   *old_part;
	uint64		len = 0;
	const SiftDvHeaderData *hdr;
	SiftDvHorizon hz;
	const char *why = NULL;
	uint16	   *rows;

	sift_phase_visit(sift_resource_id(col_preagg_refresh, part_dv_visits, count));

	if (old == NULL || old->link.derived_gen == 0 || old->link.src_dv_gen == 0 ||
		(old->link.flags & SIFT_DERIVED_UNSETTLED_DV))
		return NULL;
	old_part = sift_part_open_desc(index, &old->part, SIFT_DERIVED_PART_ID);
	hdr = sift_part_read_section(index, old_part, SEC_DELVEC, &len);
	if (hdr == NULL || len < sizeof(*hdr) || len > PG_UINT32_MAX || hdr->ngranules != ng ||
		hdr->part_gen != old->link.src_gen || hdr->dv_gen == 0 || hdr->dv_gen > old->link.src_dv_gen)
		return NULL;
	rows = palloc_array(uint16, Max(ng, 1));
	for (uint32 g = 0; g < ng; g++)
		rows[g] = dir[g].nrows;
	sift_dvd_horizon_open(&hz);
	return sift_dvd_deserialize((const char *) hdr, (uint32) len, old->link.src_gen, hdr->dv_gen, rows, &hz.ops, &why);
}

static bool
same_dictionary(const SiftPartDict *stored, const SiftDictEnc *base)
{
	sift_phase_visit(sift_resource_id(col_preagg_refresh, same_dictionary_visits, count));
	if (stored == NULL || base == NULL)
		return stored == NULL && base == NULL;
	if (stored->n != base->n)
		return false;
	for (uint32 i = 0; i < stored->n; i++)
	{
		const uint32 len = stored->off[i + 1] - stored->off[i];

		if (len != base->len[i] || memcmp(stored->bytes + stored->off[i], base->p[i], len) != 0)
			return false;
	}
	return true;
}

bool
sift_preagg_dicts_match(Relation index, const SiftDerivedRecord *old, const SiftPart *part,
						const SiftPreaggIndexSpec *spec, const SiftDictEnc *const *dicts)
{
	sift_phase_visit(sift_resource_id(col_preagg_refresh, dicts_match_visits, count));
	for (int leaf = -1; !(old->link.flags & SIFT_DERIVED_BASE_DICT_REF) &&
		 (leaf = bms_next_member(spec->dict_leaves, leaf)) >= 0;)
		if (!bms_is_member(leaf, spec->image_leaves) &&
			!same_dictionary(sift_part_dict_load(index, part, leaf, SIFT_DICT_KIND_STR), dicts[leaf]))
			return false;
	return true;
}

bool
sift_preagg_image_deletes_preserved(const SiftDv *old, uint32 base_g, const SiftDv *dv, uint32 start, uint32 stop)
{
	sift_phase_visit(sift_resource_id(col_preagg_refresh, image_deletes_visits, count));
	for (int i = 0; old != NULL && i < old->ndirty; i++)
	{
		const SiftDvGran *a = &old->gran[i];
		const uint32 g = base_g + a->granule_id;
		const SiftDvGran *b;
		int			row = 0;

		if (g < start || g >= stop)
			continue;
		b = dv != NULL ? sift_dv_granule(dv, g) : NULL;
		if (b == NULL)
			return false;
		for (int j = 0; j < b->ndead && row < a->ndead; j++)
			row += b->rows[j] == a->rows[row];
		if (row != a->ndead)
			return false;
	}
	return true;
}
