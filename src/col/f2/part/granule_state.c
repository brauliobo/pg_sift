#include "postgres.h"
#include "core/bounds.h"

#include "common/hashfn.h"

#include "col/f2/meta.h"
#include "col/f2/part/granule_state.h"
#include "core/page_io.h"

static inline void
mix_bytes(uint64 *h0, uint64 *h1, const void *data, int len)
{
	*h0 = DatumGetUInt64(hash_bytes_extended((const unsigned char *) data, len, *h0));
	*h1 = DatumGetUInt64(hash_bytes_extended((const unsigned char *) data, len, *h1));
}

void
sift_granule_state_digest_patch(uint64 *h0, uint64 *h1, const SiftColDeltaPatch *p)
{
	struct
	{
		int16		attnum;
		uint16		row;
		uint8		flags;
		uint8		tag;
		uint16		pad;
	}			hdr;

	hdr.attnum = p->attnum;
	hdr.row = p->row_ordinal;
	hdr.flags = p->flags;
	hdr.tag = p->tag;
	hdr.pad = 0;
	mix_bytes(h0, h1, &hdr, (int) sizeof(hdr));
	if (!(p->flags & SIFT_CDCOL_IS_NULL))
	{
		const SiftCellKind kind = SIFT_CDCOL_KIND(p->flags);

		if (kind == SIFT_CELL_INT)
			mix_bytes(h0, h1, &p->val.i, (int) sizeof(p->val.i));
		else if (kind == SIFT_CELL_F8)
			mix_bytes(h0, h1, &p->val.f, (int) sizeof(p->val.f));
		else
		{
			mix_bytes(h0, h1, &p->vlen, (int) sizeof(p->vlen));
			if (p->vlen > 0)
				mix_bytes(h0, h1, p->val.s, (int) p->vlen);
		}
	}
}

void
sift_granule_state_digest_finish(bool any, uint64 *h0, uint64 *h1)
{
	if (!any)
	{
		*h0 = 0;
		*h1 = 0;
		return;
	}
	if (*h0 == 0 && *h1 == 0)
		*h0 = 1;
}

void *
sift_granule_state_serialize(const SiftGranuleState *entries, uint32 count, uint16 hdr_flags, uint64 *len_out)
{
	uint64		bytes;
	SiftGranuleStateSec *sec;

	*len_out = 0;
	sift_phase_visit(sift_resource_id(col_granule_refresh, serialize_visits, count));
	if (entries == NULL || count == 0)
		return NULL;
	if ((uint64) count > (MaxAllocSize - sizeof(SiftGranuleStateHeader)) / sizeof(SiftGranuleState))
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
						errmsg("sift: granule state section exceeds allocation limit (%u entries)", count),
						errhint("Compact or rebuild the relation to reduce per-granule state entries.")));
	bytes = sizeof(SiftGranuleStateHeader) + (uint64) count * sizeof(SiftGranuleState);
	sec = palloc((Size) bytes);
	sec->hdr = (SiftGranuleStateHeader) {
		.magic = SIFT_GRANULE_STATE_MAGIC,
		.version = SIFT_GRANULE_STATE_VERSION,
		.flags = hdr_flags,
		.count = count,
		.reserved = 0
	};
	memcpy(sec->entries, entries, (Size) count * sizeof(SiftGranuleState));
	*len_out = bytes;
	return sec;
}

SiftGranuleStateSec *
sift_granule_state_read(Relation rel, const SiftPart *part)
{
	uint64		len = 0;
	SiftGranuleStateSec *sec;

	if (part == NULL)
		return NULL;
	sift_phase_visit(sift_resource_id(col_granule_refresh, read_visits, count));
	sec = sift_part_read_section(rel, part, SEC_GRANULE_STATE, &len);
	if (sec == NULL)
		return NULL;
	if (len < sizeof(SiftGranuleStateHeader) ||
		sec->hdr.magic != SIFT_GRANULE_STATE_MAGIC ||
		sec->hdr.version != SIFT_GRANULE_STATE_VERSION ||
		sec->hdr.reserved != 0 ||
		(sec->hdr.flags & ~SIFT_GSTATE_HDR_KNOWN) != 0 ||
		(len - sizeof(SiftGranuleStateHeader)) / sizeof(SiftGranuleState) != sec->hdr.count ||
		(len - sizeof(SiftGranuleStateHeader)) % sizeof(SiftGranuleState) != 0)
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "The granule state section is invalid.");
	for (uint32 i = 0; i < sec->hdr.count; i++)
	{
		if ((sec->entries[i].flags & ~SIFT_GSTATE_KNOWN) != 0 ||
			(i > 0 && sec->entries[i].slot <= sec->entries[i - 1].slot))
			SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "The granule state section entries are invalid.");
	}
	return sec;
}

const SiftGranuleState *
sift_granule_state_find(const SiftGranuleStateSec *sec, uint32 slot)
{
	uint32		lo = 0;
	uint32		hi;

	sift_phase_visit(sift_resource_id(col_granule_refresh, find_visits, count));
	if (sec == NULL || sec->hdr.count == 0)
		return NULL;
	hi = sec->hdr.count;
	while (lo < hi)
	{
		uint32		mid = lo + (hi - lo) / 2;

		if (sec->entries[mid].slot < slot)
			lo = mid + 1;
		else if (sec->entries[mid].slot > slot)
			hi = mid;
		else
			return &sec->entries[mid];
	}
	return NULL;
}

void
sift_granule_state_ensure_compat(Relation rel)
{
	SiftColMetaPageData meta = sift_col_meta_read(rel);

	if (meta.common.format_minor < SIFT_F2_FMT_2_3 ||
		(meta.common.compat_flags & SIFT_F23_GRANULE_STATE) == 0)
		sift_col_meta_upgrade_minor(rel, SIFT_F2_FMT_2_3, SIFT_F23_GRANULE_STATE);
}
