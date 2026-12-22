/*
 * col/f2/preagg/cell_counts.c - Format 2.4 optional per-cube per-granule exact cell counts
 * (SEC_PREAGG_CELL_COUNTS, capability bit 52).
 */
#include "postgres.h"

#include "utils/palloc.h"

#include "col/f2/preagg/cell_counts.h"
#include "col/f2/preagg/v2_soa.h"
#include "col/f2/preagg/v2_compat.h"
#include "core/span.h"

static bool
inspect_soa_gran(const SiftPreaggCubeDesc *cd, const uint8 *wire, uint64 wlen,
				 SiftPreaggGranCount *out)
{
	SiftSpan	sp = sift_span_make(wire, (size_t) wlen);
	uint8		slice_kind;
	uint32		nblocks = 0,
				total_cells = 0,
				dir_len = 0,
				dir_off;

	*out = (SiftPreaggGranCount) {0};
	if (wlen == 0)
		return true;
	if (!sift_span_try_read_u8(&sp, &slice_kind))
		return false;
	if (slice_kind == SIFT_SOA_SLICE_ROW)
	{
		if (!sift_span_try_read_varint32(&sp, &total_cells))
			return false;
		out->ncells = total_cells;
		out->min_block_cells = (uint16) Min(total_cells, (uint32) PG_UINT16_MAX);
		out->prunable_dim_mask = 0;
		return true;
	}
	if (!sift_soa_slice_is_blocks(slice_kind))
		return false;
	if (!sift_span_try_read_varint32(&sp, &nblocks) || nblocks == 0)
		return false;
	if (!sift_span_try_read_varint32(&sp, &total_cells) || total_cells == 0)
		return false;
	if (!sift_span_try_read_varint32(&sp, &dir_len))
		return false;
	dir_off = (uint32) (sp.ptr - wire);
	if ((uint64) dir_off + dir_len > wlen || dir_len > sp.len || nblocks > dir_len)
		return false;
	out->ncells = total_cells;
	if (nblocks == 1)
	{
		out->min_block_cells = (uint16) Min(total_cells, (uint32) PG_UINT16_MAX);
		out->prunable_dim_mask = 0;
		return true;
	}
	{
		/* check-memory: allow nblocks bounded by SoA directory length */
		SiftPreaggSoaBlockMeta *metas = palloc_array(SiftPreaggSoaBlockMeta, nblocks);
		uint32		min_cells = PG_UINT32_MAX;
		uint16		pmask = 0;

		if (!sift_preagg_soa_parse_block_dir(cd, sp.ptr, dir_len, slice_kind, nblocks,
											 (uint32) (wlen - dir_off - dir_len), metas))
		{
			pfree(metas);
			return false;
		}
		for (uint32 b = 0; b < nblocks; b++)
		{
			if (metas[b].ncells < min_cells)
				min_cells = metas[b].ncells;
			if (b > 0)
			{
				for (int d = 0; d < cd->ndims; d++)
				{
					const uint16 bit = (uint16) (1u << d);

					if ((pmask & bit) != 0)
						continue;
					if (metas[b].min_key[d] != metas[0].min_key[d] ||
						metas[b].max_key[d] != metas[0].max_key[d] ||
						((metas[b].has_null_mask ^ metas[0].has_null_mask) & bit) != 0 ||
						((metas[b].all_null_mask ^ metas[0].all_null_mask) & bit) != 0)
						pmask |= bit;
				}
			}
		}
		pfree(metas);
		out->min_block_cells = (uint16) Min(min_cells, (uint32) PG_UINT16_MAX);
		out->prunable_dim_mask = pmask;
	}
	return true;
}

bool
sift_preagg_gran_cell_count(const SiftPreaggCubeDesc *cd, SiftPreaggWireLayout layout,
							const uint8 *raw, uint64 pag_len, const uint32 *span,
							SiftPreaggGranCount *out)
{
	uint64		from,
				to,
				wlen;

	*out = (SiftPreaggGranCount) {0};
	if (!sift_pag_layout_gran_wire_ok(cd, layout, span, 0, pag_len))
		return false;
	if (!sift_pag_layout_is_byte_dir(layout))
	{
		const uint32 ncells = span[1] - span[0];

		out->ncells = ncells;
		out->min_block_cells = (uint16) Min(ncells, (uint32) PG_UINT16_MAX);
		return true;
	}
	sift_pag_layout_gran_wire_range(cd, layout, span, 0, &from, &to);
	wlen = to - from;
	if (wlen == 0)
		return true;
	if (layout == SIFT_PAG_WIRE_SOA)
		return inspect_soa_gran(cd, raw + from, wlen, out);
	{
		SiftSpan	sp = sift_span_make(raw + from, (size_t) wlen);
		uint32		ncells = 0;

		if (!sift_span_try_read_varint32(&sp, &ncells))
			return false;
		out->ncells = ncells;
		out->min_block_cells = (uint16) Min(ncells, (uint32) PG_UINT16_MAX);
		return true;
	}
}

void *
sift_preagg_cell_counts_serialize(const void *pag_sec, uint64 pag_len, uint64 *len_out)
{
	const uint8 *raw = (const uint8 *) pag_sec;
	SiftPreaggSecHdr hdr;
	SiftPreaggWireLayout layout;
	uint32		cd_size;
	uint64		nentries,
				total_bytes;
	SiftPreaggCellCounts *cc;

	*len_out = 0;
	if (pag_sec == NULL || pag_len < sizeof(SiftPreaggSecHdr))
		return NULL;
	memcpy(&hdr, raw, sizeof(hdr));
	layout = sift_preagg_wire_layout_buf(raw, pag_len);
	if (layout == SIFT_PAG_WIRE_INVALID || hdr.ngranules == 0)
		return NULL;
	nentries = (uint64) hdr.ncubes * (uint64) hdr.ngranules;
	if (nentries > (MaxAllocSize - sizeof(SiftPreaggCellCountsHdr)) / sizeof(SiftPreaggGranCount))
		return NULL;
	total_bytes = sizeof(SiftPreaggCellCountsHdr) + nentries * sizeof(SiftPreaggGranCount);
	cd_size = sift_preagg_layout_cube_desc_size(layout);
	if (hdr.cubes_off > pag_len || (uint64) hdr.ncubes * cd_size > pag_len - hdr.cubes_off)
		return NULL;
	/* check-memory: allow bounded by ncubes * ngranules of preagg section being written */
	cc = palloc0(total_bytes);
	cc->hdr = (SiftPreaggCellCountsHdr) {
		.magic = SIFT_PAG_CELL_COUNTS_MAGIC,
		.version = SIFT_PAG_CELL_COUNTS_VERSION,
		.ncubes = hdr.ncubes,
		.ngranules = hdr.ngranules,
		.flags = 0
	};
	for (uint16 k = 0; k < hdr.ncubes; k++)
	{
		SiftPreaggCubeDesc cd;
		uint64		dir_bytes = ((uint64) hdr.ngranules + 1) * sizeof(uint32);
		uint32	   *dir;

		sift_preagg_layout_cube_desc_unpack(layout, raw + hdr.cubes_off + (uint64) k * cd_size, &cd);
		if ((uint64) cd.gran_dir_off > pag_len || dir_bytes > pag_len - cd.gran_dir_off)
		{
			pfree(cc);
			return NULL;
		}
		/* check-memory: allow granule directory copy bounded by pag_len */
		dir = palloc(dir_bytes);
		memcpy(dir, raw + cd.gran_dir_off, dir_bytes);
		for (uint32 g = 0; g < hdr.ngranules; g++)
		{
			if (!sift_preagg_gran_cell_count(&cd, layout, raw, pag_len, dir + g,
											 &cc->entries[(uint64) k * hdr.ngranules + g]))
			{
				pfree(dir);
				pfree(cc);
				return NULL;
			}
		}
		pfree(dir);
	}
	*len_out = total_bytes;
	return cc;
}

void
sift_preagg_cell_counts_build_sec(uint16 hdr_ver, SiftSecInput *secs, int *nsec)
{
	int			pag_idx = -1;
	uint64		cc_len = 0;
	void	   *cc_data;

	if (hdr_ver < SIFT_PARTHDR_VERSION_2_4 || !f24_cell_counts_write_allowed())
		return;
	for (int i = 0; i < *nsec; i++)
	{
		if (secs[i].tag == SEC_PREAGG_CELL_COUNTS)
			return;
		if (secs[i].tag == SEC_PREAGG && secs[i].data != NULL && secs[i].len > 0 &&
			secs[i].fill == NULL && (secs[i].flags & SIFT_SEC_FLAG_COMPRESSED) == 0)
			pag_idx = i;
	}
	if (pag_idx < 0)
		return;
	cc_data = sift_preagg_cell_counts_serialize(secs[pag_idx].data, secs[pag_idx].len, &cc_len);
	if (cc_data == NULL || cc_len == 0)
		return;
	secs[(*nsec)++] = (SiftSecInput) {
		.tag = SEC_PREAGG_CELL_COUNTS,
		.flags = 0,
		.data = cc_data,
		.len = cc_len,
		.inline_in_header = false
	};
}

SiftPreaggCellCounts *
sift_preagg_cell_counts_read(Relation rel, const SiftPart *part)
{
	uint64		len = 0;
	char	   *raw;

	if (part == NULL || sift_part_section(part, SEC_PREAGG_CELL_COUNTS) == NULL)
		return NULL;
	raw = sift_part_read_section(rel, part, SEC_PREAGG_CELL_COUNTS, &len);
	if (!sift_preagg_cell_counts_validate(raw, len, NULL, 0))
	{
		if (raw != NULL)
			pfree(raw);
		return NULL;
	}
	return (SiftPreaggCellCounts *) raw;
}

bool
sift_preagg_cell_counts_validate(const void *data, uint64 len,
								 const void *pag_sec, uint64 pag_len)
{
	SiftPreaggCellCountsHdr hdr;
	uint64		expected;

	if (data == NULL || len < sizeof(SiftPreaggCellCountsHdr))
		return false;
	memcpy(&hdr, data, sizeof(hdr));
	if (hdr.magic != SIFT_PAG_CELL_COUNTS_MAGIC ||
		hdr.version != SIFT_PAG_CELL_COUNTS_VERSION ||
		hdr.ncubes < 1 || hdr.ncubes > SIFT_PREAGG_MAX_CUBES ||
		hdr.ngranules == 0)
		return false;
	expected = sizeof(SiftPreaggCellCountsHdr) +
		(uint64) hdr.ncubes * (uint64) hdr.ngranules * sizeof(SiftPreaggGranCount);
	if (len != expected)
		return false;
	if (pag_sec != NULL && pag_len >= sizeof(SiftPreaggSecHdr))
	{
		SiftPreaggSecHdr phdr;

		memcpy(&phdr, pag_sec, sizeof(phdr));
		if (phdr.magic != SIFT_PREAGG_MAGIC ||
			phdr.ncubes != hdr.ncubes || phdr.ngranules != hdr.ngranules)
			return false;
	}
	return true;
}
