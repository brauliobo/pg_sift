/*
 * col/f2/preagg/cost_synopsis.c - Format 2.4 optional compact per-index planner
 * family cost synopsis on Block 0 (SIFT_F24_PLANNER_COST_SYNOPSIS, bit 53).
 */
#include "postgres.h"

#include "utils/memutils.h"

#include "col/api/rel.h"
#include "col/f2/agg/preagg_lattice.h"
#include "col/f2/derived/ledger_dir.h"
#include "col/f2/lookup/sec.h"
#include "col/f2/preagg/cost_synopsis.h"
#include "col/f2/preagg/merge.h"
#include "col/f2/preagg/v2_soa.h"
#include "core/catalog.h"
#include "core/page_io.h"

#define SYNOPSIS_CRC_FROM offsetof(SiftPreaggCostSynopsisHdr, derived_link_gen)
#define SYNOPSIS_SAMPLE_PARTS 4

/* The summary of a derived part for costing: whole, or behind a derived list's prefix without its lookup state. */
const SiftPreaggPart *
sift_preagg_summary_open(Relation rel, const SiftPart *part)
{
	const SiftSecDirEntry *sec = sift_part_section(part, SEC_DERIVED_LIST);
	SiftDerivedListHdr hdr;

	if (sec == NULL)
		return sift_preagg_part_open(rel, part);
	if (sift_part_section_length(rel, part, sec) < sizeof(hdr))
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "The derived list header is truncated.");
	sift_part_read_section_bytes(rel, part, sec, 0, sizeof(hdr), &hdr);
	return sift_preagg_part_open_embedded(rel, part, SEC_DERIVED_LIST, hdr.preagg_off, hdr.preagg_len, hdr.n_out);
}

SiftPreaggSoaSample
sift_preagg_sample_soa_cube(Relation index, const SiftPreaggPart *pp, int k, double fallback)
{
	const SiftPreaggCubeDesc *cd = &pp->cube[k];
	const SiftSecDirEntry *sec = sift_part_section(pp->part, pp->sec_tag);
	const uint32 ng = pp->hdr.ngranules;
	const uint32 nsample = Min(ng, 4u);
	SiftPreaggSoaSample out = {.cells = fallback};
	uint64		total_cells = 0,
				blocks = 0,
				lead_keys = 0;
	uint32		sampled = 0;
	bool		lead_ok = true;

	if (sec == NULL || pp->wire_layout != SIFT_PAG_WIRE_SOA || ng == 0)
		return out;
	for (uint32 i = 0; i < nsample; i++)
	{
		const uint32 g = nsample == 1 ? 0 : (uint32) (((uint64) i * (ng - 1)) / (nsample - 1));
		uint32		span[2] = {0, 0};
		uint64		wlen;
		uint8	   *wire;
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
		wire = palloc(wlen);
		sift_part_read_section_bytes(index, pp->part, sec, pp->sec_base + cd->cells_off + (uint64) span[0], wlen, wire);
		if (sift_preagg_soa_gran_inspect(cd, wire, wlen, NULL, &nc, NULL, NULL))
		{
			total_cells += nc;
			sampled++;
			lead_ok = lead_ok && sift_preagg_soa_gran_lead_keys(cd, wire, wlen, &blocks, &lead_keys);
		}
		pfree(wire);
	}
	if (sampled > 0)
		out.cells = ((double) total_cells / (double) sampled) * (double) ng;
	if (lead_ok && blocks <= PG_UINT32_MAX && lead_keys <= PG_UINT32_MAX)
	{
		out.blocks = (uint32) blocks;
		out.lead_keys = (uint32) lead_keys;
	}
	return out;
}

static bool
collect_sample_records(Relation index, const SiftDerivedLedger *ledger,
					   BlockNumber root_blk, uint64 root_gen, uint64 dir_flags,
					   SiftDerivedRecord *samples,
					   int *nsamples_out, uint32 *total_parts_out, bool *is_global_out)
{
	SiftDerivedRecord item = {0};
	int			nsamples = 0;
	uint32		total_parts = 0;
	const bool	have_records = ledger->records != NULL ||
		(ledger->output != NULL ? ledger->output->records != NULL : ledger->input != NULL);

	*nsamples_out = 0;
	*total_parts_out = 0;
	*is_global_out = false;
	if (ledger->n <= 0)
		return false;

	/*
	 * When ledger->output streamed directly from its external block sort
	 * (ledger->records == NULL && ledger->output->records == NULL), sift_derived_get()
	 * cannot index into ledger->records; sample the first record from the just-written
	 * directory root instead.
	 */
	if (!have_records)
	{
		if (root_blk != InvalidBlockNumber &&
			(dir_flags & (SIFT_F25_DERIVED_EPOCH_TREE | SIFT_F23_DERIVED_DIR_V3 | SIFT_F21_PREAGG_GRANULE_DIR)) != 0)
		{
			SiftColMetaPageData tmp_meta = {0};
			SiftDerivedLedger tmp_ledger = {0};

			tmp_meta.common.compat_flags = dir_flags |
				(ledger->header.link_mode == SIFT_DERIVED_GRANULE_LINKS ? SIFT_F21_PREAGG_GRANULE_RANGES : 0);
			tmp_meta.derived_link_blk = root_blk;
			tmp_meta.nderived_links = (uint32) ledger->n;
			tmp_meta.derived_link_gen = root_gen;
			sift_derived_dir_read(index, &tmp_meta, &tmp_ledger, true, &item);
			if (item.link.derived_gen != 0 && item.part.header_blk != InvalidBlockNumber)
			{
				samples[0] = item;
				*nsamples_out = 1;
				*total_parts_out = (uint32) ledger->n;
				*is_global_out = (item.link.src_gen == SIFT_DERIVED_GLOBAL_GEN);
				return true;
			}
		}
		return false;
	}

	/* SIFT_DERIVED_GLOBAL_GEN is UINT64_MAX and sorts last in the ledger. */
	sift_derived_get(ledger, ledger->n - 1, &item);
	if (item.link.src_gen == SIFT_DERIVED_GLOBAL_GEN &&
		item.link.derived_gen != 0 && item.part.header_blk != InvalidBlockNumber)
	{
		samples[0] = item;
		*nsamples_out = 1;
		*total_parts_out = 1;
		*is_global_out = true;
		return true;
	}

	if (ledger->n <= 64)
	{
		for (int i = 0; i < ledger->n; i++)
		{
			sift_derived_get(ledger, i, &item);
			if (item.link.derived_gen == 0 || item.part.header_blk == InvalidBlockNumber)
				continue;
			total_parts++;
			if (nsamples < SYNOPSIS_SAMPLE_PARTS)
				samples[nsamples++] = item;
		}
	}
	else
	{
		/* Bounded O(1) probe across large ledgers to avoid scanning spooled records. */
		const int	n = ledger->n;
		const int	step = Max(n / SYNOPSIS_SAMPLE_PARTS, 1);

		for (int p = 0; p < SYNOPSIS_SAMPLE_PARTS; p++)
		{
			const int	idx = Min(p * step, n - 1);

			sift_derived_get(ledger, idx, &item);
			if (item.link.derived_gen != 0 && item.part.header_blk != InvalidBlockNumber)
				samples[nsamples++] = item;
		}
		total_parts = (uint32) n;
	}
	*nsamples_out = nsamples;
	*total_parts_out = total_parts;
	return nsamples > 0;
}

bool
sift_preagg_cost_synopsis_build(Relation index, const SiftDerivedLedger *ledger,
								BlockNumber root_blk, uint64 root_gen, uint64 dir_flags,
								SiftPreaggCostSynopsis *out)
{
	MemoryContext scratch;
	MemoryContext old;
	SiftDerivedRecord samples[SYNOPSIS_SAMPLE_PARTS];
	int			nsamples = 0;
	uint32		total_parts = 0;
	bool		is_global = false;
	SiftPreaggFamilyMeta fm = {0};
	uint32		fm_sampled = 0;
	bool		has_fm = false;

	memset(out, 0, sizeof(*out));
	if (index == NULL || ledger == NULL ||
		index->rd_rel->relam != sift_catalog()->preagg_am ||
		!sift_f24_cost_synopsis_write_allowed())
		return false;

	out->hdr.magic = SIFT_PREAGG_SYNOPSIS_MAGIC;
	out->hdr.version = SIFT_PREAGG_SYNOPSIS_VERSION;
	out->hdr.link_hdr = ledger->header;

	if (ledger->header.derived_state != SIFT_DERIVED_READY ||
		ledger->header.total_linked_rows == 0 || ledger->n <= 0)
		return true;

	/* Carry forward a recent large-ledger synopsis when total bytes changed by < 10%. */
	if (ledger->n > 64)
	{
		SiftPreaggCostSynopsis cur;
		bool		has_cur = false;

		(void) sift_preagg_cost_synopsis_read_meta(index, &cur, &has_cur);
		if (has_cur &&
			cur.hdr.link_hdr.base_relnumber == ledger->header.base_relnumber &&
			cur.hdr.link_hdr.spec_hash == ledger->header.spec_hash &&
			cur.hdr.link_hdr.total_derived_bytes > 0)
		{
			const uint64 prev_b = cur.hdr.link_hdr.total_derived_bytes;
			const uint64 cur_b = ledger->header.total_derived_bytes;
			const uint64 diff_b = cur_b >= prev_b ? cur_b - prev_b : prev_b - cur_b;

			if (diff_b * 10 <= prev_b)
			{
				*out = cur;
				out->hdr.link_hdr = ledger->header;
				return true;
			}
		}
	}

	scratch = AllocSetContextCreate(CurrentMemoryContext, "sift preagg cost synopsis", ALLOCSET_SMALL_SIZES);
	old = MemoryContextSwitchTo(scratch);
	if (collect_sample_records(index, ledger, root_blk, root_gen, dir_flags, samples, &nsamples, &total_parts, &is_global))
	{
		const uint32 part_id = sift_derived_part_id(index);

		for (int i = 0; i < nsamples; i++)
		{
			const SiftPart *part = sift_part_open_desc(index, &samples[i].part, part_id);
			SiftPreaggFamilyMeta pm;

			if (part == NULL)
				continue;
			if (i == 0)
			{
				const SiftPreaggPart *pp = sift_preagg_summary_open(index, part);

				if (pp != NULL && pp->hdr.ncubes > 0 && pp->hdr.ncubes <= SIFT_PREAGG_MAX_CUBES)
				{
					out->hdr.ncubes = (uint16) pp->hdr.ncubes;
					out->hdr.sample_part_bytes = samples[0].part.nbytes;
					out->hdr.flags |= SIFT_PSYN_HAS_CUBE_STATS;
					for (int k = 0; k < pp->hdr.ncubes; k++)
					{
						const SiftPreaggCubeStats st = sift_preagg_part_cube_stats(pp, k);
						const SiftPreaggSoaSample sample = sift_preagg_sample_soa_cube(index, pp, k, st.est_cells);

						out->cube[k].cube_bytes = st.bytes;
						out->cube[k].cube_cells = (uint64) Max(sample.cells + 0.5, 0.0);
						out->cube[k].soa_blocks = sample.blocks;
						out->cube[k].lead_keys = sample.lead_keys;
					}
				}
			}
			bool		got_pm = sift_preagg_family_meta_read(index, part, &pm);

			if (!got_pm && is_global)
			{
				uint64		pag_len = 0;
				void	   *pag_raw = sift_part_read_section(index, part, SEC_PREAGG, &pag_len);
				uint64		fm_len = 0;
				void	   *fm_raw = pag_raw != NULL
					? sift_preagg_family_meta_serialize(pag_raw, pag_len, (uint8) SIFT_PREAGG_GLOBAL,
														0, 0, 0, NULL, 0, &fm_len)
					: NULL;

				got_pm = fm_raw != NULL && sift_preagg_family_meta_decode(fm_raw, fm_len, &pm);
			}
			if (got_pm)
			{
				sift_preagg_family_meta_scale(&pm, sift_derived_part_share(&samples[i]));
				sift_preagg_family_meta_accum(&fm, &pm);
				has_fm = true;
				fm_sampled++;
			}
		}
		if (has_fm && !is_global && fm_sampled > 0 && total_parts > fm_sampled)
			sift_preagg_family_meta_scale(&fm, (double) total_parts / (double) fm_sampled);
		if (has_fm && fm.hdr.ncubes > 0 && fm.hdr.ncubes <= SIFT_PREAGG_MAX_CUBES)
		{
			if (out->hdr.ncubes == 0)
				out->hdr.ncubes = fm.hdr.ncubes;
			if (fm.hdr.ncubes == out->hdr.ncubes)
			{
				out->hdr.flags |= SIFT_PSYN_HAS_FAMILY_META;
				if (is_global)
					out->hdr.flags |= SIFT_PSYN_IS_GLOBAL;
				out->hdr.fm_total_stream_bytes = fm.hdr.total_stream_bytes;
				out->hdr.fm_grain = fm.hdr.grain;
				out->hdr.fm_ncond_preds = fm.hdr.ncond_preds;
				out->hdr.fm_flags = fm.hdr.flags;
				for (uint16 k = 0; k < fm.hdr.ncubes; k++)
				{
					out->cube[k].fm_cell_count = fm.cube[k].cell_count;
					out->cube[k].fm_elem_count = fm.cube[k].elem_count;
					out->cube[k].fm_member_row_count = fm.cube[k].member_row_count;
					out->cube[k].fm_stream_bytes = fm.cube[k].stream_bytes;
					out->cube[k].fm_block_count = fm.cube[k].block_count;
					out->cube[k].fm_ndims = fm.cube[k].ndims;
					out->cube[k].fm_nmeasures = fm.cube[k].nmeasures;
					out->cube[k].fm_ncond_streams = fm.cube[k].ncond_streams;
				}
			}
		}
	}
	MemoryContextSwitchTo(old);
	MemoryContextDelete(scratch);
	return true;
}

void
sift_preagg_cost_synopsis_apply(Page page, const SiftPreaggCostSynopsis *syn, bool has_syn)
{
	SiftColMetaPageData *m = SIFT_COL_META(page);
	const Size	base_end = sift_col_meta_base_size(m);
	const Size	prev_size = m->common.struct_size;

	if (has_syn && syn != NULL && sift_f24_cost_synopsis_write_allowed() &&
		syn->hdr.ncubes <= SIFT_PREAGG_MAX_CUBES)
	{
		const Size	syn_bytes = sift_preagg_cost_synopsis_bytes(syn->hdr.ncubes);

		if (base_end + syn_bytes <= SIFT_PAGE_PAYLOAD)
		{
			SiftPreaggCostSynopsis out;

			out.hdr = syn->hdr;
			if (syn->hdr.ncubes > 0)
				memcpy(out.cube, syn->cube, (Size) syn->hdr.ncubes * sizeof(out.cube[0]));
			out.hdr.derived_link_gen = m->derived_link_gen;
			out.hdr.derived_link_blk = m->derived_link_blk;
			out.hdr.nderived_links = m->nderived_links;
			out.hdr.crc32c = sift_crc32c((const char *) &out + SYNOPSIS_CRC_FROM,
										 syn_bytes - SYNOPSIS_CRC_FROM);
			memcpy(SiftPageGetData(page) + base_end, &out, syn_bytes);
			if (prev_size > base_end + syn_bytes)
				memset(SiftPageGetData(page) + base_end + syn_bytes, 0, prev_size - (base_end + syn_bytes));
			m->common.compat_flags |= SIFT_F24_PLANNER_COST_SYNOPSIS;
			if (m->common.format_minor < SIFT_F2_FMT_2_4)
				m->common.format_minor = SIFT_F2_FMT_2_4;
			sift_meta_seal(page, base_end + syn_bytes);
			return;
		}
	}
	m->common.compat_flags &= ~SIFT_F24_PLANNER_COST_SYNOPSIS;
	if (prev_size > base_end)
		memset(SiftPageGetData(page) + base_end, 0, prev_size - base_end);
	sift_meta_seal(page, base_end);
}

static Size
synopsis_cube_wire_size(uint16 version, uint16 ncubes, Size tail_len)
{
	const Size	hdr_len = sizeof(SiftPreaggCostSynopsisHdr);

	if (tail_len < hdr_len)
		return 0;
	if (ncubes == 0)
		return (tail_len == hdr_len &&
				(version == SIFT_PREAGG_SYNOPSIS_VERSION_1 ||
				 version == SIFT_PREAGG_SYNOPSIS_VERSION_2 ||
				 version == SIFT_PREAGG_SYNOPSIS_VERSION))
			? sizeof(SiftPreaggCostSynopsisCube) : 0;
	if (version == SIFT_PREAGG_SYNOPSIS_VERSION_1)
		return (tail_len == hdr_len + (Size) ncubes * SIFT_PREAGG_SYNOPSIS_CUBE_VER1_SIZE)
			? SIFT_PREAGG_SYNOPSIS_CUBE_VER1_SIZE : 0;
	if (version == SIFT_PREAGG_SYNOPSIS_VERSION_2)
	{
		/* v2 was 48 B/cube before element density fields were added, and 64 B/cube briefly after. */
		if (tail_len == hdr_len + (Size) ncubes * SIFT_PREAGG_SYNOPSIS_CUBE_VER2_SIZE)
			return SIFT_PREAGG_SYNOPSIS_CUBE_VER2_SIZE;
		if (tail_len == hdr_len + (Size) ncubes * sizeof(SiftPreaggCostSynopsisCube))
			return sizeof(SiftPreaggCostSynopsisCube);
		return 0;
	}
	if (version == SIFT_PREAGG_SYNOPSIS_VERSION)
		return (tail_len == hdr_len + (Size) ncubes * sizeof(SiftPreaggCostSynopsisCube))
			? sizeof(SiftPreaggCostSynopsisCube) : 0;
	return 0;
}

bool
sift_preagg_cost_synopsis_decode(const SiftColMetaPageData *meta, const void *tail, Size tail_len,
								 SiftPreaggCostSynopsis *out)
{
	SiftPreaggCostSynopsisHdr hdr;
	Size		cube_size;
	uint32		crc;

	memset(out, 0, sizeof(*out));
	if (meta == NULL || (meta->common.compat_flags & SIFT_F24_PLANNER_COST_SYNOPSIS) == 0 ||
		tail == NULL || tail_len < sizeof(hdr))
		return false;
	memcpy(&hdr, tail, sizeof(hdr));
	if (hdr.magic != SIFT_PREAGG_SYNOPSIS_MAGIC ||
		hdr.ncubes > SIFT_PREAGG_MAX_CUBES)
		return false;
	cube_size = synopsis_cube_wire_size(hdr.version, hdr.ncubes, tail_len);
	if (cube_size == 0 ||
		hdr.derived_link_gen != meta->derived_link_gen ||
		hdr.derived_link_blk != meta->derived_link_blk ||
		hdr.nderived_links != meta->nderived_links)
		return false;
	crc = sift_crc32c((const char *) tail + SYNOPSIS_CRC_FROM, tail_len - SYNOPSIS_CRC_FROM);
	if (crc != hdr.crc32c)
		return false;
	out->hdr = hdr;
	if (hdr.ncubes > 0)
	{
		if (cube_size == sizeof(out->cube[0]))
			memcpy(out->cube, (const char *) tail + sizeof(hdr), (Size) hdr.ncubes * sizeof(out->cube[0]));
		else
		{
			for (uint16 k = 0; k < hdr.ncubes; k++)
				memcpy(&out->cube[k], (const char *) tail + sizeof(hdr) + (Size) k * cube_size, cube_size);
		}
	}
	return true;
}

SiftColMetaPageData
sift_preagg_cost_synopsis_read_meta(Relation index, SiftPreaggCostSynopsis *syn_out, bool *has_syn_out)
{
	SiftPreaggCostSynopsis raw_syn;
	Size		tlen = 0;
	const SiftColMetaPageData meta = sift_col_meta_read_tail(index, &raw_syn, sizeof(raw_syn), &tlen);
	bool		ok = false;

	if (syn_out != NULL && tlen > 0)
		ok = sift_preagg_cost_synopsis_decode(&meta, &raw_syn, tlen, syn_out);
	if (has_syn_out != NULL)
		*has_syn_out = ok;
	return meta;
}

void
sift_preagg_cost_synopsis_to_family_meta(const SiftPreaggCostSynopsis *syn, SiftPreaggFamilyMeta *out)
{
	memset(out, 0, sizeof(*out));
	if (syn == NULL || (syn->hdr.flags & SIFT_PSYN_HAS_FAMILY_META) == 0 ||
		syn->hdr.ncubes == 0 || syn->hdr.ncubes > SIFT_PREAGG_MAX_CUBES)
		return;
	out->hdr.magic = SIFT_PAG_FAMILY_META_MAGIC;
	out->hdr.version = SIFT_PAG_FAMILY_META_VERSION;
	out->hdr.ncubes = syn->hdr.ncubes;
	out->hdr.grain = syn->hdr.fm_grain;
	out->hdr.ncond_preds = syn->hdr.fm_ncond_preds;
	out->hdr.flags = syn->hdr.fm_flags;
	out->hdr.total_stream_bytes = syn->hdr.fm_total_stream_bytes;
	for (uint16 k = 0; k < syn->hdr.ncubes; k++)
	{
		out->cube[k].cube_idx = (uint8) k;
		out->cube[k].ndims = syn->cube[k].fm_ndims;
		out->cube[k].nmeasures = syn->cube[k].fm_nmeasures;
		out->cube[k].ncond_streams = syn->cube[k].fm_ncond_streams;
		out->cube[k].cell_count = syn->cube[k].fm_cell_count;
		out->cube[k].elem_count = syn->cube[k].fm_elem_count;
		out->cube[k].member_row_count = syn->cube[k].fm_member_row_count;
		out->cube[k].stream_bytes = syn->cube[k].fm_stream_bytes;
		out->cube[k].block_count = syn->cube[k].fm_block_count;
	}
}
