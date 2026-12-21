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
sift_granule_state_digest_col_patch(SiftGranuleColDigest **cols, uint32 *ncols,
									uint32 *cap, const SiftColDeltaPatch *p)
{
	SiftGranuleColDigest *arr = *cols;
	uint32		n = *ncols;
	uint32		idx = n;

	for (uint32 i = 0; i < n; i++)
		if (arr[i].attnum == p->attnum)
		{
			idx = i;
			break;
		}
	if (idx == n)
	{
		if (n == *cap)
		{
			*cap = *cap == 0 ? 8 : *cap * 2;
			arr = arr == NULL ? palloc_array(SiftGranuleColDigest, *cap) : repalloc_array(arr, SiftGranuleColDigest, *cap);
			*cols = arr;
		}
		arr[n] = (SiftGranuleColDigest) {
			.attnum = p->attnum,
			.hash_lo = SIFT_GSTATE_HASH_SEED0,
			.hash_hi = SIFT_GSTATE_HASH_SEED1
		};
		*ncols = n + 1;
	}
	sift_granule_state_digest_patch(&arr[idx].hash_lo, &arr[idx].hash_hi, p);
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

bool
sift_granule_state_project_digest(const SiftGranuleStateSec *sec, const SiftGranuleState *st,
								  uint64 att_bloom, uint64 *h0_out, uint64 *h1_out)
{
	const SiftGranuleColDigest *cols;
	uint64		h0 = 0;
	uint64		h1 = 0;
	bool		any = false;

	*h0_out = 0;
	*h1_out = 0;
	if (sec == NULL || st == NULL || att_bloom == 0 || st->col_count == 0)
		return false;
	cols = (const SiftGranuleColDigest *) ((const char *) sec + sizeof(SiftGranuleStateHeader) +
										   (Size) sec->hdr.count * sizeof(SiftGranuleState));
	for (uint32 i = 0; i < st->col_count; i++)
	{
		const SiftGranuleColDigest *c = &cols[st->col_off + i];

		if ((sift_cd_att_bit(c->attnum) & att_bloom) == 0)
			continue;
		h0 ^= c->hash_lo;
		h1 ^= c->hash_hi;
		any = true;
	}
	if (!any)
		return false;
	if (h0 == 0 && h1 == 0)
		h0 = 1;
	*h0_out = h0;
	*h1_out = h1;
	return true;
}

void *
sift_granule_state_serialize_cols(const SiftGranuleState *entries, uint32 count,
								  const SiftGranuleColDigest *cols, uint32 col_count,
								  uint16 hdr_flags, uint64 *len_out)
{
	uint64		entry_bytes;
	uint64		col_bytes;
	uint64		bytes;
	SiftGranuleStateSec *sec;

	*len_out = 0;
	if (entries == NULL || count == 0)
		return NULL;
	if ((uint64) count > (MaxAllocSize - sizeof(SiftGranuleStateHeader)) / sizeof(SiftGranuleState))
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
						errmsg("sift: granule state section exceeds allocation limit (%u entries)", count),
						errhint("Compact or rebuild the relation to reduce per-granule state entries.")));
	entry_bytes = (uint64) count * sizeof(SiftGranuleState);
	if ((uint64) col_count > (MaxAllocSize - sizeof(SiftGranuleStateHeader) - entry_bytes) / sizeof(SiftGranuleColDigest))
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
						errmsg("sift: granule state section exceeds allocation limit (%u column digests)", col_count),
						errhint("Compact or rebuild the relation to reduce per-granule state entries.")));
	col_bytes = (uint64) col_count * sizeof(SiftGranuleColDigest);
	bytes = sizeof(SiftGranuleStateHeader) + entry_bytes + col_bytes;
	sec = palloc((Size) bytes);
	sec->hdr = (SiftGranuleStateHeader) {
		.magic = SIFT_GRANULE_STATE_MAGIC,
		.version = SIFT_GRANULE_STATE_VERSION,
		.flags = hdr_flags,
		.count = count,
		.col_count = col_count
	};
	memcpy(sec->entries, entries, (Size) entry_bytes);
	if (col_count > 0)
		memcpy((char *) sec + sizeof(SiftGranuleStateHeader) + entry_bytes, cols, (Size) col_bytes);
	*len_out = bytes;
	return sec;
}

void *
sift_granule_state_serialize(const SiftGranuleState *entries, uint32 count, uint16 hdr_flags, uint64 *len_out)
{
	sift_phase_visit(sift_resource_id(col_granule_refresh, serialize_visits, count));
	return sift_granule_state_serialize_cols(entries, count, NULL, 0, hdr_flags, len_out);
}

SiftGranuleStateSec *
sift_granule_state_read(Relation rel, const SiftPart *part)
{
	uint64		len = 0;
	SiftGranuleStateSec *sec;

	bool		legacy = false;

	if (part == NULL)
		return NULL;
	sift_phase_visit(sift_resource_id(col_granule_refresh, read_visits, count));
	sec = sift_part_read_section(rel, part, SEC_GRANULE_STATE, &len);
	if (sec == NULL)
		return NULL;
	if (len < sizeof(SiftGranuleStateHeader) ||
		sec->hdr.magic != SIFT_GRANULE_STATE_MAGIC ||
		(sec->hdr.flags & ~SIFT_GSTATE_HDR_KNOWN) != 0)
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "The granule state section is invalid.");
	if (sec->hdr.version == SIFT_GRANULE_STATE_VERSION_LEGACY)
	{
		const uint64 legacy_entry_size = offsetof(SiftGranuleState, col_off);
		SiftGranuleStateSec *out;

		if (sec->hdr.col_count != 0 ||
			(len - sizeof(SiftGranuleStateHeader)) / legacy_entry_size != sec->hdr.count ||
			(len - sizeof(SiftGranuleStateHeader)) % legacy_entry_size != 0 ||
			(uint64) sec->hdr.count > (MaxAllocSize - sizeof(SiftGranuleStateHeader)) / sizeof(SiftGranuleState))
			SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "The granule state section is invalid.");
		out = palloc(sizeof(SiftGranuleStateHeader) + (Size) sec->hdr.count * sizeof(SiftGranuleState));
		out->hdr = sec->hdr;
		out->hdr.version = SIFT_GRANULE_STATE_VERSION;
		for (uint32 i = 0; i < sec->hdr.count; i++)
		{
			memcpy(&out->entries[i], (const char *) sec->entries + (Size) i * legacy_entry_size, legacy_entry_size);
			out->entries[i].col_off = 0;
			out->entries[i].col_count = 0;
		}
		pfree(sec);
		sec = out;
		legacy = true;
	}
	else if (sec->hdr.version != SIFT_GRANULE_STATE_VERSION ||
			 (len - sizeof(SiftGranuleStateHeader)) < (uint64) sec->hdr.count * sizeof(SiftGranuleState) ||
			 (len - sizeof(SiftGranuleStateHeader) - (uint64) sec->hdr.count * sizeof(SiftGranuleState)) !=
			 (uint64) sec->hdr.col_count * sizeof(SiftGranuleColDigest))
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "The granule state section is invalid.");
	for (uint32 i = 0; i < sec->hdr.count; i++)
	{
		if ((sec->entries[i].flags & ~SIFT_GSTATE_KNOWN) != 0 ||
			(i > 0 && sec->entries[i].slot <= sec->entries[i - 1].slot) ||
			(uint64) sec->entries[i].col_off + sec->entries[i].col_count > sec->hdr.col_count)
			SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "The granule state section entries are invalid.");
		if (legacy)
			sec->entries[i].flags &= ~SIFT_GSTATE_EXACT_DIGEST;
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
