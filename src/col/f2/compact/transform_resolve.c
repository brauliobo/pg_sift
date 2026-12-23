/* check-memory: allow-allocs multi-hop resolution arrays are bounded by log directory and dict remap cap */
/*
 * col/f2/compact/transform_resolve.c - multi-hop compaction replay for sift_preagg and sift_scope.
 */
#include "core/memtrack.h"
#include "core/host.h"
#include "core/bounds.h"
#include "core/u64set.h"

#include "col/f2/compact/hybrid.h"
#include "col/f2/compact/lineage.h"
#include "col/f2/compact/transform_log.h"
#include "col/f2/derived/derived.h"
#include "col/f2/scope/lineage.h"

typedef struct DictEntryBuf
{
	uint32		src_idx;
	uint16		leaf;
	uint16		flags;			/* SIFT_XFORM_DICT_* */
	uint32		ncodes;
	uint32	   *codes;
} DictEntryBuf;

typedef struct ResolvedChain
{
	SiftCompactLineageSrc *srcs;
	uint64	   *src_seq;
	uint32		nsrcs;
	SiftCompactLineageGran *gmap;
	uint64	   *gran_att_bloom;
	struct SiftGranuleStateSec *event_folded_gs;
	uint32		ngranules;
	bool		have_gmap;
	DictEntryBuf *dicts;
	uint32		ndicts;
	uint32		dict_cap;
	uint32		flags;
	uint64		folded_att_bloom;
	uint64		folded_delta_gen;
	uint64		out_nrows;
} ResolvedChain;

static bool
ledger_has_src_gen(const SiftDerivedLedger *prev, uint64 src_gen)
{
	int			pos;
	SiftDerivedRecord tmp;

	if (prev == NULL)
		return true;
	if (sift_derived_record(prev, src_gen) != NULL)
		return true;
	pos = sift_derived_lower(prev, src_gen);
	return sift_derived_next_record(prev, src_gen, &pos, &tmp);
}

static bool
extract_event_fold_state(const SiftTransformEventView *ev, uint64 *bloom, uint64 *cut)
{
	bool		found = false;
	sift_phase_visit(sift_resource_id(col_compact_transform_log, extract_event_fold_state_visits, count));
	for (uint32 i = 0; i < ev->hdr.nstates; i++)
		if (ev->states[i].flags & SIFT_XFORM_STATE_PART_FOLD)
		{
			found = true;
			*bloom |= ev->states[i].delta_hash_lo;
			if (cut != NULL && ev->states[i].delta_cut > *cut)
				*cut = ev->states[i].delta_cut;
		}
	return found;
}

static void
dict_buf_push(ResolvedChain *rc, uint32 src_idx, uint16 leaf, uint16 flags,
			  const uint32 *codes, uint32 ncodes)
{
	sift_phase_visit(sift_resource_id(col_compact_transform_log, dict_buf_push_visits, count));
	if (rc->ndicts == rc->dict_cap)
	{
		const Size bytes = sift_alloc_grow(rc->dict_cap * sizeof(*rc->dicts),
					((Size) rc->dict_cap + 1) * sizeof(*rc->dicts), "transformation dictionaries");

		SIFT_REGROW_IN(CurrentMemoryContext, rc->dicts, bytes);
		rc->dict_cap = bytes / sizeof(*rc->dicts);
	}
	{
		DictEntryBuf *e = &rc->dicts[rc->ndicts++];

		e->src_idx = src_idx;
		e->leaf = leaf;
		e->flags = flags;
		e->ncodes = ncodes;
		e->codes = NULL;
		if ((flags & SIFT_XFORM_DICT_REMAPPED) && codes != NULL && ncodes > 0)
		{
			e->codes = palloc_array(uint32, ncodes);
			memcpy(e->codes, codes, (Size) ncodes * sizeof(uint32));
		}
	}
}

static const DictEntryBuf *
dict_buf_find(const DictEntryBuf *dicts, uint32 ndicts, uint32 src_idx, uint16 leaf)
{
	sift_phase_visit(sift_resource_id(col_compact_transform_log, dict_buf_find_visits, count));
	for (uint32 i = 0; i < ndicts; i++)
		if (dicts[i].src_idx == src_idx && dicts[i].leaf == leaf)
			return &dicts[i];
	return NULL;
}

static void
compose_dict_entry(ResolvedChain *dst_rc, uint32 new_src_idx, uint16 leaf,
				   const SiftTransformDict *inner, const uint32 *inner_codes,
				   const DictEntryBuf *outer)
{
	sift_phase_visit(sift_resource_id(col_compact_transform_log, compose_dict_entry_visits, count));
	const uint16 in_f = inner != NULL ? inner->flags : SIFT_XFORM_DICT_IDENTITY;
	const uint16 out_f = outer != NULL ? outer->flags : SIFT_XFORM_DICT_IDENTITY;

	if ((in_f & SIFT_XFORM_DICT_UNAVAILABLE) || (out_f & SIFT_XFORM_DICT_UNAVAILABLE))
	{
		dict_buf_push(dst_rc, new_src_idx, leaf, SIFT_XFORM_DICT_UNAVAILABLE, NULL, 0);
		return;
	}
	if (in_f & SIFT_XFORM_DICT_IDENTITY)
	{
		if (outer != NULL)
			dict_buf_push(dst_rc, new_src_idx, leaf, outer->flags, outer->codes, outer->ncodes);
		else
			dict_buf_push(dst_rc, new_src_idx, leaf, SIFT_XFORM_DICT_IDENTITY, NULL, 0);
		return;
	}
	if (out_f & SIFT_XFORM_DICT_IDENTITY)
	{
		dict_buf_push(dst_rc, new_src_idx, leaf, SIFT_XFORM_DICT_REMAPPED,
					  inner_codes + inner->code_off, inner->ncodes);
		return;
	}
	/* Both remapped: compose outer[inner[code]] */
	{
		uint32		n = inner->ncodes;
		uint32	   *comp = palloc_array(uint32, Max(n, 1U));
		const uint32 *ic = inner_codes + inner->code_off;
		bool		ok = true;

		for (uint32 c = 0; c < n; c++)
		{
			if (ic[c] >= outer->ncodes)
			{
				ok = false;
				break;
			}
			comp[c] = outer->codes[ic[c]];
		}
		if (ok)
			dict_buf_push(dst_rc, new_src_idx, leaf, SIFT_XFORM_DICT_REMAPPED, comp, n);
		else
			dict_buf_push(dst_rc, new_src_idx, leaf, SIFT_XFORM_DICT_UNAVAILABLE, NULL, 0);
		pfree(comp);
	}
}

static SiftCompactLineageGran *
resolve_event_gmap(const SiftTransformEventView *ev, uint32 dst_idx,
				   uint32 nsrc, uint32 out_ngranules, bool *ok_out)
{
	SiftCompactLineageGran *gmap;
	uint32		covered = 0;

	*ok_out = true;
	if (!(ev->hdr.flags & (SIFT_XFORM_F_EXACT_RUNS | SIFT_XFORM_F_PARTIAL_RUNS)) || out_ngranules == 0)
		return NULL;
	gmap = palloc0_array(SiftCompactLineageGran, out_ngranules);
	for (uint32 r = 0; r < ev->hdr.nruns; r++)
	{
		const SiftTransformRun *run = &ev->runs[r];

		if (run->dst_idx != dst_idx || !(run->flags & SIFT_XFORM_RUN_EXACT))
			continue;
		if (run->src_idx >= nsrc || (uint64) run->dst_first + run->count > out_ngranules)
		{
			pfree(gmap);
			*ok_out = false;
			return NULL;
		}
		for (uint32 k = 0; k < run->count; k++)
		{
			uint32		gf = SIFT_CLNG_GRAN_EXACT |
				((run->flags & SIFT_XFORM_RUN_DV_EXCISED) ? SIFT_CLNG_GRAN_DV_EXCISED : 0) |
				((run->flags & SIFT_XFORM_RUN_DELTA_FOLDED) ? SIFT_CLNG_GRAN_FOLDED : 0) |
				((run->flags & SIFT_XFORM_RUN_COL_LINEAGE) ? SIFT_CLNG_GRAN_COL_LINEAGE : 0);

			gmap[run->dst_first + k] = (SiftCompactLineageGran) {
				.src_idx = run->src_idx, .src_granule = run->src_first + k, .flags = gf
			};
			covered++;
		}
	}
	if ((ev->hdr.flags & SIFT_XFORM_F_EXACT_RUNS) ? (covered != out_ngranules) : (covered == 0))
	{
		pfree(gmap);
		return NULL;
	}
	return gmap;
}

static SiftCompactLineageSrc
lineage_src_from_xform(const SiftTransformPart *sp, uint32 parent_flags)
{
	bool		dict_id = (sp->flags & SIFT_XFORM_PART_DICT_IDENTITY) != 0 &&
		(parent_flags & SIFT_CLNG_SRC_DICT_IDENTITY) != 0;
	bool		folded = (sp->flags & SIFT_XFORM_PART_FOLDED) != 0 ||
		(parent_flags & SIFT_CLNG_SRC_FOLDED) != 0;

	return (SiftCompactLineageSrc) {
		.src_gen = sp->gen,
		.dv_gen = sp->dv_gen,
		.live_rows = sp->rows - Min(sp->rows, sp->ndead),
		.ndead = (uint32) Min(sp->ndead, UINT32_MAX),
		.ngranules = sp->ngranules,
		.flags = (folded ? SIFT_CLNG_SRC_FOLDED : 0) |
			(dict_id ? SIFT_CLNG_SRC_DICT_IDENTITY : 0)
	};
}

static void
apply_event_chain_flags(ResolvedChain *rc, const SiftTransformEventView *ev, bool initial)
{
	if (initial)
	{
		if (ev->hdr.flags & SIFT_XFORM_F_WHOLE_UNION)
			rc->flags |= SIFT_CLNG_WHOLE_PARTS;
	}
	else if (!(ev->hdr.flags & SIFT_XFORM_F_WHOLE_UNION))
		rc->flags &= ~SIFT_CLNG_WHOLE_PARTS;
	if (ev->hdr.flags & SIFT_XFORM_F_DV_EXCISED)
		rc->flags |= SIFT_CLNG_DV_EXCISED;
	if (ev->hdr.flags & SIFT_XFORM_F_DELTA_FOLDED)
	{
		rc->flags |= SIFT_CLNG_DELTA_FOLDED;
		extract_event_fold_state(ev, &rc->folded_att_bloom, &rc->folded_delta_gen);
	}
}

static bool
init_resolved_from_event(const SiftTransformEventView *ev, uint32 dst_idx, uint32 out_ngranules,
						 uint64 out_nrows, ResolvedChain *rc)
{
	sift_phase_visit(sift_resource_id(col_compact_transform_log, init_resolved_from_event_visits, count));
	memset(rc, 0, sizeof(*rc));
	if (ev->hdr.nsrc == 0 || dst_idx >= ev->hdr.nout)
		return false;
	rc->nsrcs = ev->hdr.nsrc;
	rc->srcs = palloc0_array(SiftCompactLineageSrc, rc->nsrcs);
	rc->src_seq = palloc0_array(uint64, rc->nsrcs);
	rc->out_nrows = out_nrows;
	rc->ngranules = out_ngranules;
	for (uint32 i = 0; i < rc->nsrcs; i++)
	{
		rc->srcs[i] = lineage_src_from_xform(&ev->srcs[i], SIFT_CLNG_SRC_DICT_IDENTITY);
		rc->src_seq[i] = ev->hdr.seq;
	}
	apply_event_chain_flags(rc, ev, true);
	for (uint32 i = 0; i < ev->hdr.ndicts; i++)
	{
		const SiftTransformDict *de = &ev->dicts[i];

		if (de->dst_idx == dst_idx)
			dict_buf_push(rc, de->src_idx, de->leaf, de->flags,
						  (de->flags & SIFT_XFORM_DICT_REMAPPED) ? ev->codes + de->code_off : NULL,
						  de->ncodes);
	}
	{
		bool		gmap_ok = true;

		rc->gmap = resolve_event_gmap(ev, dst_idx, rc->nsrcs, out_ngranules, &gmap_ok);
		if (!gmap_ok)
			return false;
		rc->have_gmap = (rc->gmap != NULL);
		if (rc->have_gmap)
			rc->gran_att_bloom = sift_xform_init_gran_blooms(ev, rc->gmap, out_ngranules);
		rc->event_folded_gs = sift_xform_build_folded_gs(ev, rc->nsrcs, rc->srcs);
	}
	return true;
}

static bool
expand_one_hop(ResolvedChain *rc, uint32 si, const SiftTransformEventView *pev, uint32 pdst_idx)
{
	sift_phase_visit(sift_resource_id(col_compact_transform_log, expand_one_hop_visits, count));
	const uint32 pnsrc = pev->hdr.nsrc;
	const uint32 new_nsrcs = rc->nsrcs - 1 + pnsrc;
	SiftCompactLineageSrc *new_srcs;
	uint64	   *new_seq;
	ResolvedChain tmp_dicts = {0};

	if (pnsrc == 0 || pdst_idx >= pev->hdr.nout || rc->srcs[si].ndead != 0)
		return false;
	if (rc->flags & SIFT_CLNG_DELTA_FOLDED)
	{
		uint32		pev_ng = 0;

		for (uint32 k = 0; k < pnsrc; k++)
			pev_ng += pev->srcs[k].ngranules;
		if (pev_ng != rc->srcs[si].ngranules)
			return false;
	}
	apply_event_chain_flags(rc, pev, false);

	/* Rebuild source array with si replaced by pev->srcs[0..pnsrc-1] */
	new_srcs = palloc0_array(SiftCompactLineageSrc, new_nsrcs);
	new_seq = palloc0_array(uint64, new_nsrcs);
	if (si > 0)
	{
		memcpy(new_srcs, rc->srcs, (Size) si * sizeof(*new_srcs));
		memcpy(new_seq, rc->src_seq, (Size) si * sizeof(*new_seq));
	}
	for (uint32 k = 0; k < pnsrc; k++)
	{
		new_srcs[si + k] = lineage_src_from_xform(&pev->srcs[k], rc->srcs[si].flags);
		new_seq[si + k] = pev->hdr.seq;
	}
	if (si + 1 < rc->nsrcs)
	{
		memcpy(new_srcs + si + pnsrc, rc->srcs + si + 1, (Size) (rc->nsrcs - si - 1) * sizeof(*new_srcs));
		memcpy(new_seq + si + pnsrc, rc->src_seq + si + 1, (Size) (rc->nsrcs - si - 1) * sizeof(*new_seq));
	}

	/* Remap exact granule map across this hop */
	if (rc->have_gmap)
	{
		const uint32 pout_ng = pev->outs[pdst_idx].ngranules;

		bool		pmap_ok = true;
		SiftCompactLineageGran *pmap = resolve_event_gmap(pev, pdst_idx, pnsrc, pout_ng, &pmap_ok);

		if (pmap != NULL)
		{
			uint32		remaining = 0;

			for (uint32 g = 0; g < rc->ngranules; g++)
			{
				if (!(rc->gmap[g].flags & SIFT_CLNG_GRAN_EXACT))
					continue;
				if (rc->gmap[g].src_idx == si)
				{
					uint32		sg = rc->gmap[g].src_granule;

					if (sg >= pout_ng)
					{
						rc->have_gmap = false;
						break;
					}
					if (!(pmap[sg].flags & SIFT_CLNG_GRAN_EXACT))
					{
						rc->gmap[g] = (SiftCompactLineageGran) {0};
						continue;
					}
					rc->gmap[g].src_idx = si + pmap[sg].src_idx;
					rc->gmap[g].src_granule = pmap[sg].src_granule;
					rc->gmap[g].flags |= pmap[sg].flags;
					if (rc->gran_att_bloom != NULL)
					{
						if (pev->hdr.version >= SIFT_TRANSFORM_VERSION_V2 && (pev->hdr.flags & SIFT_XFORM_F_COL_LINEAGE))
							rc->gran_att_bloom[g] |= sift_xform_event_gran_bloom(pev, pmap[sg].src_idx, pmap[sg].src_granule, NULL);
						else if (pev->hdr.flags & SIFT_XFORM_F_DELTA_FOLDED)
							extract_event_fold_state(pev, &rc->gran_att_bloom[g], NULL);
					}
				}
				else if (rc->gmap[g].src_idx > si)
					rc->gmap[g].src_idx += pnsrc - 1;
				remaining++;
			}
			if (remaining == 0)
				rc->have_gmap = false;
			pfree(pmap);
		}
		else
			rc->have_gmap = false;
	}

	/* Rebuild and compose dictionary maps */
	for (uint32 i = 0; i < rc->ndicts; i++)
	{
		if (rc->dicts[i].src_idx < si)
			dict_buf_push(&tmp_dicts, rc->dicts[i].src_idx, rc->dicts[i].leaf,
						  rc->dicts[i].flags, rc->dicts[i].codes, rc->dicts[i].ncodes);
		else if (rc->dicts[i].src_idx > si)
			dict_buf_push(&tmp_dicts, rc->dicts[i].src_idx + pnsrc - 1, rc->dicts[i].leaf,
						  rc->dicts[i].flags, rc->dicts[i].codes, rc->dicts[i].ncodes);
	}
	/* Collect all leaves referenced by either inner (pev) or outer (si) */
	for (uint32 k = 0; k < pnsrc; k++)
	{
		for (uint32 i = 0; i < pev->hdr.ndicts; i++)
		{
			const SiftTransformDict *de = &pev->dicts[i];

			if (de->dst_idx != pdst_idx || de->src_idx != k)
				continue;
			compose_dict_entry(&tmp_dicts, si + k, de->leaf, de, pev->codes,
							   dict_buf_find(rc->dicts, rc->ndicts, si, de->leaf));
		}
		for (uint32 i = 0; i < rc->ndicts; i++)
		{
			if (rc->dicts[i].src_idx != si)
				continue;
			if (dict_buf_find(tmp_dicts.dicts, tmp_dicts.ndicts, si + k, rc->dicts[i].leaf) != NULL)
				continue;
			compose_dict_entry(&tmp_dicts, si + k, rc->dicts[i].leaf, NULL, NULL, &rc->dicts[i]);
		}
	}

	for (uint32 i = 0; i < rc->ndicts; i++)
		if (rc->dicts[i].codes != NULL)
			pfree(rc->dicts[i].codes);
	if (rc->dicts != NULL)
		pfree(rc->dicts);
	pfree(rc->srcs);
	pfree(rc->src_seq);
	rc->srcs = new_srcs;
	rc->src_seq = new_seq;
	rc->nsrcs = new_nsrcs;
	rc->dicts = tmp_dicts.dicts;
	rc->ndicts = tmp_dicts.ndicts;
	rc->dict_cap = tmp_dicts.dict_cap;
	return true;
}

static void
pack_resolved_view(const ResolvedChain *rc, SiftCompactLineageView *out)
{
	sift_phase_visit(sift_resource_id(col_compact_transform_log, pack_resolved_view_visits, count));
	SiftPartBuf dict_buf = {0},
				code_buf = {0};
	bool		all_dict_id = true;
	SiftCompactLineageHdr hdr = {
		.magic = SIFT_COMPACT_LINEAGE_MAGIC,
		.version = SIFT_COMPACT_LINEAGE_VERSION,
		.flags = rc->flags,
		.nsources = rc->nsrcs,
		.ngranules = rc->have_gmap ? rc->ngranules : 0,
		.folded_att_bloom = rc->folded_att_bloom,
		.folded_delta_gen = rc->folded_delta_gen,
		.out_nrows = rc->out_nrows
	};
	SiftPartBuf out_buf = {0};
	const char *p;

	for (uint32 i = 0; i < rc->ndicts; i++)
	{
		const DictEntryBuf *de = &rc->dicts[i];
		SiftCompactLineageDict cd = {.src_idx = (uint16) de->src_idx, .leaf = de->leaf};

		if (de->flags & SIFT_XFORM_DICT_IDENTITY)
			continue;
		all_dict_id = false;
		if ((de->flags & SIFT_XFORM_DICT_REMAPPED) && de->codes != NULL && de->ncodes > 0 &&
			code_buf.len + (uint64) de->ncodes * sizeof(uint32) <= SIFT_COMPACT_LINEAGE_DICT_CAP)
		{
			cd.ncodes = de->ncodes;
			cd.off = (uint32) (code_buf.len / sizeof(uint32));
			sift_part_buf_append(&code_buf, de->codes, (uint64) de->ncodes * sizeof(uint32));
		}
		else
			cd.flags |= SIFT_CLNG_DICT_UNMAPPED;
		sift_part_buf_append(&dict_buf, &cd, sizeof(cd));
	}
	if (rc->have_gmap)
		hdr.flags |= SIFT_CLNG_GRANULE_MAP;
	hdr.flags |= all_dict_id ? SIFT_CLNG_DICT_IDENTITY : SIFT_CLNG_DICT_REMAPPED;
	hdr.ndicts = (uint32) (dict_buf.len / sizeof(SiftCompactLineageDict));
	hdr.ncodes = (uint32) (code_buf.len / sizeof(uint32));

	sift_part_buf_append(&out_buf, &hdr, sizeof(hdr));
	if (hdr.nsources > 0)
		sift_part_buf_append(&out_buf, rc->srcs, (uint64) hdr.nsources * sizeof(SiftCompactLineageSrc));
	if (hdr.ngranules > 0)
		sift_part_buf_append(&out_buf, rc->gmap, (uint64) hdr.ngranules * sizeof(SiftCompactLineageGran));
	if (hdr.ndicts > 0)
		sift_part_buf_append(&out_buf, dict_buf.data, dict_buf.len);
	if (hdr.ncodes > 0)
		sift_part_buf_append(&out_buf, code_buf.data, code_buf.len);
	uint64		bloom_off = 0;

	if (hdr.ngranules > 0 && rc->gran_att_bloom != NULL)
	{
		static const uint8 zeros[8] = {0};
		uint64		pad = TYPEALIGN(8, out_buf.len) - out_buf.len;

		if (pad > 0) sift_part_buf_append(&out_buf, zeros, pad);
		bloom_off = out_buf.len;
		sift_part_buf_append(&out_buf, rc->gran_att_bloom, (uint64) hdr.ngranules * sizeof(uint64));
	}
	if (dict_buf.data != NULL) pfree(dict_buf.data);
	if (code_buf.data != NULL) pfree(code_buf.data);

	memset(out, 0, sizeof(*out));
	out->hdr = hdr;
	out->backing = out_buf.data;
	p = out_buf.data + sizeof(hdr);
	out->sources = hdr.nsources > 0 ? (const SiftCompactLineageSrc *) p : NULL;
	p += (uint64) hdr.nsources * sizeof(SiftCompactLineageSrc);
	out->grans = hdr.ngranules > 0 ? (const SiftCompactLineageGran *) p : NULL;
	p += (uint64) hdr.ngranules * sizeof(SiftCompactLineageGran);
	out->dicts = hdr.ndicts > 0 ? (const SiftCompactLineageDict *) p : NULL;
	p += (uint64) hdr.ndicts * sizeof(SiftCompactLineageDict);
	out->codes = hdr.ncodes > 0 ? (const uint32 *) p : NULL;
	out->gran_att_bloom = bloom_off > 0 ? (const uint64 *) (out_buf.data + bloom_off) : NULL;
	out->event_folded_gs = rc->event_folded_gs;
}

static void
free_resolved_chain(ResolvedChain *rc)
{
	sift_phase_visit(sift_resource_id(col_compact_transform_log, free_resolved_chain_visits, count));
	if (rc->srcs != NULL) pfree(rc->srcs);
	if (rc->src_seq != NULL) pfree(rc->src_seq);
	if (rc->gmap != NULL) pfree(rc->gmap);
	if (rc->gran_att_bloom != NULL) pfree(rc->gran_att_bloom);
	for (uint32 i = 0; i < rc->ndicts; i++)
		if (rc->dicts[i].codes != NULL) pfree(rc->dicts[i].codes);
	if (rc->dicts != NULL) pfree(rc->dicts);
}

static bool
resolve_preagg_core(Relation base_rel, uint64 part_gen, BlockNumber header_blk, uint32 ngranules, uint64 nrows,
					const SiftPart *part, const SiftDerivedLedger *previous, SiftCompactLineageView *out)
{
	SiftTransformRootView rv = {0};
	SiftTransformEventView ev = {0};
	ResolvedChain rc = {0};
	uint32		dst_idx = 0;
	int			dir_idx;
	bool		has_root = false, have_ev = false;

	if (part == NULL && BlockNumberIsValid(header_blk) &&
		sift_transform_read_cached_part_event(base_rel, part_gen, header_blk, &ev))
		have_ev = true;
	else
	{
		has_root = sift_transform_read_root(base_rel, &rv);
		if (has_root && (dir_idx = sift_transform_find_output(&rv, part_gen, &dst_idx)) >= 0)
			have_ev = sift_transform_read_event(base_rel, &rv.dir[dir_idx], false, &ev);
		if (!have_ev && part != NULL)
		{
			dst_idx = 0;
			have_ev = sift_transform_read_part_event(base_rel, part, &ev);
		}
	}
	if (!have_ev || !init_resolved_from_event(&ev, dst_idx, ngranules, nrows, &rc))
	{
		sift_transform_event_free(&ev);
		sift_transform_root_free(&rv);
		free_resolved_chain(&rc);
		return false;
	}
	sift_transform_event_free(&ev);

	/* Multi-hop expansion back to ancestors present in previous ledger */
	if (previous != NULL && has_root)
	{
		for (uint32 hops = 0; hops < rv.dir_hdr.ndir; hops++)
		{
			bool		expanded = false;

			for (uint32 si = 0; si < rc.nsrcs; si++)
			{
				uint32		pdst = 0;
				int			pdir;
				SiftTransformEventView pev = {0};

				if (ledger_has_src_gen(previous, rc.srcs[si].src_gen)) continue;
				pdir = sift_transform_find_output(&rv, rc.srcs[si].src_gen, &pdst);
				if (pdir < 0 || rv.dir[pdir].seq >= rc.src_seq[si]) continue;
				if (!sift_transform_read_event(base_rel, &rv.dir[pdir], false, &pev)) continue;
				expanded = expand_one_hop(&rc, si, &pev, pdst);
				sift_transform_event_free(&pev);
				if (expanded) break;
			}
			if (!expanded) break;
		}
	}

	pack_resolved_view(&rc, out);
	free_resolved_chain(&rc);
	sift_transform_root_free(&rv);
	return true;
}

bool
sift_transform_resolve_preagg(Relation base_rel, const SiftPart *part,
							  const SiftDerivedLedger *previous, SiftCompactLineageView *out)
{
	sift_phase_visit(sift_resource_id(col_compact_transform_log, resolve_preagg_visits, count));
	return resolve_preagg_core(base_rel, part->hdr.part_gen, part->header_blk, part->hdr.ngranules, part->hdr.nrows, part, previous, out);
}

bool
sift_transform_resolve_preagg_desc(Relation base_rel, const SiftPartDesc *desc,
								   const SiftDerivedLedger *previous, SiftCompactLineageView *out)
{
	return resolve_preagg_core(base_rel, desc->part_gen, desc->header_blk, desc->ngranules, desc->nrows, NULL, previous, out);
}

static uint64 *
xform_bfs_init(SiftU64Set *visited, uint32 qcap, uint64 seed, uint32 *qtail)
{
	uint64	   *queue = palloc_array(uint64, qcap);

	sift_u64set_init(visited, 16);
	queue[(*qtail)++] = seed;
	(void) sift_u64set_add(visited, seed);
	return queue;
}

static bool
xform_bfs_pop_event(Relation base_rel, const SiftTransformRootView *rv, const uint64 *queue,
					uint32 *qhead, uint32 qtail, bool with_corr, SiftTransformEventView *ev)
{
	while (*qhead < qtail)
	{
		uint64		cur = queue[(*qhead)++];
		uint32		cdst = 0;
		int			cdir = sift_transform_find_output(rv, cur, &cdst);

		memset(ev, 0, sizeof(*ev));
		if (cdir >= 0 && sift_transform_read_event(base_rel, &rv->dir[cdir], with_corr, ev))
			return true;
	}
	return false;
}

static bool
collect_part_event_gens(Relation base_rel, const SiftPart *part, SiftU64Set *gens)
{
	SiftTransformEventView ev = {0};

	if (!sift_transform_read_part_event(base_rel, part, &ev))
		return false;
	for (uint32 i = 0; i < ev.hdr.nsrc; i++)
		(void) sift_u64set_add(gens, ev.srcs[i].gen);
	sift_transform_event_free(&ev);
	return true;
}

bool
sift_transform_source_gens(Relation base_rel, const SiftPart *part, SiftU64Set *gens)
{
	sift_phase_visit(sift_resource_id(col_compact_transform_log, source_gens_visits, count));
	SiftTransformRootView rv = {0};
	SiftTransformEventView ev = {0};
	uint32		dst_idx = 0;
	int			dir_idx;
	uint64	   *queue;
	uint32		qhead = 0,
				qtail = 0,
				qcap = 16;
	SiftU64Set	visited;

	if (!sift_transform_read_root(base_rel, &rv))
		return collect_part_event_gens(base_rel, part, gens);
	dir_idx = sift_transform_find_output(&rv, part->hdr.part_gen, &dst_idx);
	if (dir_idx < 0)
	{
		sift_transform_root_free(&rv);
		return collect_part_event_gens(base_rel, part, gens);
	}
	queue = xform_bfs_init(&visited, qcap, part->hdr.part_gen, &qtail);
	while (xform_bfs_pop_event(base_rel, &rv, queue, &qhead, qtail, false, &ev))
	{
		for (uint32 i = 0; i < ev.hdr.nsrc; i++)
		{
			uint64		sg = ev.srcs[i].gen;

			(void) sift_u64set_add(gens, sg);
			if (sift_u64set_add(&visited, sg))
			{
				if (qtail == qcap)
				{
					const Size bytes = sift_alloc_grow(qcap * sizeof(*queue), ((Size) qcap + 1) * sizeof(*queue),
													  "transformation ancestors");

					queue = repalloc(queue, bytes);
					qcap = bytes / sizeof(*queue);
				}
				queue[qtail++] = sg;
			}
		}
		sift_transform_event_free(&ev);
	}
	pfree(queue);
	sift_u64set_free(&visited);
	sift_transform_root_free(&rv);
	return true;
}

/* The refs of n parts, then when fold_off is set the digest of the column deltas each folded into its new granules (SiftLineageEvent.old_fold) */
static uint64
append_scope_part_refs(SiftPartBuf *buf, const SiftTransformPart *src, uint32 n, uint64 *fold_off)
{
	sift_phase_visit(sift_resource_id(col_compact_transform_log, append_scope_part_refs_visits, count));
	uint64		off = buf->len;

	for (uint32 j = 0; j < n; j++)
	{
		SiftLineagePartRef pr = {
			.part_gen = src[j].gen, .ngranules = src[j].ngranules,
			.nrows = src[j].rows, .ndead = src[j].ndead
		};

		sift_part_buf_append(buf, &pr, sizeof(pr));
	}
	if (fold_off != NULL)
		*fold_off = buf->len;
	for (uint32 j = 0; j < n && fold_off != NULL; j++)
	{
		const uint64 d = (src[j].flags & SIFT_XFORM_PART_FOLDED) ? src[j].delta_digest : 0;

		sift_part_buf_append(buf, &d, sizeof(d));
	}
	return off;
}

/* A run whose granules map one to one: copied, or without the dead rows of a compaction that removed no aborted row, column deltas folded in */
static bool
run_maps_granules(const SiftTransformEventView *ev, uint32 run_flags)
{
	const uint32 masked = run_flags & (SIFT_XFORM_RUN_EXACT | SIFT_XFORM_RUN_DV_EXCISED | SIFT_XFORM_RUN_COL_LINEAGE);

	return masked == SIFT_XFORM_RUN_EXACT ||
		(masked == (SIFT_XFORM_RUN_EXACT | SIFT_XFORM_RUN_DV_EXCISED) && !(ev->hdr.flags & SIFT_XFORM_F_ABORTED_REMOVED)) ||
		(masked == (SIFT_XFORM_RUN_EXACT | SIFT_XFORM_RUN_COL_LINEAGE) &&
		 (run_flags & SIFT_XFORM_RUN_DELTA_FOLDED) != 0 &&
		 (ev->hdr.flags & (SIFT_XFORM_F_DV_EXCISED | SIFT_XFORM_F_ABORTED_REMOVED)) == 0);
}

bool
sift_transform_to_scope_log(Relation rel, SiftLineageLog *log)
{
	sift_phase_visit(sift_resource_id(col_compact_transform_log, to_scope_log_visits, count));
	SiftTransformRootView rv = {0};
	SiftPartBuf raw_buf = {0};
	uint32		ndir;

	memset(log, 0, sizeof(*log));
	if (!sift_transform_read_root(rel, &rv))
		return false;
	ndir = rv.dir_hdr.ndir;
	log->hdr.magic = SIFT_LINEAGE_MAGIC;
	log->hdr.version = SIFT_LINEAGE_VERSION;
	log->hdr.nevents = (uint16) Min(ndir, UINT16_MAX);
	log->hdr.next_seq = rv.root.next_seq;
	log->nevents = ndir;
	if (ndir == 0)
	{
		sift_transform_root_free(&rv);
		return true;
	}
	log->events = palloc0_array(SiftLineageEvent, ndir);
	for (uint32 i = 0; i < ndir; i++)
	{
		SiftTransformEventView ev = {0};
		SiftLineageEvent *dst = &log->events[i];
		uint64		old_off,
					dfold_off,
					new_off,
					map_off;

		if (!sift_transform_read_event(rel, &rv.dir[i], false, &ev))
			continue;
		dst->hdr.seq = ev.hdr.seq;
		dst->hdr.base_manifest_version = ev.hdr.manifest_before;
		dst->hdr.part_id = ev.hdr.part_id;
		dst->hdr.nold = (uint16) Min(ev.hdr.nsrc, UINT16_MAX);
		dst->hdr.nnew = (uint16) Min(ev.hdr.nout, UINT16_MAX);
		if (ev.hdr.flags & SIFT_XFORM_F_EXACT_RUNS)
			dst->hdr.flags |= SIFT_LINEAGE_F_GRANULE_MAP;
		if (ev.hdr.flags & (SIFT_XFORM_F_DV_EXCISED | SIFT_XFORM_F_ABORTED_REMOVED))
			dst->hdr.flags |= SIFT_LINEAGE_F_FOLDED_DEL;
		if (ev.hdr.flags & SIFT_XFORM_F_DELTA_FOLDED)
		{
			dst->hdr.flags |= SIFT_LINEAGE_F_FOLDED_DELTA;
			dst->has_folded_bloom = extract_event_fold_state(&ev, &dst->folded_att_bloom, NULL);
		}
		if ((ev.hdr.flags & SIFT_XFORM_F_EXACT_RUNS) &&
			!(dst->hdr.flags & (SIFT_LINEAGE_F_FOLDED_DEL | SIFT_LINEAGE_F_FOLDED_DELTA)))
			dst->hdr.flags |= SIFT_LINEAGE_F_PURE;

		old_off = append_scope_part_refs(&raw_buf, ev.srcs, dst->hdr.nold, &dfold_off);
		new_off = append_scope_part_refs(&raw_buf, ev.outs, dst->hdr.nnew, NULL);
		map_off = raw_buf.len;
		{
			const bool	full_pure = (dst->hdr.flags & (SIFT_LINEAGE_F_PURE | SIFT_LINEAGE_F_GRANULE_MAP)) ==
				(SIFT_LINEAGE_F_PURE | SIFT_LINEAGE_F_GRANULE_MAP);
			const uint32 nruns = Min(ev.hdr.nruns, UINT16_MAX);
			uint16		ncopied = 0;

			for (uint32 j = 0; j < nruns; j++)
			{
				const SiftTransformRun *r = &ev.runs[j];
				SiftLineageGranMap gm;

				if ((!full_pure && !run_maps_granules(&ev, r->flags)) ||
					r->count == 0 || r->src_idx >= ev.hdr.nsrc || r->dst_idx >= ev.hdr.nout)
					continue;
				gm = (SiftLineageGranMap) {.old_gen = ev.srcs[r->src_idx].gen, .old_granule = r->src_first, .ngranules = r->count,
					.new_gen = ev.outs[r->dst_idx].gen, .new_granule = r->dst_first,
					.flags = (r->flags & SIFT_XFORM_RUN_DV_EXCISED) != 0 ? SIFT_LINEAGE_GMAP_EXCISED : 0};
				sift_part_buf_append(&raw_buf, &gm, sizeof(gm));
				ncopied++;
			}
			dst->hdr.nmap = ncopied;
			if (!full_pure)
			{
				dst->hdr.flags &= ~SIFT_LINEAGE_F_GRANULE_MAP;
				if (ncopied > 0)
					dst->hdr.flags |= SIFT_LINEAGE_F_PARTIAL_MAP;
			}
		}
		/* Store offsets temporarily in pointers; fix up after raw_buf stops growing */
		dst->old_parts = dst->hdr.nold > 0 ? (SiftLineagePartRef *) (uintptr_t) (old_off + 1) : NULL;
		dst->old_fold = dst->hdr.nold > 0 ? (uint64 *) (uintptr_t) (dfold_off + 1) : NULL;
		dst->new_parts = dst->hdr.nnew > 0 ? (SiftLineagePartRef *) (uintptr_t) (new_off + 1) : NULL;
		dst->gran_map = dst->hdr.nmap > 0 ? (SiftLineageGranMap *) (uintptr_t) (map_off + 1) : NULL;
		dst->folded = NULL;
		sift_transform_event_free(&ev);
	}
#define FIX_REL_PTR(base, p) ((p) != NULL ? (void *) ((base) + ((uintptr_t) (p) - 1)) : NULL)
	log->raw = raw_buf.data;
	for (uint32 i = 0; i < ndir; i++)
	{
		SiftLineageEvent *dst = &log->events[i];

		dst->old_parts = FIX_REL_PTR(log->raw, dst->old_parts);
		dst->old_fold = FIX_REL_PTR(log->raw, dst->old_fold);
		dst->new_parts = FIX_REL_PTR(log->raw, dst->new_parts);
		dst->gran_map = FIX_REL_PTR(log->raw, dst->gran_map);
		dst->folded = FIX_REL_PTR(log->raw, dst->folded);
	}
#undef FIX_REL_PTR
	sift_transform_root_free(&rv);
	return true;
}

bool
sift_transform_has_folded(Relation rel, const uint64 *retired, uint32 nretired, bool deltas_only, uint64 *rows)
{
	sift_phase_visit(sift_resource_id(col_compact_transform_log, has_folded_visits, count));
	SiftTransformRootView rv = {0};
	SiftU64Set	tracked;
	const uint32 flag_mask = deltas_only ? SIFT_XFORM_F_DELTA_FOLDED :
		(SIFT_XFORM_F_DV_EXCISED | SIFT_XFORM_F_DELTA_FOLDED | SIFT_XFORM_F_ABORTED_REMOVED);
	bool		folded = false;

	if (nretired == 0 || !sift_transform_read_root(rel, &rv))
		return false;
	sift_u64set_init(&tracked, Max(nretired * 2, 16U));
	for (uint32 i = 0; i < nretired; i++)
		(void) sift_u64set_add(&tracked, retired[i]);
	for (uint32 i = 0; i < rv.dir_hdr.ndir && (rows != NULL || !folded); i++)
	{
		SiftTransformEventView ev = {0};
		bool		matched = false;

		if (!sift_transform_read_event(rel, &rv.dir[i], false, &ev))
			continue;
		for (uint32 j = 0; j < ev.hdr.nsrc && !matched; j++)
			matched = sift_u64set_has(&tracked, ev.srcs[j].gen);
		if (matched)
		{
			for (uint32 j = 0; j < ev.hdr.nout; j++)
				(void) sift_u64set_add(&tracked, ev.outs[j].gen);
			if (ev.hdr.flags & flag_mask)
			{
				folded = true;
				if (rows != NULL)
					*rows += ev.hdr.ncorrections;
			}
		}
		sift_transform_event_free(&ev);
	}
	sift_u64set_free(&tracked);
	sift_transform_root_free(&rv);
	return folded;
}

void
sift_transform_preagg_corrs_free(SiftTransformPreaggCorrs *c)
{
	if (c == NULL)
		return;
	if (c->corrs != NULL)
		pfree(c->corrs);
	if (c->payload != NULL)
		pfree(c->payload);
	memset(c, 0, sizeof(*c));
}

bool
sift_transform_read_preagg_corrs(Relation base_rel, const SiftPart *part,
								 const SiftDerivedLedger *previous,
								 SiftTransformPreaggCorrs *out)
{
	SiftTransformRootView rv = {0};
	uint32		dst_idx = 0;
	int			dir_idx;
	uint64	   *queue;
	uint32		qhead = 0, qtail = 0, qcap = 16;
	SiftU64Set	visited;
	uint32		corr_cap = 0, pay_cap = 0;
	SiftTransformEventView ev = {0};

	memset(out, 0, sizeof(*out));
	if (base_rel == NULL || part == NULL || !sift_transform_read_root(base_rel, &rv))
		return false;
	dir_idx = sift_transform_find_output(&rv, part->hdr.part_gen, &dst_idx);
	if (dir_idx < 0)
	{
		sift_transform_root_free(&rv);
		return false;
	}
	out->complete = true;
	queue = xform_bfs_init(&visited, qcap, part->hdr.part_gen, &qtail);
	/* A fully pruned log can reuse acknowledged sequences. The previous ledger's source generations bound replay. */
	while (xform_bfs_pop_event(base_rel, &rv, queue, &qhead, qtail, true, &ev))
	{
		bool		has_fold;
		if (ev.hdr.seq > out->max_seq)
			out->max_seq = ev.hdr.seq;
		has_fold = (ev.hdr.flags & (SIFT_XFORM_F_DV_EXCISED | SIFT_XFORM_F_DELTA_FOLDED | SIFT_XFORM_F_ABORTED_REMOVED)) != 0;
		if (has_fold && !(ev.hdr.flags & SIFT_XFORM_F_COMPLETE_CORR))
			out->complete = false;
		if (ev.corrs != NULL)
		{
			for (uint32 i = 0; i < ev.hdr.ncorrections; i++)
			{
				const SiftTransformCorrection *c = &ev.corrs[i];
				const uint32 stride = sift_transform_corr_payload_stride(c->payload_len);
				SiftTransformCorrection nc;

				if (c->kind != SIFT_XFORM_CORR_PREAGG_SUB && c->kind != SIFT_XFORM_CORR_PREAGG_ADD)
					continue;
				if (c->payload_len == 0 || ev.corr_payload == NULL ||
					(uint64) c->payload_off + c->payload_len > ev.corr_payload_bytes)
				{
					out->complete = false;
					continue;
				}
				if (out->ncorrs == corr_cap)
				{
					corr_cap = corr_cap > 0 ? corr_cap * 2 : 32;
					out->corrs = out->corrs != NULL
						? repalloc_array(out->corrs, SiftTransformCorrection, corr_cap)
						: palloc_array(SiftTransformCorrection, corr_cap);
				}
				if (out->payload_bytes + stride > pay_cap)
				{
					pay_cap = pay_cap > 0 ? pay_cap * 2 : 1024;
					while (pay_cap < out->payload_bytes + stride)
						pay_cap *= 2;
					pay_cap = Min(pay_cap, (uint32) MaxAllocSize);
					out->payload = out->payload != NULL
						? repalloc(out->payload, pay_cap)
						: palloc(pay_cap);
				}
				nc = *c;
				nc.payload_off = out->payload_bytes;
				memcpy(out->payload + out->payload_bytes, ev.corr_payload + c->payload_off, c->payload_len);
				memset(out->payload + out->payload_bytes + c->payload_len, 0, stride - c->payload_len);
				out->payload_bytes += stride;
				out->corrs[out->ncorrs++] = nc;
			}
		}
		for (uint32 i = 0; i < ev.hdr.nsrc; i++)
		{
			uint64		sg = ev.srcs[i].gen;

			if (previous != NULL && ledger_has_src_gen(previous, sg))
				continue;
			if (sift_u64set_add(&visited, sg))
			{
				if (qtail == qcap)
				{
					qcap = Min(qcap * 2, (uint32) (MaxAllocSize / sizeof(uint64)));
					queue = repalloc_array(queue, uint64, qcap);
				}
				queue[qtail++] = sg;
			}
		}
		sift_transform_event_free(&ev);
	}
	pfree(queue);
	sift_u64set_free(&visited);
	sift_transform_root_free(&rv);
	return true;
}
