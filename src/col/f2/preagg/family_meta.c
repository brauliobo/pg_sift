/*
 * col/f2/preagg/family_meta.c - Format 2.4 persisted per-cube semantic & cost metadata
 * (SEC_PREAGG_FAMILY_META) and unified cost-based cube routing.
 */
#include "postgres.h"

#include "nodes/nodes.h"
#include "utils/palloc.h"

#include "col/f2/meta.h"
#include "col/f2/part/format.h"
#include "col/f2/preagg/am.h"
#include "col/f2/preagg/build_read.h"
#include "col/f2/preagg/cell_counts.h"
#include "col/f2/preagg/cond_stream.h"
#include "col/f2/preagg/family_meta.h"
#include "col/f2/preagg/v2_compat.h"
#include "core/f2/meta.h"
#include "core/hash.h"
#include "core/sift.h"

uint64
sift_preagg_family_predicate_hash(const List *predicate)
{
	char	   *str;
	uint64		h;

	if (predicate == NIL)
		return 0;
	str = nodeToString(predicate);
	h = sift_fmix64((uint64) strlen(str) + 1);
	for (const char *p = str; *p != '\0'; p++)
		h = sift_fold64(h, (uint8) *p);
	pfree(str);
	return sift_fmix64(h) | UINT64_C(1);
}

uint16
sift_preagg_cube_cal_transforms(const SiftPreaggCubeDesc *cd)
{
	uint16		mask = 0;

	for (int d = 0; d < cd->ndims; d++)
	{
		const SiftPreaggDimKind kind = cd->dim_kind[d];

		if (kind == SIFT_PDIM_MONTH)
		{
			mask |= SIFT_CFAM_CAL_MONTH | SIFT_CFAM_CAL_DATE_SRC;
			continue;
		}
		switch (sift_preagg_trunc_stride(kind))
		{
			case SIFT_DATEBIN_DAY:
				mask |= SIFT_CFAM_CAL_DAY;
				break;
			case SIFT_DATEBIN_WEEK:
				mask |= SIFT_CFAM_CAL_WEEK;
				break;
			case SIFT_DATEBIN_MONTH:
				mask |= SIFT_CFAM_CAL_MONTH;
				break;
			case SIFT_DATEBIN_QUARTER:
				mask |= SIFT_CFAM_CAL_QUARTER;
				break;
			case SIFT_DATEBIN_YEAR:
				mask |= SIFT_CFAM_CAL_YEAR;
				break;
			case SIFT_DATEBIN_MINUTE:
				mask |= SIFT_CFAM_CAL_MINUTE;
				break;
			case SIFT_DATEBIN_HOUR:
				mask |= SIFT_CFAM_CAL_HOUR;
				break;
			default:
				continue;
		}
		mask |= sift_preagg_trunc_is_date(kind) ? SIFT_CFAM_CAL_DATE_SRC : SIFT_CFAM_CAL_TS_SRC;
	}
	return mask;
}

uint64
sift_preagg_cube_dims_hash(const SiftPreaggCubeDesc *cd)
{
	uint64		h = sift_fmix64((uint64) cd->ndims + 0x9E3779B97F4A7C15ULL);

	/* Order-independent XOR/sum mix of canonical (leaf, kind) pairs */
	for (int d = 0; d < cd->ndims; d++)
	{
		const uint64 pair = ((uint64) cd->dim_leaf[d] << 8) | (uint64) cd->dim_kind[d];

		h ^= sift_fmix64(pair + 1);
	}
	return sift_fmix64(h);
}

uint32
sift_preagg_cube_state_caps(const SiftPreaggCubeDesc *cd, uint32 pag_flags, uint16 ncond_streams)
{
	uint32		caps = SIFT_CFAM_CAP_ROW_COUNT;

	if (cd->nmeasures > 0)
		caps |= SIFT_CFAM_CAP_MEASURES | SIFT_CFAM_CAP_EXTREMA;
	if (cd->ndistinct > 0)
		caps |= SIFT_CFAM_CAP_DISTINCT;
	if (cd->nsketches > 0)
		caps |= SIFT_CFAM_CAP_SKETCHES;
	if (cd->flags & SIFT_PCUBE_ELEMENTS)
		caps |= SIFT_CFAM_CAP_ELEMENTS;
	if (cd->flags & SIFT_PCUBE_LIST)
		caps |= SIFT_CFAM_CAP_LIST;
	if (cd->flags & SIFT_PCUBE_PER_FACT)
		caps |= SIFT_CFAM_CAP_PER_FACT;
	if (ncond_streams > 0)
		caps |= SIFT_CFAM_CAP_COND_STREAMS;
	if (pag_flags & SIFT_PAG_HAS_PACKED_DIST)
		caps |= SIFT_CFAM_CAP_PACKED_DIST;
	return caps;
}

static uint16
cube_dict_domains(const SiftPreaggCubeDesc *cd, uint16 base_domains)
{
	uint16		dom = 0;

	for (int d = 0; d < cd->ndims; d++)
	{
		if (cd->dim_kind[d] == SIFT_PDIM_DICT32)
			dom |= (base_domains & (SIFT_CFAM_DICT_BASE_REF | SIFT_CFAM_DICT_OWN));
		else if (cd->dim_kind[d] == SIFT_PDIM_IMAGE32)
			dom |= SIFT_CFAM_DICT_IMAGE32 | SIFT_CFAM_DICT_OWN;
	}
	return dom;
}

void *
sift_preagg_family_meta_serialize(const void *pag_sec, uint64 pag_len,
								  uint8 grain, uint16 dict_domains,
								  uint64 predicate_hash, uint16 ncond_preds,
								  const uint64 *cube_elems, uint64 member_rows,
								  uint64 *len_out)
{
	const char *raw = (const char *) pag_sec;
	SiftPreaggSecHdr hdr;
	uint16		ncubes;
	uint64		total_bytes;
	SiftPreaggFamilyMetaHdr mhdr;
	SiftPreaggCubeMeta *cubes;
	uint64		dist_bytes;
	uint64		total_dist_cubes = 0;
	char	   *buf;

	*len_out = 0;
	if (pag_sec == NULL || pag_len < sizeof(SiftPreaggSecHdr))
		return NULL;
	memcpy(&hdr, raw, sizeof(hdr));
	if (hdr.magic != SIFT_PREAGG_MAGIC || !sift_preagg_version_ok(hdr.version) ||
		hdr.ncubes < 1 || hdr.ncubes > SIFT_PREAGG_MAX_CUBES)
		return NULL;
	ncubes = hdr.ncubes;
	dist_bytes = hdr.dist_off > 0 && hdr.dist_off < pag_len ? pag_len - hdr.dist_off : 0;

	total_bytes = sizeof(SiftPreaggFamilyMetaHdr) + (uint64) ncubes * sizeof(SiftPreaggCubeMeta);
	buf = palloc0(total_bytes);
	cubes = (SiftPreaggCubeMeta *) (buf + sizeof(SiftPreaggFamilyMetaHdr));

	SiftPreaggWireLayout layout = sift_preagg_wire_layout_buf(raw, pag_len);
	const uint32 cd_size = sift_preagg_layout_cube_desc_size(layout);

	for (uint16 k = 0; k < ncubes; k++)
	{
		SiftPreaggCubeDesc cd;
		const uint64 cd_off = hdr.cubes_off + (uint64) k * cd_size;

		if (cd_off + cd_size > pag_len)
		{
			pfree(buf);
			return NULL;
		}
		sift_preagg_layout_cube_desc_unpack(layout, raw + cd_off, &cd);
		if (cd.ndistinct > 0 || cd.nsketches > 0)
			total_dist_cubes++;
	}

	for (uint16 k = 0; k < ncubes; k++)
	{
		SiftPreaggCubeDesc cd;
		const uint64 cd_off = hdr.cubes_off + (uint64) k * cd_size;
		uint64		cell_count = 0;
		uint64		cells_bytes = 0;
		uint64		stream_bytes;
		uint64		dist_share = 0;

		sift_preagg_layout_cube_desc_unpack(layout, raw + cd_off, &cd);
		if ((uint64) cd.gran_dir_off + ((uint64) hdr.ngranules + 1) * sizeof(uint32) <= pag_len)
		{
			uint32		last_val = 0;

			memcpy(&last_val, raw + cd.gran_dir_off + (uint64) hdr.ngranules * sizeof(uint32), sizeof(uint32));
			if (sift_pag_layout_is_byte_dir(layout))
			{
				cells_bytes = last_val;
				for (uint32 g = 0; g < hdr.ngranules; g++)
				{
					uint32		span[2];
					SiftPreaggGranCount gc;

					memcpy(span, raw + cd.gran_dir_off + (uint64) g * sizeof(uint32), sizeof(span));
					if (sift_preagg_gran_cell_count(&cd, layout, (const uint8 *) raw, pag_len, span, &gc))
						cell_count += gc.ncells;
				}
			}
			else
			{
				cell_count = last_val;
				cells_bytes = cell_count * (uint64) sift_pag_layout_wire_cell_size(&cd, layout);
			}
		}
		if ((cd.ndistinct > 0 || cd.nsketches > 0) && total_dist_cubes > 0)
			dist_share = dist_bytes / total_dist_cubes;
		stream_bytes = MAXALIGN(((uint64) hdr.ngranules + 1) * sizeof(uint32)) +
			(uint64) cd.nsketches * sizeof(SiftPreaggSketchSpec) +
			cells_bytes + dist_share;

		cubes[k] = (SiftPreaggCubeMeta) {
			.cube_idx = (uint8) k,
			.ndims = cd.ndims,
			.nmeasures = cd.nmeasures,
			.ndistinct = cd.ndistinct,
			.nsketches = cd.nsketches,
			.cube_flags = cd.flags,
			.cal_transforms = sift_preagg_cube_cal_transforms(&cd),
			.dict_domains = cube_dict_domains(&cd, dict_domains),
			.ncond_streams = ncond_preds,
			.state_caps = sift_preagg_cube_state_caps(&cd, hdr.flags, ncond_preds),
			.dims_hash = sift_preagg_cube_dims_hash(&cd),
			.predicate_hash = predicate_hash,
			.cell_count = cell_count,
			.stream_bytes = stream_bytes,
			.block_count = (uint32) ((stream_bytes + BLCKSZ - 1) / BLCKSZ),
			.avg_cells_per_gran = hdr.ngranules > 0 ? (uint32) ((cell_count + hdr.ngranules - 1) / hdr.ngranules) : 0,
			.elem_count = cube_elems != NULL ? cube_elems[k] : 0,
			.member_row_count = (cube_elems != NULL && cube_elems[k] > 0) ? member_rows : 0
		};
	}

	mhdr = (SiftPreaggFamilyMetaHdr) {
		.magic = SIFT_PAG_FAMILY_META_MAGIC,
		.version = SIFT_PAG_FAMILY_META_VERSION,
		.ncubes = ncubes,
		.grain = grain,
		.ncond_preds = ncond_preds,
		.flags = hdr.flags,
		.predicate_hash = predicate_hash,
		.total_stream_bytes = pag_len
	};
	memcpy(buf, &mhdr, sizeof(mhdr));
	*len_out = total_bytes;
	return buf;
}

bool
sift_preagg_family_meta_decode(const void *raw, uint64 len, SiftPreaggFamilyMeta *out)
{
	SiftPreaggFamilyMetaHdr hdr;
	Size		cube_size;

	memset(out, 0, sizeof(*out));
	if (raw == NULL || len < sizeof(SiftPreaggFamilyMetaHdr))
		return false;
	memcpy(&hdr, raw, sizeof(hdr));
	if (hdr.magic != SIFT_PAG_FAMILY_META_MAGIC ||
		hdr.ncubes < 1 || hdr.ncubes > SIFT_PREAGG_MAX_CUBES)
		return false;
	if (hdr.version == SIFT_PAG_FAMILY_META_VERSION)
		cube_size = sizeof(SiftPreaggCubeMeta);
	else if (hdr.version == SIFT_PAG_FAMILY_META_VERSION_1)
		cube_size = SIFT_PAG_CUBE_META_VER1_SIZE;
	else
		return false;
	if (len < sizeof(SiftPreaggFamilyMetaHdr) + (uint64) hdr.ncubes * cube_size)
		return false;
	out->hdr = hdr;
	if (cube_size == sizeof(SiftPreaggCubeMeta))
		memcpy(out->cube, (const char *) raw + sizeof(SiftPreaggFamilyMetaHdr),
			   (Size) hdr.ncubes * sizeof(SiftPreaggCubeMeta));
	else
	{
		for (uint16 k = 0; k < hdr.ncubes; k++)
			memcpy(&out->cube[k],
				   (const char *) raw + sizeof(SiftPreaggFamilyMetaHdr) + (Size) k * cube_size,
				   cube_size);
	}
	return true;
}

bool
sift_preagg_family_meta_read(Relation rel, const SiftPart *part, SiftPreaggFamilyMeta *out)
{
	uint64		len = 0;
	char	   *raw;
	bool		ok;

	memset(out, 0, sizeof(*out));
	if (part == NULL || sift_part_section(part, SEC_PREAGG_FAMILY_META) == NULL)
		return false;
	raw = sift_part_read_section(rel, part, SEC_PREAGG_FAMILY_META, &len);
	if (raw == NULL)
		return false;
	ok = sift_preagg_family_meta_decode(raw, len, out);
	pfree(raw);
	return ok;
}

void
sift_preagg_family_meta_synth(const SiftPreaggPart *pp, uint8 grain, uint16 dict_domains,
							  uint64 predicate_hash, SiftPreaggFamilyMeta *out)
{
	const uint16 ncubes = pp != NULL ? pp->hdr.ncubes : 0;

	memset(out, 0, sizeof(*out));
	if (pp == NULL || ncubes < 1)
		return;
	out->hdr = (SiftPreaggFamilyMetaHdr) {
		.magic = SIFT_PAG_FAMILY_META_MAGIC,
		.version = SIFT_PAG_FAMILY_META_VERSION,
		.ncubes = ncubes,
		.grain = grain,
		.flags = pp->hdr.flags,
		.predicate_hash = predicate_hash,
		.total_stream_bytes = pp->sec_len
	};
	for (uint16 k = 0; k < ncubes; k++)
	{
		const SiftPreaggCubeDesc *cd = &pp->cube[k];
		const uint64 next_off = (k + 1 < ncubes) ? (uint64) pp->cube[k + 1].gran_dir_off :
			(pp->hdr.dist_off > 0 ? pp->hdr.dist_off : pp->sec_len);
		const uint64 stream_bytes = next_off > cd->gran_dir_off ? next_off - cd->gran_dir_off : 0;
		const uint64 cells_bytes = next_off > cd->cells_off ? next_off - cd->cells_off : 0;
		const uint32 wsize = sift_pag_wire_cell_size(cd, pp->hdr.version);
		const uint64 cells = wsize > 0 ? cells_bytes / wsize : 0;

		out->cube[k] = (SiftPreaggCubeMeta) {
			.cube_idx = (uint8) k,
			.ndims = cd->ndims,
			.nmeasures = cd->nmeasures,
			.ndistinct = cd->ndistinct,
			.nsketches = cd->nsketches,
			.cube_flags = cd->flags,
			.cal_transforms = sift_preagg_cube_cal_transforms(cd),
			.dict_domains = cube_dict_domains(cd, dict_domains),
			.state_caps = sift_preagg_cube_state_caps(cd, pp->hdr.flags, 0),
			.dims_hash = sift_preagg_cube_dims_hash(cd),
			.predicate_hash = predicate_hash,
			.cell_count = cells,
			.stream_bytes = stream_bytes,
			.block_count = (uint32) ((stream_bytes + BLCKSZ - 1) / BLCKSZ),
			.avg_cells_per_gran = pp->hdr.ngranules > 0 ? (uint32) ((cells + pp->hdr.ngranules - 1) / pp->hdr.ngranules) : 0
		};
	}
}

void
sift_preagg_family_meta_accum(SiftPreaggFamilyMeta *dst, const SiftPreaggFamilyMeta *src)
{
	if (src == NULL || src->hdr.ncubes == 0)
		return;
	if (dst->hdr.ncubes == 0)
	{
		*dst = *src;
		return;
	}
	if (dst->hdr.ncubes != src->hdr.ncubes)
		return;
	dst->hdr.total_stream_bytes += src->hdr.total_stream_bytes;
	for (uint16 k = 0; k < dst->hdr.ncubes; k++)
	{
		dst->cube[k].cell_count += src->cube[k].cell_count;
		dst->cube[k].stream_bytes += src->cube[k].stream_bytes;
		dst->cube[k].block_count += src->cube[k].block_count;
		dst->cube[k].elem_count += src->cube[k].elem_count;
		dst->cube[k].member_row_count += src->cube[k].member_row_count;
		dst->cube[k].cal_transforms |= src->cube[k].cal_transforms;
		dst->cube[k].dict_domains |= src->cube[k].dict_domains;
		dst->cube[k].state_caps |= src->cube[k].state_caps;
		if (src->cube[k].ncond_streams > dst->cube[k].ncond_streams)
			dst->cube[k].ncond_streams = src->cube[k].ncond_streams;
	}
}

void
sift_preagg_family_meta_scale(SiftPreaggFamilyMeta *fm, double factor)
{
	fm->hdr.total_stream_bytes = (uint64) ((double) fm->hdr.total_stream_bytes * factor);
	for (uint16 k = 0; k < fm->hdr.ncubes; k++)
	{
		fm->cube[k].cell_count = (uint64) ((double) fm->cube[k].cell_count * factor);
		fm->cube[k].stream_bytes = (uint64) ((double) fm->cube[k].stream_bytes * factor);
		fm->cube[k].block_count = (uint32) ((double) fm->cube[k].block_count * factor);
		fm->cube[k].elem_count = (uint64) ((double) fm->cube[k].elem_count * factor);
		fm->cube[k].member_row_count = (uint64) ((double) fm->cube[k].member_row_count * factor);
	}
}

void
sift_preagg_family_meta_ensure_compat(Relation index)
{
	const SiftColMetaPageData meta = sift_col_meta_read(index);

	if (meta.common.format_minor < SIFT_F2_FMT_2_4 ||
		(meta.common.compat_flags & SIFT_F24_CUBE_FAMILY_META) == 0)
		sift_col_meta_upgrade_minor(index, SIFT_F2_FMT_2_4, SIFT_F24_CUBE_FAMILY_META);
}

double
sift_preagg_cube_route_cost(const SiftPreaggCubeMeta *cm, const SiftPreaggRouteInput *in)
{
	const double sel = in->granule_grain ? Max(Min(in->selectivity, 1.0), 0.0) : 1.0;
	const double projected_compressed_bytes =
		((double) cm->stream_bytes * sel) / (double) sizeof(SiftPreaggGroupHdr);
	const double candidate_cells = (double) cm->cell_count * sel;
	const double output_groups = in->groups > 0.0 ? Min(in->groups, Max(candidate_cells, 1.0)) : 0.0;
	const double uncovered_source_work = in->uncovered_rows + (double) in->uncovered_preds * 1000.0;
	const double membership_lookup_work =
		(in->has_scope ? candidate_cells * 0.5 : 0.0) +
		(in->has_lookup ? candidate_cells : 0.0);

	return projected_compressed_bytes + candidate_cells + output_groups +
		uncovered_source_work + membership_lookup_work +
		(double) cm->ndims * 0.01;
}

void
sift_preagg_f24_append_sections(Relation index, const SiftPreaggIndexSpec *spec,
								const SiftPreaggPartInput *input,
								const SiftDictEnc *const *dicts,
								const SiftGranuleDesc *dir,
								const SiftSecInput *pag_sec,
								uint32 link_flags, uint32 first_gran, uint32 ng,
								const uint64 *cube_elems, uint64 member_rows,
								SiftSecInput *sections, int *nsections, int max_sections)
{
	uint64		fm_len = 0;
	void	   *fm_data;
	uint16		dict_domains = 0;
	uint64		pred_hash;

	if (pag_sec == NULL || pag_sec->data == NULL || pag_sec->tag != SEC_PREAGG)
		return;
	if (sift_format_write_ceiling < SIFT_F2_FMT_2_4)
		return;
	if (sift_format_version < SIFT_F2_FMT_2_4 && spec->plan.ncubes <= 1 && spec->ncond_streams == 0)
		return;
	if (link_flags & SIFT_DERIVED_BASE_DICT_REF)
		dict_domains |= SIFT_CFAM_DICT_BASE_REF;
	else if (spec->dict_leaves != NULL)
		dict_domains |= SIFT_CFAM_DICT_OWN;
	if (spec->image_leaves != NULL)
		dict_domains |= SIFT_CFAM_DICT_IMAGE32;
	pred_hash = sift_preagg_family_predicate_hash(spec->predicate);
	fm_data = sift_preagg_family_meta_serialize(pag_sec->data, pag_sec->len,
												(uint8) spec->granularity, dict_domains,
												pred_hash, (uint16) spec->ncond_streams,
												cube_elems, member_rows,
												&fm_len);
	if (fm_data != NULL && *nsections < max_sections)
	{
		sift_preagg_family_meta_ensure_compat(index);
		sections[(*nsections)++] = (SiftSecInput) {
			.tag = SEC_PREAGG_FAMILY_META, .data = fm_data, .len = fm_len
		};
	}
	if (spec->ncond_streams > 0 && input != NULL && dir != NULL && *nsections < max_sections)
	{
		uint64		cs_len = 0;
		void	   *cs_data = sift_preagg_cond_build_from_sec(spec, input, dicts, dir,
															  pag_sec->data, pag_sec->len,
															  first_gran, ng,
															  spec->granularity == SIFT_PREAGG_GRANULE,
															  &cs_len);

		if (cs_data != NULL)
		{
			sift_preagg_family_meta_ensure_compat(index);
			sections[(*nsections)++] = (SiftSecInput) {
				.tag = SEC_PREAGG_COND_STREAMS, .data = cs_data, .len = cs_len
			};
		}
	}
}
