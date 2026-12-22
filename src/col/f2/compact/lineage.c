/* check-memory: allow-allocs lineage buffers are bounded by compaction source count and dict remap cap */
#include "core/host.h"
#include "core/bounds.h"
#include "core/u64set.h"

#include "col/f2/compact/hybrid.h"
#include "col/f2/compact/lineage.h"
#include "col/f2/compact/transform_log.h"
#include "col/f2/derived/derived.h"
#include "col/f2/part/granule_state.h"
#include "col/f2/store/store.h"
#include "core/catalog.h"
#include "core/f2/col_delta/col_delta.h"
#include "core/page_io.h"

static void *
assemble_lineage(const SiftCompactLineageHdr *hdr, const SiftCompactLineageSrc *srcs,
				 const SiftCompactLineageGran *grans, const SiftCompactLineageDict *dicts,
				 const uint32 *codes, uint64 *len_out)
{
	sift_phase_visit(sift_resource_id(col_compact_transform_log, legacy_assemble_lineage_visits, count));
	const struct { const void *p; uint64 bytes; } parts[] = {
		{hdr, sizeof(*hdr)},
		{srcs, (uint64) hdr->nsources * sizeof(*srcs)},
		{grans, (uint64) hdr->ngranules * sizeof(*grans)},
		{dicts, (uint64) hdr->ndicts * sizeof(*dicts)},
		{codes, (uint64) hdr->ncodes * sizeof(*codes)}
	};
	SiftPartBuf buf = {0};

	for (int i = 0; i < (int) lengthof(parts); i++)
		if (parts[i].bytes > 0)
			sift_part_buf_append(&buf, parts[i].p, parts[i].bytes);
	*len_out = buf.len;
	return buf.data;
}

static void
init_lineage_src(SiftCompactLineageSrc *src, const SiftPartDesc *d, uint32 ngranules, void *fold,
				 uint64 *expected_live, bool *all_settled_ok, bool *any_dv, bool *any_fold)
{
	const bool	has_dv = d->dv_blk != InvalidBlockNumber;
	const bool	settled = has_dv && (d->flags & SIFT_PART_FLAG_DV_SETTLED) != 0;
	const uint32 ndead = settled ? (uint32) Min(d->ndead, d->nrows) : 0;

	if (has_dv && !settled)
		*all_settled_ok = false;
	src->src_gen = d->part_gen;
	src->dv_gen = settled ? d->dv_gen : 0;
	src->ndead = ndead;
	src->ngranules = ngranules;
	src->live_rows = d->nrows - ndead;
	*expected_live += src->live_rows;
	*any_dv |= ndead > 0;
	if (fold != NULL && sift_compact_fold != NULL && sift_compact_fold->folds_part(fold, d->part_gen))
	{
		src->flags |= SIFT_CLNG_SRC_FOLDED;
		*any_fold = true;
	}
}

static void
append_dict_remap(SiftPartBuf *dict_buf, SiftPartBuf *code_buf, int src_idx, int leaf,
				  const uint32 *cm, uint32 mn)
{
	SiftCompactLineageDict de = {.src_idx = (uint16) src_idx, .leaf = (uint16) leaf};

	if (cm != NULL && mn > 0 && code_buf->len + (uint64) mn * sizeof(uint32) <= SIFT_COMPACT_LINEAGE_DICT_CAP)
	{
		de.ncodes = mn;
		de.off = (uint32) (code_buf->len / sizeof(uint32));
		sift_part_buf_append(code_buf, cm, (uint64) mn * sizeof(uint32));
	}
	else
		de.flags |= SIFT_CLNG_DICT_UNMAPPED;
	sift_part_buf_append(dict_buf, &de, sizeof(de));
}

static void
finalize_lineage_hdr(SiftCompactLineageHdr *hdr, Relation rel, void *fold,
					 bool whole_ok, uint64 out_nrows, uint64 expected_live,
					 bool concat, bool all_dict_id, bool any_dv, bool any_fold,
					 const SiftPartBuf *dict_buf, const SiftPartBuf *code_buf)
{
	if (whole_ok && out_nrows == expected_live)
		hdr->flags |= SIFT_CLNG_WHOLE_PARTS;
	if (concat && (hdr->flags & SIFT_CLNG_WHOLE_PARTS))
		hdr->flags |= SIFT_CLNG_GRANULE_CONCAT;
	hdr->flags |= all_dict_id ? SIFT_CLNG_DICT_IDENTITY : SIFT_CLNG_DICT_REMAPPED;
	if (any_dv)
		hdr->flags |= SIFT_CLNG_DV_EXCISED;
	if (any_fold)
	{
		hdr->flags |= SIFT_CLNG_DELTA_FOLDED;
		hdr->folded_att_bloom = sift_transform_folded_bloom_cut(rel, fold, &hdr->folded_delta_gen);
	}
	hdr->ndicts = (uint32) (dict_buf->len / sizeof(SiftCompactLineageDict));
	hdr->ncodes = (uint32) (code_buf->len / sizeof(uint32));
}

static void *
build_lineage_core(Relation rel, const SiftPartSpec *spec,
				   const SiftPartDesc *const *at, const uint32 *src_ngranules, int n,
				   const SiftDictMerge *dm, const SiftHybridCtx *hx, void *fold,
				   bool all_settled_ok, bool concat,
				   const SiftHybridOutGran *grans, uint32 ng,
				   uint64 out_nrows, uint64 *len_out)
{
	const int	nc = spec->ncols;
	SiftCompactLineageHdr hdr = {.magic = SIFT_COMPACT_LINEAGE_MAGIC, .version = SIFT_COMPACT_LINEAGE_VERSION,
		.nsources = (uint32) n, .out_nrows = out_nrows};
	SiftCompactLineageSrc *srcs = palloc0_array(SiftCompactLineageSrc, Max(n, 1));
	SiftCompactLineageGran *gmap = NULL;
	SiftPartBuf dict_buf = {0}, code_buf = {0};
	uint64		expected_live = 0;
	bool		any_dv = false, any_fold = false, all_dict_id = true;

	*len_out = 0;
	if (n <= 0 || !sift_transform_has_preagg(rel))
		return NULL;
	for (int i = 0; i < n; i++)
	{
		const SiftPartDesc *sd = hx != NULL ? &hx->in[i].d : at[i];
		uint32		sng = hx != NULL ? hx->in[i].ngranules : src_ngranules[i];
		bool		src_dict_id = true;

		init_lineage_src(&srcs[i], sd, sng, fold,
						 &expected_live, &all_settled_ok, &any_dv, &any_fold);
		for (int c = 0; c < nc; c++)
		{
			if (hx != NULL)
			{
				if (spec->kinds[c] == SIFT_CELL_STR && !hx->dp.map_identity[i * nc + c])
				{
					src_dict_id = all_dict_id = false;
					append_dict_remap(&dict_buf, &code_buf, i, c,
									  hx->dp.code_map[i * nc + c], hx->dp.map_n[i * nc + c]);
				}
			}
			else if (dm != NULL && dm->dict[c].n > 0)
			{
				const SiftCodeMap *cm = &dm->map[i * dm->ncols + c];

				if (!sift_compact_code_map_is_identity(cm->to, cm->n))
				{
					src_dict_id = all_dict_id = false;
					append_dict_remap(&dict_buf, &code_buf, i, c, cm->to, cm->n);
				}
			}
			else if (spec->kinds[c] == SIFT_CELL_STR)
			{
				src_dict_id = all_dict_id = false;
				append_dict_remap(&dict_buf, &code_buf, i, c, NULL, 0);
			}
		}
		if (src_dict_id)
			srcs[i].flags |= SIFT_CLNG_SRC_DICT_IDENTITY;
	}
	finalize_lineage_hdr(&hdr, rel, fold, all_settled_ok, out_nrows, expected_live,
						 concat, all_dict_id, any_dv, any_fold, &dict_buf, &code_buf);
	if (grans != NULL && !(hdr.flags & SIFT_CLNG_GRANULE_CONCAT))
	{
		if (sift_compact_all_grans_mapped(grans, ng))
		{
			gmap = palloc0_array(SiftCompactLineageGran, ng);
			for (uint32 g = 0; g < ng; g++)
			{
				gmap[g].src_idx = grans[g].src_part;
				gmap[g].src_granule = grans[g].src_g;
				gmap[g].flags = SIFT_CLNG_GRAN_EXACT;
				if (!grans[g].is_pass)
				{
					if (srcs[grans[g].src_part].ndead > 0)
						gmap[g].flags |= SIFT_CLNG_GRAN_DV_EXCISED;
					if (srcs[grans[g].src_part].flags & SIFT_CLNG_SRC_FOLDED)
						gmap[g].flags |= SIFT_CLNG_GRAN_FOLDED;
				}
			}
			hdr.flags |= SIFT_CLNG_GRANULE_MAP;
			hdr.ngranules = ng;
		}
	}
	return assemble_lineage(&hdr, srcs, gmap,
							(const SiftCompactLineageDict *) dict_buf.data,
							(const uint32 *) code_buf.data, len_out);
}

void *
sift_compact_lineage_build_hybrid(const SiftHybridCtx *hx, const SiftHybridOutGran *grans,
								  uint32 ng, uint64 nrows, bool concat, const SiftCompactResult *res,
								  uint64 *len_out)
{
	sift_phase_visit(sift_resource_id(col_compact_transform_log, legacy_lineage_build_hybrid_visits, count));
	return build_lineage_core(hx->rel, hx->spec, NULL, NULL, hx->ngens,
							  NULL, hx, hx->fold,
							  res->aborted_dropped == 0 && hx->single_out, concat,
							  grans, ng, nrows, len_out);
}

void *
sift_compact_lineage_build_full(Relation rel, const SiftPartSpec *spec,
								const SiftPartDesc *const *at, const uint32 *src_ngranules, int ngens,
								const SiftDictMerge *dm, void *fold, bool whole_parts, bool concat,
								uint64 out_nrows, uint64 *len_out)
{
	sift_phase_visit(sift_resource_id(col_compact_transform_log, legacy_lineage_build_full_visits, count));
	return build_lineage_core(rel, spec, at, src_ngranules, ngens,
							  dm, NULL, fold, whole_parts, concat,
							  NULL, 0, out_nrows, len_out);
}

static void
append_source_granule_states(SiftPartBuf *entries, SiftPartBuf *cols_buf, const SiftPartDesc *d, uint32 ng, uint32 slot_base, void *fold)
{
	const bool	settled_dv = d->dv_blk != InvalidBlockNumber &&
							 (d->flags & SIFT_PART_FLAG_DV_SETTLED) != 0 && d->ndead > 0;

	sift_phase_visit(sift_resource_id(col_granule_refresh, append_source_visits, count));
	if (!sift_compact_fold->folds_part(fold, d->part_gen))
		return;
	for (uint32 g = 0; g < ng; g++)
	{
		uint64		cut = 0, h0 = 0, h1 = 0;
		SiftGranuleColDigest *cols = NULL;
		uint32		ncols = 0;
		uint32		col_off = (uint32) (cols_buf->len / sizeof(SiftGranuleColDigest));
		SiftGranuleState st;

		if (!sift_compact_fold->folded_granule_state(fold, d->part_gen, g, &cut, &h0, &h1, &cols, &ncols))
			continue;
		if (ncols > 0)
		{
			sift_part_buf_append(cols_buf, cols, (uint64) ncols * sizeof(SiftGranuleColDigest));
			pfree(cols);
		}
		st = (SiftGranuleState) {
			.slot = slot_base + g,
			.flags = SIFT_GSTATE_HAS_DELTA | SIFT_GSTATE_EXACT_DIGEST |
				(settled_dv ? (SIFT_GSTATE_HAS_DV | SIFT_GSTATE_DV_SETTLED) : 0),
			.dv_gen = settled_dv ? d->dv_gen : 0,
			.delta_cut = cut,
			.hash_lo = h0,
			.hash_hi = h1,
			.ndead = 0,
			.dv_slice = SIFT_GSTATE_NO_DV_SLICE,
			.col_off = col_off,
			.col_count = ncols
		};
		sift_part_buf_append(entries, &st, sizeof(st));
	}
}

void *
sift_compact_granule_state_build(Relation rel, const SiftPartDesc *const *at,
								 const uint32 *src_ngranules, int ngens,
								 void *fold, uint64 *len_out)
{
	SiftPartBuf entries = {0};
	SiftPartBuf cols_buf = {0};
	uint32		slot_base = 0;
	void	   *sec;

	*len_out = 0;
	sift_phase_visit(sift_resource_id(col_granule_refresh, compact_build_visits, count));
	if (ngens <= 0 || fold == NULL || sift_compact_fold == NULL ||
		sift_compact_fold->folded_granule_state == NULL || !sift_transform_has_preagg(rel))
		return NULL;
	for (int i = 0; i < ngens; i++)
	{
		append_source_granule_states(&entries, &cols_buf, at[i], src_ngranules[i], slot_base, fold);
		slot_base += src_ngranules[i];
	}
	if (entries.len == 0)
		return NULL;
	sift_granule_state_ensure_compat(rel);
	sec = sift_granule_state_serialize_cols((const SiftGranuleState *) entries.data,
											(uint32) (entries.len / sizeof(SiftGranuleState)),
											(const SiftGranuleColDigest *) cols_buf.data,
											(uint32) (cols_buf.len / sizeof(SiftGranuleColDigest)),
											SIFT_GSTATE_HDR_FOLDED, len_out);
	pfree(entries.data);
	if (cols_buf.data != NULL)
		pfree(cols_buf.data);
	return sec;
}

void *
sift_compact_granule_state_build_hybrid(const SiftHybridCtx *hx, uint64 *len_out)
{
	const SiftPartDesc **at;
	uint32	   *ng;
	void	   *sec;

	*len_out = 0;
	sift_phase_visit(sift_resource_id(col_granule_refresh, compact_build_hybrid_visits, count));
	if (hx->ngens <= 0 || hx->fold == NULL)
		return NULL;
	at = palloc_array(const SiftPartDesc *, hx->ngens);
	ng = palloc_array(uint32, hx->ngens);
	for (int i = 0; i < hx->ngens; i++)
	{
		at[i] = &hx->in[i].d;
		ng[i] = hx->in[i].ngranules;
	}
	sec = sift_compact_granule_state_build(hx->rel, at, ng, hx->ngens, hx->fold, len_out);
	pfree(at);
	pfree(ng);
	return sec;
}

static bool
lineage_gmap_is_concat(const SiftCompactLineageView *v)
{
	uint32		at = 0;

	if (!(v->hdr.flags & SIFT_CLNG_WHOLE_PARTS) ||
		!(v->hdr.flags & SIFT_CLNG_GRANULE_MAP) ||
		v->grans == NULL || v->hdr.ngranules == 0)
		return false;
	for (uint32 i = 0; i < v->hdr.nsources; i++)
	{
		const uint32 sg = v->sources[i].ngranules;

		if (sg == 0 || sg > v->hdr.ngranules - at)
			return false;
		for (uint32 k = 0; k < sg; k++, at++)
			if (!(v->grans[at].flags & SIFT_CLNG_GRAN_EXACT) ||
				v->grans[at].src_idx != i || v->grans[at].src_granule != k)
				return false;
	}
	return at == v->hdr.ngranules;
}

bool
sift_compact_lineage_read_desc(Relation rel, const SiftPartDesc *desc, uint32 part_id,
							   const SiftDerivedLedger *previous, SiftCompactLineageView *out)
{
	memset(out, 0, sizeof(*out));
	if (sift_transform_resolve_preagg_desc(rel, desc, previous, out))
	{
		if (lineage_gmap_is_concat(out))
			out->hdr.flags |= SIFT_CLNG_GRANULE_CONCAT;
		return true;
	}
	return sift_compact_lineage_read_for_ledger(rel, sift_part_open_desc(rel, desc, part_id), previous, out);
}

bool
sift_compact_lineage_read_for_ledger(Relation rel, const SiftPart *part,
									 const SiftDerivedLedger *previous, SiftCompactLineageView *out)
{
	sift_phase_visit(sift_resource_id(col_preagg_compact_merge, lineage_read_visits, count));
	uint64		len = 0;
	void	   *blob;

	memset(out, 0, sizeof(*out));
	if (sift_transform_resolve_preagg(rel, part, previous, out))
	{
		if (lineage_gmap_is_concat(out))
			out->hdr.flags |= SIFT_CLNG_GRANULE_CONCAT;
		return true;
	}
	blob = sift_part_read_section(rel, part, SEC_COMPACT_LINEAGE, &len);
	if (blob != NULL)
	{
		SiftCompactLineageHdr hdr;
		uint64		need;
		const char *p = (const char *) blob;

		if (len < sizeof(hdr))
			SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "The compaction lineage section is truncated.");
		memcpy(&hdr, p, sizeof(hdr));
		if (hdr.magic != SIFT_COMPACT_LINEAGE_MAGIC || hdr.version != SIFT_COMPACT_LINEAGE_VERSION)
			return false;
		need = sizeof(hdr) +
			(uint64) hdr.nsources * sizeof(SiftCompactLineageSrc) +
			(uint64) hdr.ngranules * sizeof(SiftCompactLineageGran) +
			(uint64) hdr.ndicts * sizeof(SiftCompactLineageDict) +
			(uint64) hdr.ncodes * sizeof(uint32);
		if (need != len || hdr.nsources == 0 || hdr.nsources > INT_MAX)
			SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "The compaction lineage section has invalid length.");
		out->hdr = hdr;
		out->backing = blob;
		p += sizeof(hdr);
		out->sources = (const SiftCompactLineageSrc *) p;
		p += (uint64) hdr.nsources * sizeof(SiftCompactLineageSrc);
		out->grans = hdr.ngranules > 0 ? (const SiftCompactLineageGran *) p : NULL;
		p += (uint64) hdr.ngranules * sizeof(SiftCompactLineageGran);
		out->dicts = hdr.ndicts > 0 ? (const SiftCompactLineageDict *) p : NULL;
		p += (uint64) hdr.ndicts * sizeof(SiftCompactLineageDict);
		out->codes = hdr.ncodes > 0 ? (const uint32 *) p : NULL;
		for (uint32 i = 0; i < hdr.ndicts; i++)
			if ((uint64) out->dicts[i].off + out->dicts[i].ncodes > hdr.ncodes)
				SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "The compaction lineage dictionary remap is out of range.");
		if (!(out->hdr.flags & (SIFT_CLNG_GRANULE_CONCAT | SIFT_CLNG_GRANULE_MAP)) &&
			(out->hdr.flags & SIFT_CLNG_WHOLE_PARTS))
		{
			uint64		glen = 0;
			const uint64 *ggens = sift_part_read_section(rel, part, SEC_GRANULE_SOURCE_GENS, &glen);

			if (ggens != NULL && glen == (uint64) out->hdr.nsources * sizeof(uint64))
			{
				const uint32 ns = out->hdr.nsources;
				uint32	   *perm = palloc_array(uint32, ns);
				bool	   *used = palloc0_array(bool, ns);
				bool		same = true, valid = true;
				uint64		total_g = 0;

				for (uint32 i = 0; i < ns && valid; i++)
				{
					uint32		match = ns;

					for (uint32 j = 0; j < ns; j++)
						if (!used[j] && out->sources[j].src_gen == ggens[i])
						{
							match = j;
							break;
						}
					if (match == ns)
						valid = false;
					else
					{
						used[match] = true;
						perm[i] = match;
						same &= match == i;
						total_g += out->sources[match].ngranules;
					}
				}
				if (valid && same)
					out->hdr.flags |= SIFT_CLNG_GRANULE_CONCAT;
				else if (valid && total_g == part->hdr.ngranules && total_g > 0)
				{
					SiftCompactLineageGran *gmap = palloc0_array(SiftCompactLineageGran, (Size) total_g);
					uint32		at = 0;

					for (uint32 i = 0; i < ns; i++)
					{
						const uint32 si = perm[i];
						const uint32 sg = out->sources[si].ngranules;

						for (uint32 k = 0; k < sg; k++)
							gmap[at++] = (SiftCompactLineageGran) {
								.src_idx = si, .src_granule = k, .flags = SIFT_CLNG_GRAN_EXACT};
					}
					out->grans = gmap;
					out->hdr.ngranules = (uint32) total_g;
					out->hdr.flags |= SIFT_CLNG_GRANULE_MAP;
				}
				pfree(perm);
				pfree(used);
			}
		}
		if (!(out->hdr.flags & SIFT_CLNG_GRANULE_CONCAT) && lineage_gmap_is_concat(out))
			out->hdr.flags |= SIFT_CLNG_GRANULE_CONCAT;
		return true;
	}
	/* Legacy fallback: SEC_JOIN_SOURCE_GENS / SEC_GRANULE_SOURCE_GENS / SEC_COMPACT_SOURCE_GENS */
	{
		const uint64 *gens = sift_part_read_section(rel, part, SEC_JOIN_SOURCE_GENS, &len);
		bool		joined = gens != NULL;
		bool		gran_concat = joined;
		int			n;
		SiftCompactLineageSrc *srcs;

		if (!joined)
		{
			gens = sift_part_read_section(rel, part, SEC_GRANULE_SOURCE_GENS, &len);
			gran_concat = gens != NULL;
		}
		if (gens == NULL)
			gens = sift_part_read_section(rel, part, SEC_COMPACT_SOURCE_GENS, &len);
		if (gens == NULL || len == 0)
			return false;
		if (len % sizeof(*gens) != 0 || len / sizeof(*gens) > INT_MAX)
			SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "The joined part has an invalid source generation section.");
		n = (int) (len / sizeof(*gens));
		srcs = palloc0_array(SiftCompactLineageSrc, n);
		for (int i = 0; i < n; i++)
		{
			srcs[i].src_gen = gens[i];
			if (joined)
				srcs[i].flags |= SIFT_CLNG_SRC_DICT_IDENTITY;
		}
		out->hdr.magic = SIFT_COMPACT_LINEAGE_MAGIC;
		out->hdr.version = SIFT_COMPACT_LINEAGE_VERSION;
		out->hdr.flags = SIFT_CLNG_WHOLE_PARTS |
			(gran_concat ? SIFT_CLNG_GRANULE_CONCAT : 0) |
			(joined ? SIFT_CLNG_DICT_IDENTITY : SIFT_CLNG_DICT_REMAPPED);
		out->hdr.nsources = (uint32) n;
		out->hdr.out_nrows = part->hdr.nrows;
		out->sources = srcs;
		out->backing = srcs;
		out->legacy_join = joined;
		return true;
	}
}

void
sift_compact_lineage_source_gens(Relation rel, const SiftPart *part, SiftU64Set *gens)
{
	sift_phase_visit(sift_resource_id(col_preagg_compact_merge, lineage_source_gens_visits, count));
	SiftCompactLineageView view;

	if (sift_transform_source_gens(rel, part, gens))
		return;
	if (!sift_compact_lineage_read_for_ledger(rel, part, NULL, &view))
		return;
	for (uint32 i = 0; i < view.hdr.nsources; i++)
		(void) sift_u64set_add(gens, view.sources[i].src_gen);
}

const uint32 *
sift_compact_lineage_dict_map(const SiftCompactLineageView *v, uint32 src_idx, uint16 leaf,
							  bool *unmapped, uint32 *ncodes)
{
	sift_phase_visit(sift_resource_id(col_preagg_compact_merge, lineage_dict_map_visits, count));
	*unmapped = false;
	*ncodes = 0;
	if (v->hdr.flags & SIFT_CLNG_DICT_IDENTITY)
		return NULL;
	if (src_idx < v->hdr.nsources && (v->sources[src_idx].flags & SIFT_CLNG_SRC_DICT_IDENTITY))
		return NULL;
	for (uint32 i = 0; i < v->hdr.ndicts; i++)
	{
		const SiftCompactLineageDict *d = &v->dicts[i];

		if (d->src_idx == src_idx && d->leaf == leaf)
		{
			if (d->flags & SIFT_CLNG_DICT_UNMAPPED)
			{
				*unmapped = true;
				return NULL;
			}
			*ncodes = d->ncodes;
			return v->codes + d->off;
		}
	}
	/* Legacy non-join sections have no dict remap table: treat as unmapped for BASE_DICT_REF */
	if (v->hdr.ndicts == 0 && !(v->hdr.flags & SIFT_CLNG_DICT_IDENTITY) &&
		(v->hdr.flags & SIFT_CLNG_DICT_REMAPPED) && !v->legacy_join)
	{
		*unmapped = true;
		return NULL;
	}
	return NULL;
}
