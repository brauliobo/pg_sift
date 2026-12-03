/*
 * col/f2/compact/hybrid.c - granule-level hybrid zero-decode compaction (Engine 3):
 * classifies granules against incoming/dirty intervals, decodes only dirty/overlapping runs,
 * inherits dominant L2 SEC_DICTS with code-only bitpack remap on secondary parts, and drives
 * key-disjoint L2 output emission via sift_hybrid_emit_side (hybrid_write.c).
 * check-memory: allow-allocs bounded to tracked compaction memory context
 */
#include "core/host.h"

#include "access/transam.h"
#include "commands/vacuum.h"
#include "lib/stringinfo.h"
#include "miscadmin.h"

#include "col/compress.h"
#include "col/fsst.h"
#include "col/f2/compact/hybrid.h"
#include "col/f2/key_sig.h"
#include "col/f2/marks.h"
#include "col/granule/int.h"
#include "col/granule/part/int.h"
#include "col/skip/skip.h"
#include "core/cmp.h"
#include "core/compat.h"
#include "core/maint/pace.h"
#include "core/page_io.h"

typedef struct ClassItem
{
	uint16		p;
	uint32		g;
	bool		rewrite;
	bool		epoch_ok;
	int64		epoch_id;
	uint8		lo[SIFT_KEY_BYTES_MAX];
	uint8		hi[SIFT_KEY_BYTES_MAX];
} ClassItem;

static const SiftKeySpec *cmp_km_spec;

static int
class_item_cmp(const void *a, const void *b)
{
	const ClassItem *x = a,
			   *y = b;
	uint8		kb = cmp_km_spec->key_bytes;
	int			c = memcmp(x->lo, y->lo, kb);

	if (c != 0)
		return c;
	c = memcmp(x->hi, y->hi, kb);
	if (c != 0)
		return c;
	if (x->p != y->p)
		return x->p < y->p ? -1 : 1;
	return x->g < y->g ? -1 : (x->g > y->g);
}

static bool
granule_row_dead(const SiftCompactDead *d, uint32 g)
{
	return d->all != NULL && d->all[g] != NULL;
}

static int64
granule_epoch_of(const SiftHybridCtx *hx, int p, uint32 g, bool *ok)
{
	int			tc;

	*ok = true;
	if (!hx->split)
		return 0;
	tc = hx->spec->time_cols[hx->cut->slot] - 1;
	if (!hx->bounds_hold || tc < 0 || hx->in[p].zones == NULL)
	{
		*ok = false;
		return 0;
	}
	return sift_epoch_of_granule(hx->cut, &hx->in[p].zones[(Size) tc * hx->in[p].ngranules + g],
								 hx->in[p].dir[g].nrows, ok);
}

static bool
same_optional_section(Relation rel, const SiftPart *a, const SiftPart *b, uint16 tag)
{
	uint64		la = 0,
				lb = 0;
	void	   *pa = sift_part_read_section(rel, a, tag, &la),
			   *pb = sift_part_read_section(rel, b, tag, &lb);
	bool		eq = (pa == NULL) == (pb == NULL) && la == lb && (pa == NULL || memcmp(pa, pb, la) == 0);

	if (pa != NULL)
		pfree(pa);
	if (pb != NULL)
		pfree(pb);
	return eq;
}

static bool
same_preagg_cubes(const SiftPreaggPart *a, const SiftPreaggPart *b)
{
	if (a == NULL || b == NULL || a->hdr.ncubes != b->hdr.ncubes)
		return false;
	for (int k = 0; k < a->hdr.ncubes; k++)
	{
		const SiftPreaggCubeDesc *ca = &a->cube[k],
				   *cb = &b->cube[k];

		if (((ca->flags ^ cb->flags) & (SIFT_PCUBE_KIND | SIFT_PCUBE_PER_FACT)) != 0 || ca->ndims != cb->ndims ||
			ca->nmeasures != cb->nmeasures || ca->ndistinct != cb->ndistinct ||
			ca->bin_meas != cb->bin_meas || ca->max_groups_per_gran != cb->max_groups_per_gran ||
			memcmp(ca->bin_cut, cb->bin_cut, sizeof(ca->bin_cut)) != 0 ||
			memcmp(ca->dim_leaf, cb->dim_leaf, sizeof(ca->dim_leaf)) != 0 ||
			memcmp(ca->dim_kind, cb->dim_kind, sizeof(ca->dim_kind)) != 0 ||
			memcmp(ca->meas_kind, cb->meas_kind, sizeof(ca->meas_kind)) != 0 ||
			memcmp(ca->meas_leaf, cb->meas_leaf, sizeof(ca->meas_leaf)) != 0 ||
			memcmp(ca->dist_leaf, cb->dist_leaf, sizeof(ca->dist_leaf)) != 0)
			return false;
	}
	return true;
}

static const SiftDictsEntry *
find_dict_entry(const SiftPartDicts *ds, int col, SiftDictKind kind)
{
	for (int i = 0; ds != NULL && i < ds->n; i++)
		if (ds->d[i].col == col && ds->d[i].kind == kind)
			return &ds->dir[i];
	return NULL;
}

static bool
part_codec_entry_matches(Relation rel, const SiftPart *a, const SiftPart *b, int col, SiftDictKind kind)
{
	const SiftPartDicts *da = sift_part_dicts(rel, a),
			   *db = sift_part_dicts(rel, b);
	const SiftDictsEntry *ea = find_dict_entry(da, col, kind),
			   *eb = find_dict_entry(db, col, kind);
	char	   *ba,
			   *bb;
	bool		eq;

	if (eb == NULL)
		return true;
	if (ea == NULL || ea->len != eb->len)
		return false;
	ba = palloc(Max(ea->len, 1));
	bb = palloc(Max(eb->len, 1));
	sift_part_read_section_bytes(rel, a, sift_part_section(a, SEC_DICTS), ea->off, ea->len, ba);
	sift_part_read_section_bytes(rel, b, sift_part_section(b, SEC_DICTS), eb->off, eb->len, bb);
	eq = memcmp(ba, bb, ea->len) == 0;
	pfree(ba);
	pfree(bb);
	return eq;
}

static void
invert_key(uint8 *dst, const uint8 *src, uint8 kb)
{
	for (uint8 k = 0; k < kb; k++)
		dst[k] = (uint8) ~src[k];
}

static bool
mark_small_if_adj(ClassItem *items, const uint32 *p2i, const SiftGranuleDesc *dir, uint32 g, uint32 nbr, uint32 min_rows)
{
	uint32		idx = p2i[g];
	const ClassItem *it = &items[idx],
			   *nb = &items[p2i[nbr]];

	if (it->rewrite || dir[g].nrows >= min_rows || !nb->rewrite ||
		(it->epoch_ok && nb->epoch_ok && it->epoch_id != nb->epoch_id))
		return false;
	items[idx].rewrite = true;
	return true;
}

static bool
init_inputs(SiftHybridCtx *hx, const SiftPartDesc *const *at, SiftPart *const *parts_in, const SiftCompactDead *deads)
{
	/* Only SEC_ROW_PACK requires full row-pack rebuild; optional legacy aux sections do not block hybrid. */
	static const uint16 forbid[] = {SEC_ROW_PACK};
	Relation	rel = hx->rel;
	int			nc = hx->spec->ncols;
	int			dom = -1;
	uint64		best_l2 = 0,
				best_any = 0;
	SiftCellKind kinds[SIFT_KEY_COLS_MAX];
	uint8		hints[SIFT_KEY_COLS_MAX];

	for (int k = 0; k < hx->spec->nsort && k < SIFT_KEY_COLS_MAX; k++)
	{
		kinds[k] = hx->spec->kinds[hx->spec->sort_cols[k]];
		hints[k] = hx->spec->hints != NULL ? hx->spec->hints[hx->spec->sort_cols[k]] : 0;
	}
	if (!sift_f2_key_spec(kinds, hints, hx->spec->sort_flags, Min(hx->spec->nsort, SIFT_KEY_COLS_MAX), &hx->km_spec))
		return false;
	hx->in = palloc0(hx->ngens * sizeof(SiftHybridIn));
	for (int i = 0; i < hx->ngens; i++)
	{
		SiftHybridIn *in = &hx->in[i];
		uint64		len;

		if (at[i]->ext_flags & SIFT_PART_EXT_REMOTE)
			return false;
		in->d = *at[i];
		in->part = parts_in[i] != NULL ? parts_in[i] : sift_compact_open_input(rel, at[i], (uint32) hx->part_id, &in->cx);
		in->part->io_mode = SIFT_IOS_MAINT_SEQ;
		if ((in->part->hdr.flags & SIFT_PART_FLAG_UNKEYED) || in->part->hdr.ncols != nc ||
			sift_f2_part_key_sig(rel, in->part) != sift_f2_spec_key_sig(hx->spec))
			return false;
		for (int f = 0; f < lengthof(forbid); f++)
			if (sift_part_section(in->part, forbid[f]) != NULL)
				in->force_rewrite = true;
		in->dir = sift_part_granule_dir(rel, in->part);
		in->ngranules = in->part->hdr.ngranules;
		in->grows = palloc(Max(in->ngranules, 1) * sizeof(uint16));
		for (uint32 g = 0; g < in->ngranules; g++)
			in->grows[g] = in->dir[g].nrows;
		in->dead = deads[i];
		in->km_blob = sift_part_read_section(rel, in->part, SEC_KEY_MARKS, &in->km_len);
		in->km_ok = in->km_blob != NULL && sift_key_marks_open(in->km_blob, in->km_len, &hx->km_spec, in->ngranules, &in->km) == NULL && in->km.has_hi;
		in->zones = sift_part_read_section(rel, in->part, SEC_ZONES, &len);
		in->tix = sift_part_read_section(rel, in->part, SEC_TID_INDEX, &len);
		in->tid_end = sift_part_read_section(rel, in->part, SEC_TID_OFFSETS, &len);
		in->pp = sift_preagg_part_open(rel, in->part);
		in->pa_blob = in->pp != NULL ? sift_part_read_section(rel, in->part, SEC_PREAGG, &in->pa_len) : NULL;
		in->cs_blob = sift_part_read_section(rel, in->part, SEC_COL_STATS, &in->cs_len);
		in->skip_blob = sift_part_read_section(rel, in->part, SEC_SKIP_INDEX, &in->skip_len);
		in->rz = sift_range_zone_read(rel, in->part, &in->nrz);
		in->excs = sift_part_read_section(rel, in->part, SEC_VARIANT_EXC, &len);
		in->nexcs = in->excs != NULL ? (int) (len / sizeof(SiftVariantExcSummary)) : 0;
		in->tstride_sec = sift_part_read_section(rel, in->part, SEC_GRANULE_TSTRIDE, &in->tstride_len);
		hx->has_tstride |= in->tstride_sec != NULL;
		hx->any_tid_hash |= sift_part_section(in->part, SEC_TID_HASH) != NULL;
		if (!in->force_rewrite && (!hx->spec->preagg || in->pp != NULL))
		{
			if (at[i]->level >= SIFT_MAX_PART_LEVEL && at[i]->nrows > best_l2)
				best_l2 = at[i]->nrows, dom = i;
			if (at[i]->nrows > best_any && best_l2 == 0)
				best_any = at[i]->nrows, dom = i;
		}
	}
	hx->dp.dominant = dom >= 0 ? dom : 0;
	hx->dp.nparts = hx->ngens;
	hx->dp.ncols = nc;
	if (hx->in[hx->dp.dominant].force_rewrite)
		return false;
	for (int i = 0; i < hx->ngens; i++)
		if (i != hx->dp.dominant &&
			(!same_optional_section(rel, hx->in[hx->dp.dominant].part, hx->in[i].part, SEC_SCHEMA) ||
			 !same_optional_section(rel, hx->in[hx->dp.dominant].part, hx->in[i].part, SEC_SCHEMA_DEFAULTS)))
			hx->in[i].force_rewrite = true;
	if (hx->spec->preagg)
	{
		SiftPreaggPart *pp0 = hx->in[hx->dp.dominant].pp;

		if (pp0 == NULL)
			return false;
		hx->has_preagg = true;
		hx->pa_plan.ncubes = pp0->hdr.ncubes;
		hx->pa_plan.ncols = nc;
		for (int k = 0; k < pp0->hdr.ncubes; k++)
		{
			hx->pa_plan.cube[k] = pp0->cube[k];
			if (sift_preagg_cube_declared(hx->spec->preagg_decl, &pp0->cube[k]))
				hx->pa_plan.exempt |= UINT32_C(1) << k;
		}
	}
	return true;
}

static uint32
classify_granules(SiftHybridCtx *hx, ClassItem **out_items, uint32 *out_total)
{
	int			nc = hx->spec->ncols;
	int			dom = hx->dp.dominant;
	uint32		total = 0;
	ClassItem  *items;
	uint8	   *codec_diff = palloc0((Size) hx->ngens * nc);
	bool	   *any_cdiff = palloc0(hx->ngens);
	uint8		kb = hx->km_spec.key_bytes;
	uint32	  **p2idx = palloc(hx->ngens * sizeof(uint32 *));
	uint32		n_pass = 0;
	bool		changed;

	for (int p = 0; p < hx->ngens; p++)
	{
		total += hx->in[p].ngranules;
		if (p != dom)
		{
			const SiftPartDicts *dd = sift_part_dicts(hx->rel, hx->in[dom].part),
					   *dp = sift_part_dicts(hx->rel, hx->in[p].part);

			for (int c = 0; c < nc; c++)
			{
				uint8		diff = 0;

				if (hx->spec->kinds[c] != SIFT_CELL_STR)
					continue;
				if (!part_codec_entry_matches(hx->rel, hx->in[dom].part, hx->in[p].part, c, SIFT_DICT_KIND_ZSTD) ||
					!part_codec_entry_matches(hx->rel, hx->in[dom].part, hx->in[p].part, c, SIFT_DICT_KIND_FSST))
					diff |= 1;
				if ((find_dict_entry(dd, c, SIFT_DICT_KIND_STR) != NULL) != (find_dict_entry(dp, c, SIFT_DICT_KIND_STR) != NULL))
					diff |= find_dict_entry(dd, c, SIFT_DICT_KIND_STR) != NULL ? 4 : 2;
				if (diff != 0)
				{
					codec_diff[p * nc + c] = diff;
					any_cdiff[p] = true;
				}
			}
		}
	}
	items = palloc0(Max(total, 1) * sizeof(ClassItem));
	for (int p = 0, idx = 0; p < hx->ngens; p++)
	{
		const SiftHybridIn *in = &hx->in[p];
		bool		preagg_ok = !hx->has_preagg || same_preagg_cubes(hx->in[dom].pp, in->pp);

		for (uint32 g = 0; g < in->ngranules; g++, idx++)
		{
			bool		ep_ok = true;
			bool		rew = in->force_rewrite || !in->km_ok || !preagg_ok ||
				!sift_hybrid_granule_xid_passable(hx, &in->dir[g]) ||
				granule_row_dead(&in->dead, g) ||
				in->tix == NULL || in->tid_end == NULL || in->zones == NULL ||
				(hx->has_tstride && in->tstride_sec == NULL);
			int64		ep = granule_epoch_of(hx, p, g, &ep_ok);

			if (!ep_ok)
				rew = true;
			if (!rew && any_cdiff[p] && sift_hybrid_granule_codec_bad(hx->rel, in->part, &in->dir[g], &codec_diff[p * nc], nc))
				rew = true;
			items[idx].p = (uint16) p;
			items[idx].g = g;
			items[idx].rewrite = rew;
			items[idx].epoch_ok = ep_ok;
			items[idx].epoch_id = ep;
			if (in->km_ok)
			{
				memcpy(items[idx].lo, sift_key_marks_lo(&in->km, g), kb);
				memcpy(items[idx].hi, sift_key_marks_hi(&in->km, g), kb);
			}
			else
				sift_hybrid_granule_key_bounds(hx, in, g, items[idx].lo, items[idx].hi);
		}
	}
	cmp_km_spec = &hx->km_spec;
	qsort(items, total, sizeof(ClassItem), class_item_cmp);
	for (int p = 0; p < hx->ngens; p++)
		p2idx[p] = palloc(Max(hx->in[p].ngranules, 1) * sizeof(uint32));
	for (uint32 i = 0; i < total; i++)
		p2idx[items[i].p][items[i].g] = i;

	{
		uint32	   *active = palloc(Max(total, 1) * sizeof(uint32));
		SiftHybDirtyMap dm = {0};

		do
		{
			int			nact = 0;

			sift_hyb_dirty_reset(&dm);
			changed = false;
			for (uint32 i = 0; i < total; i++)
			{
				ClassItem  *cur = &items[i];
				int			keep = 0;

				for (int a = 0; a < nact; a++)
				{
					ClassItem  *act = &items[active[a]];

					if (act->rewrite)
					{
						sift_hyb_dirty_add(&dm, act->epoch_ok, act->epoch_id, act->hi, kb);
						continue;
					}
					if (memcmp(act->hi, cur->lo, kb) < 0)
						continue;
					if ((cur->rewrite && (!cur->epoch_ok || act->epoch_id == cur->epoch_id)) ||
						(!cur->rewrite && act->p != cur->p && act->epoch_id == cur->epoch_id))
					{
						act->rewrite = true;
						if (!cur->rewrite)
							cur->rewrite = true;
						sift_hyb_dirty_add(&dm, act->epoch_ok, act->epoch_id, act->hi, kb);
						changed = true;
						continue;
					}
					active[keep++] = active[a];
				}
				nact = keep;
				if (!cur->rewrite && cur->epoch_ok && sift_hyb_dirty_overlaps(&dm, cur->epoch_id, cur->lo, kb))
				{
					cur->rewrite = true;
					changed = true;
				}
				if (cur->rewrite)
					sift_hyb_dirty_add(&dm, cur->epoch_ok, cur->epoch_id, cur->hi, kb);
				else
					active[nact++] = i;
			}
			sift_hyb_dirty_reset(&dm);
			for (uint32 i = total; i-- > 0;)
			{
				ClassItem  *cur = &items[i];
				uint8		inv[SIFT_KEY_BYTES_MAX];

				if (!cur->rewrite && cur->epoch_ok)
				{
					invert_key(inv, cur->hi, kb);
					if (sift_hyb_dirty_overlaps(&dm, cur->epoch_id, inv, kb))
					{
						cur->rewrite = true;
						changed = true;
					}
				}
				if (cur->rewrite)
				{
					invert_key(inv, cur->lo, kb);
					sift_hyb_dirty_add(&dm, cur->epoch_ok, cur->epoch_id, inv, kb);
				}
			}
			for (int p = 0; p < hx->ngens; p++)
			{
				uint32		ng = hx->in[p].ngranules,
							min_rows = hx->in[p].part->hdr.granule_rows / 4;

				for (uint32 g = 1; g < ng; g++)
					changed |= mark_small_if_adj(items, p2idx[p], hx->in[p].dir, g, g - 1, min_rows);
				for (uint32 g = ng; g > 1; g--)
					changed |= mark_small_if_adj(items, p2idx[p], hx->in[p].dir, g - 2, g - 1, min_rows);
			}
		} while (changed);
		pfree(active);
	}
	for (uint32 i = 0; i < total; i++)
		n_pass += !items[i].rewrite;
	for (int p = 0; p < hx->ngens; p++)
		pfree(p2idx[p]);
	pfree(p2idx);
	pfree(codec_diff);
	pfree(any_cdiff);
	*out_items = items;
	*out_total = total;
	return n_pass;
}

typedef struct HybRowFilter
{
	DeadBits	dead;
	uint32		granule;
	SiftXidHorizonCache *hc;
	SiftCompactResult *res;
} HybRowFilter;

static bool
hyb_row_drops(SiftRowBuf *one, int r, void *arg)
{
	HybRowFilter *f = arg;
	TransactionId xmin = one->xmin[r];

	f->res->rows_in++;
	if (sift_compact_bits_dead(f->dead, f->granule, (uint16) r))
	{
		f->res->dead_dropped++;
		return true;
	}
	if (!TransactionIdIsNormal(xmin))
	{
		one->subxid[r] = 0;
		return false;
	}
	switch (sift_xid_horizon_status(f->hc, xmin))
	{
		case SIFT_H_ABORTED:
			f->res->aborted_dropped++;
			return true;
		case SIFT_H_COMMITTED_OLD:
			f->res->stripped = sift_fxid_max(f->res->stripped, sift_xid_fxid_at(f->hc->next, xmin));
			f->res->frozen++;
			one->xmin[r] = FrozenTransactionId;
			one->cmin[r] = 0;
			one->subxid[r] = 0;
			return false;
		default:
			one->subxid[r] = 0;
			return false;
	}
}

static bool
decode_rewrites(SiftHybridCtx *hx, const ClassItem *items, uint32 total, SiftCompactResult *res, SiftHybEpochs *he)
{
	MemoryContext gcx = sift_mem_allocset_create(CurrentMemoryContext, "sift hybrid rewrite");
	uint64		seen = 0;
	int			row_cap = sift_rowbuf_row_cap();
	uint32		elem_cap = sift_rowbuf_elem_cap();

	for (uint32 i = 0; i < total; i++)
	{
		const ClassItem *it = &items[i];
		const SiftHybridIn *in;
		const SiftGranuleDesc *gd;
		MemoryContext old;
		char	   *rec;
		SiftGranuleView v;
		SiftRowVer *vers;
		SiftRowBuf *one;
		HybRowFilter rf;

		if (!it->rewrite)
			continue;
		if ((++seen & 3) == 0 && sift_mem_used(hx->mem) >= (hx->mem->budget * 3) / 4)
		{
			MemoryContextDelete(gcx);
			return false;
		}
		in = &hx->in[it->p];
		gd = &in->dir[it->g];
		sift_vacuum_delay_point();
		sift_f2_pace_pay();
		old = MemoryContextSwitchTo(gcx);
		/* check-memory: allow one granule of an input part being rewritten */
		rec = MemoryContextAllocHuge(CurrentMemoryContext, gd->data_len);
		sift_part_read_granule_into(hx->rel, in->part, it->g, NULL, gd, rec);
		v = sift_granule_open_part(hx->rel, in->part, rec, gd->data_len, gd);
		vers = sift_part_read_vers(hx->rel, in->part, in->dir, it->g);
		one = sift_rowbuf_new(hx->spec);
		sift_rowbuf_add_granule(one, &v, vers, hx->spec, NULL);
		MemoryContextSwitchTo(old);
		rf = (HybRowFilter) {.dead = in->dead.settled,.granule = it->g,.hc = hx->hc,.res = res};
		(void) sift_rowbuf_drop_if(one, hyb_row_drops, &rf);
		for (int r = 0; r < one->n; r++)
		{
			int64		ep = hx->split ? sift_epoch_of_row(hx->cut, hx->spec, one, r) : 0;
			int			eidx = sift_hyb_epochs_ensure(he, ep);
			SiftRowBuf *dst;

			if (he->items[eidx].rb == NULL)
				he->items[eidx].rb = sift_rowbuf_new(hx->spec);
			he->items[eidx].has_rew = true;
			dst = he->items[eidx].rb;
			{
				bool		over = dst->n >= row_cap || dst->mem_bytes >= hx->mem->budget / 2;

				for (int gi = 0; gi < dst->ngroups && !over; gi++)
				{
					int			gcol = dst->groups[gi];

					over = (uint64) dst->nelem[gcol] + (one->estart[gcol][r + 1] - one->estart[gcol][r]) > elem_cap;
				}
				if (over)
				{
					sift_rowbuf_free(one);
					MemoryContextDelete(gcx);
					return false;
				}
			}
			sift_rowbuf_copy_row(dst, one, r, one->xmin[r], one->cmin[r], 0);
		}
		sift_rowbuf_free(one);
		MemoryContextReset(gcx);
	}
	MemoryContextDelete(gcx);
	if (sift_mem_used(hx->mem) >= (hx->mem->budget * 3) / 4)
		return false;
	for (int e = 0; e < he->nbuckets; e++)
		if (he->items[e].rb != NULL && he->items[e].rb->n > 0)
		{
			sift_rowbuf_sort(he->items[e].rb, hx->spec);
			sift_rowbuf_cluster(he->items[e].rb, hx->spec, SIFT_TIER_COLD_L2);
		}
	return true;
}

static SiftHybridOutGran *
grow_out_grans(SiftHybridOutGran *out, uint32 *cap, uint32 ng)
{
	if (ng < *cap)
		return out;
	*cap *= 2;
	/* check-memory: allow output granule descriptors bounded by one partition's compaction */
	return repalloc_huge(out, (Size) *cap * sizeof(SiftHybridOutGran));
}

static SiftHybridOutGran *
interleave_side(SiftHybridCtx *hx, const ClassItem *items, uint32 total, SiftRowBuf *rb, int64 epoch_id,
				SiftCompactResult *res, uint32 *ng_out)
{
	uint32		cap = 64,
				ng = 0;
	/* check-memory: allow output granule descriptors bounded by one partition's compaction */
	SiftHybridOutGran *out = MemoryContextAllocHuge(CurrentMemoryContext, cap * sizeof(SiftHybridOutGran));
	int			rpos = 0,
				rn = rb != NULL ? rb->n : 0;
	SiftColIn  *cols = rb != NULL && rn > 0 ? palloc(Max(hx->spec->ncols, 1) * sizeof(SiftColIn)) : NULL;
	SiftRows	rows = rb != NULL && rn > 0 ? sift_rowbuf_rows(rb, cols, hx->spec) : (SiftRows) {0};
	uint8		kb = hx->km_spec.key_bytes;

	for (uint32 i = 0; i < total; i++)
	{
		const ClassItem *it = &items[i];

		if (it->rewrite || it->epoch_id != epoch_id)
			continue;
		while (rpos < rn)
		{
			uint8		rk[SIFT_KEY_BYTES_MAX];
			int			rto,
						step;

			sift_hybrid_row_key_bytes(hx, rb, rpos, rk, NULL);
			if (memcmp(rk, it->lo, kb) >= 0)
				break;
			rto = rpos + 1;
			while (rto < rn)
			{
				sift_hybrid_row_key_bytes(hx, rb, rto, rk, NULL);
				if (memcmp(rk, it->lo, kb) >= 0)
					break;
				rto++;
			}
			while (rpos < rto)
			{
				rows.nrows = rto;
				step = sift_rows_granule_len(&rows, rpos);
				out = grow_out_grans(out, &cap, ng);
				sift_hybrid_encode_slice(hx, rb, rpos, rpos + step, epoch_id, &out[ng++]);
				rpos += step;
			}
		}
		out = grow_out_grans(out, &cap, ng);
		{
			const SiftHybridIn *in = &hx->in[it->p];
			SiftHybridOutGran *og = &out[ng++];

			memset(og, 0, sizeof(*og));
			og->is_pass = true;
			og->src_part = it->p;
			og->src_g = it->g;
			og->epoch_id = epoch_id;
			og->gd = in->dir[it->g];
			sift_hybrid_pass_freeze_gd(hx, &og->gd, res);
			og->tix = in->tix[it->g];
			memcpy(og->key_lo, it->lo, kb);
			memcpy(og->key_hi, it->hi, kb);
			og->remapped = sift_hybrid_remap_pass_granule(hx, it->p, it->g, &og->gd, &og->tid_end, NULL, NULL);
			if (!og->remapped)
				og->tid_end = in->tid_end[it->g];
			res->rows_in += og->gd.nrows;
			res->granules_copied++;
		}
	}
	while (rpos < rn)
	{
		int			step;

		rows.nrows = rn;
		step = sift_rows_granule_len(&rows, rpos);
		out = grow_out_grans(out, &cap, ng);
		sift_hybrid_encode_slice(hx, rb, rpos, rpos + step, epoch_id, &out[ng++]);
		rpos += step;
	}
	if (cols != NULL)
		pfree(cols);
	*ng_out = ng;
	return out;
}

bool
sift_compact_hybrid_write(Relation rel, uint64 part_id, const SiftPartDesc *const *at, SiftPart *const *parts_in,
						  const SiftColRemap *const *remaps, const SiftCompactDead *deads, int ngens,
						  const SiftPartSpec *spec, const SiftCompactCut *cut, bool bounds_hold,
						  SiftXidHorizonCache *hc, uint64 slack, SiftMemTracker *mem,
						  SiftCompactResult *res, SiftExtent **rel_ext, int *nrel,
						  SiftPartDesc **out, int *nout)
{
	bool		split = sift_epoch_cut_splits(cut, spec);
	uint16		max_lvl = 0;
	MemoryContext hcx,
				old;
	SiftHybridCtx hx = {.rel = rel,.part_id = part_id,.spec = spec,.cut = cut,.split = split,.bounds_hold = bounds_hold,.hc = hc,.mem = mem,.slack = slack,.ngens = ngens};
	ClassItem  *items = NULL;
	uint32		total_g = 0,
				n_pass;
	SiftHybEpochs he;
	SiftPartDesc *outs;
	int			out_cnt = 0;

	bool	   *part_has_pass;
	bool		dom_has_pass = false;
	SiftCompactResult hres = {.nparts_in = res->nparts_in};

	if (ngens < 1 || spec->nsort == 0 || spec->kll != NULL || (split && !bounds_hold))
		return false;
	for (int i = 0; i < ngens; i++)
	{
		if (remaps != NULL && remaps[i] != NULL)
			return false;
		max_lvl = Max(max_lvl, at[i]->level);
	}
	if (max_lvl + 1 < SIFT_MAX_PART_LEVEL)
		return false;
	hcx = sift_mem_allocset_create(CurrentMemoryContext, "sift compact hybrid");
	old = MemoryContextSwitchTo(hcx);
	if (!init_inputs(&hx, at, parts_in, deads) || (n_pass = classify_granules(&hx, &items, &total_g)) == 0)
	{
		MemoryContextSwitchTo(old);
		MemoryContextDelete(hcx);
		return false;
	}
	(void) n_pass;
	part_has_pass = palloc0(Max(ngens, 1));
	sift_hyb_epochs_init(&he);
	for (uint32 i = 0; i < total_g; i++)
		if (!items[i].rewrite)
		{
			int			eidx = sift_hyb_epochs_ensure(&he, items[i].epoch_id);

			he.items[eidx].has_pass = true;
			part_has_pass[items[i].p] = true;
			if (items[i].p == hx.dp.dominant)
				dom_has_pass = true;
		}
	{
		SiftRowBuf *tmp_rb = sift_rowbuf_new(spec);
		SiftColIn  *tmp_c = palloc(Max(spec->ncols, 1) * sizeof(SiftColIn));
		SiftRows	tmp_r = sift_rowbuf_rows(tmp_rb, tmp_c, spec);

		hx.range_types = sift_range_zone_types(rel, &tmp_r);
		sift_rowbuf_free(tmp_rb);
		pfree(tmp_c);
	}
	if (!decode_rewrites(&hx, items, total_g, &hres, &he) || !sift_hybrid_build_dict_plan(&hx, &he, dom_has_pass, part_has_pass))
	{
		for (int e = 0; e < he.nbuckets; e++)
			if (he.items[e].rb != NULL)
				sift_rowbuf_free(he.items[e].rb);
		MemoryContextSwitchTo(old);
		MemoryContextDelete(hcx);
		return false;
	}
	hx.out_cx = old;
	hx.out_cap = Max(he.nbuckets, 1) * 4;
	outs = MemoryContextAlloc(old, (Size) hx.out_cap * sizeof(SiftPartDesc));
	for (int e = 0; e < he.nbuckets; e++)
	{
		uint32		ng_s = 0;
		SiftHybridOutGran *grans = interleave_side(&hx, items, total_g, he.items[e].rb, he.items[e].epoch_id, &hres, &ng_s);

		if (ng_s > 0)
			sift_hybrid_emit_side(&hx, grans, ng_s, he.items[e].epoch_id, &hres, &outs, &out_cnt);
		if (he.items[e].rb != NULL)
			sift_rowbuf_free(he.items[e].rb);
		he.items[e].rb = NULL;
	}
	for (int i = 0; i < ngens; i++)
	{
		MemoryContextSwitchTo(old);
		sift_compact_release_part(hx.in[i].part, rel_ext, nrel);
		hres.stripped = sift_fxid_max(hres.stripped, deads[i].stripped);
		MemoryContextSwitchTo(hcx);
	}
	if (hx.dp.codecs != NULL)
		sift_part_codecs_free(hx.dp.codecs);
	{
		Size		freed = MemoryContextMemAllocated(hcx, true);

		MemoryContextSwitchTo(old);
		MemoryContextDelete(hcx);
		sift_mem_release_os(freed);
	}
	*res = hres;
	*out = outs;
	*nout = out_cnt;
	return true;
}
