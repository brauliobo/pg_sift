/*
 * col/f2/store/scan_filter.c - Stage 1 (zones, SEC_SKIP_INDEX, SEC_POINT) and Stage 2 (SiftLazyFilter / compressed-chunk PREWHERE) for sift_table scans (col/f2/store/scan_int.h).
 */
#include "postgres.h"
#include "col/f2/pred/prior.h"

#include "portability/instr_time.h"
#include "port/pg_bitutils.h"
#include "utils/memutils.h"

#include "agg/kern/kern.h"
#include "col/f2/key_sig.h"
#include "col/f2/marks.h"
#include "col/f2/part/pin_scan.h"
#include "col/f2/store/scan_int.h"
#include "col/shred/dyn.h"
#include "core/page.h"

typedef struct StoreGranFilter
{
	SiftStorePart *p;
	SiftF2GranuleBuf *gb;
	instr_time	t0;
} StoreGranFilter;

void
sift_store_partition_dirty(const SiftPartTailView *tv, bool dirty[SIFT_MANIFEST_TIME_COLS])
{
	if (!tv->has_col_delta)
		return;
	dirty[0] = (tv->col_delta.flags & SIFT_CDLA_DIRTY_TIME0) != 0;
	dirty[1] = (tv->col_delta.flags & SIFT_CDLA_DIRTY_TIME1) != 0;
}

bool
sift_store_partition_in_window(const SiftStoreScan *s, const SiftPartTailView *tv, const SiftPartitionEntry *e, const bool dirty[SIFT_MANIFEST_TIME_COLS])
{
	const bool	slab_ok = sift_f2_l0_bounds_wanted(tv, &s->ks, &s->tw, sift_f2_spec_key_sig(&s->store->spec));

	for (int k = 0; k < SIFT_MANIFEST_TIME_COLS; k++)
	{
		SiftStoreTimeWindow w = {.use = s->tw.use[k],.lo = s->tw.lo[k],.hi = s->tw.hi[k]};
		if (!sift_store_time_may_hold(&w, true, e->time_min[k], e->time_max[k], dirty[k]) && !slab_ok)
			return false;
	}
	return sift_f2_entry_overlaps(e, &s->ks);
}

static uint64
store_gf_load_cols(void *ctx, uint32 g, const int *cols, int ncols)
{
	StoreGranFilter *gf = ctx;
	const SiftPartRead *r = gf->p->r;
	int			chunk;
	int		   *chunks = ncols == 1 ? &chunk : palloc(Max(ncols, 1) * sizeof(int));
	int			nc = 0;
	uint64		bytes;

	for (int i = 0; i < ncols; i++)
	{
		int			pcol = r->phys != NULL ? r->phys[cols[i]] : cols[i];

		if (pcol >= 0)
			chunks[nc++] = pcol + 1;
	}
	bytes = sift_f2_gbuf_ensure_chunks(gf->p->s->o->rel, gf->gb, chunks, nc);
	if (chunks != &chunk)
		pfree(chunks);
	return bytes;
}

static bool
store_gf_load_whole(void *ctx, uint32 g, bool dense, uint64 *bytes)
{
	StoreGranFilter *gf = ctx;
	const SiftPartRead *r = gf->p->r;
	const SiftStoreScan *s = gf->p->s;
	const SiftGranuleHeader *h = gf->gb->view.hdr;
	uint64		first = UINT64_MAX,
				last = 0;
	int		   *want = palloc(Max(s->o->npreds, 1) * sizeof(int));
	int			nw = 0;

	for (int k = 0; k < s->o->npreds; k++)
	{
		int			pcol = r->phys_preds[k].col;
		int			c;
		const SiftChunkRef *ref;
		uint64		end;
		uint32		from;

		if (r->decided[k] || r->exceptions[k] || !r->cf_ok[k] || pcol < 0)
			continue;
		c = pcol + 1;
		if (gf->gb->chunk_slices != NULL && gf->gb->chunk_slices[c] != NULL)
			continue;
		ref = &h->chunks[c];
		end = (uint64) ref->off + ref->len;
		from = Max(ref->off, gf->gb->prefix_len);
		want[nw++] = c;
		if (from < end)
		{
			first = Min(first, SIFT_PAYLOAD_PAGE(gf->gb->gran_base + from));
			last = Max(last, SIFT_PAYLOAD_PAGE(gf->gb->gran_base + end - 1));
		}
	}
	if (nw <= 1 || (!dense && first != UINT64_MAX && last - first > 1))
	{
		pfree(want);
		return false;
	}
	*bytes = sift_f2_gbuf_ensure_chunks(s->o->rel, gf->gb, want, nw);
	pfree(want);
	return true;
}

static bool
store_gf_runnable(void *ctx, uint32 g, int slot)
{
	const SiftPartRead *r = ((StoreGranFilter *) ctx)->p->r;

	return !r->decided[slot] && !r->exceptions[slot] && r->cf_ok[slot];
}

static bool
store_gf_eval(void *ctx, uint32 g, int slot, uint32 nrows, uint64 *active, uint32 *nactive)
{
	StoreGranFilter *gf = ctx;
	SiftPartRead *r = gf->p->r;
	uint64		mask[SIFT_CFILT_WORDS + 2];
	uint64		recheck[SIFT_CFILT_WORDS + 2];
	bool		has_recheck = false;
	SiftCfiltResult res = sift_granule_filter_compressed_live_ex(&gf->gb->view, &r->cf[slot], active, mask, recheck, &has_recheck);

	if (res == SIFT_CFILT_UNSUPPORTED)
		return false;
	if (res == SIFT_CFILT_ALL_FALSE)
	{
		memset(active, 0, sizeof(uint64) * SIFT_CFILT_WORDS);
		*nactive = 0;
		r->decided[slot] = true;
	}
	else if (res == SIFT_CFILT_BITS)
	{
		if (has_recheck)
		{
			uint64		any_rc = 0;
			uint32		nw = (nrows + 63) / 64;

			for (uint32 w = 0; w < nw; w++)
				mask[w] |= recheck[w];
			*nactive = sift_aggk->mask_and_gran(active, active, mask, (uint16) nrows);
			for (uint32 w = 0; w < nw; w++)
				any_rc |= active[w] & recheck[w];
			r->decided[slot] = (*nactive == 0 || any_rc == 0);
		}
		else
		{
			*nactive = sift_aggk->mask_and_gran(active, active, mask, (uint16) nrows);
			r->decided[slot] = true;
		}
	}
	else
		r->decided[slot] = true;
	return true;
}

static double
store_gf_now_ns(void *ctx)
{
	StoreGranFilter *gf = ctx;
	instr_time	t;

	INSTR_TIME_SET_CURRENT(t);
	INSTR_TIME_SUBTRACT(t, gf->t0);
	return (double) INSTR_TIME_GET_NANOSEC(t);
}

static uint32
store_gf_chunk_len(void *ctx, uint32 g, int col)
{
	StoreGranFilter *gf = ctx;
	int			pcol = gf->p->r->phys != NULL ? gf->p->r->phys[col] : col;

	return pcol >= 0 ? gf->gb->view.hdr->chunks[pcol + 1].len : 0;
}

static const SiftLfOps store_lf_ops = {
	store_gf_load_cols, store_gf_load_whole, store_gf_eval, store_gf_now_ns, store_gf_chunk_len, store_gf_runnable
};

void
sift_store_filter_compile(SiftStoreScan *s)
{
	const SiftStoreScanOpts *o = s->o;
	const SiftColSchema *schema = s->store->schema;
	SiftConjunctInit *init;

	s->cf = MemoryContextAllocZero(s->cx, Max(o->npreds, 1) * sizeof(SiftCfiltPred));
	s->cf_ok = MemoryContextAllocZero(s->cx, Max(o->npreds, 1));
	init = palloc0(Max(o->npreds, 1) * sizeof(*init));
	for (int k = 0; k < o->npreds; k++)
	{
		const SiftColDef *d = &schema->cols[o->preds[k].col];

		s->cf_ok[k] = sift_cfilt_compile(&s->cf[k], d, &o->preds[k]);
		init[k].col = o->preds[k].col;
		sift_colop_prior(o->preds[k].op, d->store == SIFT_COLS_INT ? 0.3 : 2.0, 0.05, &init[k].pass_prior, &init[k].cpu_ns_row);
	}
	sift_lf_init(&s->lf, &store_lf_ops, NULL, init, o->npreds, false);
	pfree(init);
}

bool
sift_store_filter_part_init(SiftStorePart *p)
{
	SiftStoreScan *s = p->s;
	const SiftStoreScanOpts *o = s->o;
	const SiftColSchema *schema = s->store->schema;
	SiftPartRead *r = p->r;
	const SiftF2ColMap *map = p->pin->col_map;
	const bool	has_delta = p->has_col_delta;
	int			nexc = 0;
	const SiftVariantExcSummary *exc;
	bool	   *col_has_exc;
	bool		meets = true;
	MemoryContext old;

	r->decided = MemoryContextAllocZero(p->cx, Max(o->npreds, 1));
	r->exceptions = MemoryContextAllocZero(p->cx, Max(o->npreds, 1));
	if (o->npreds == 0)
		return true;
	old = MemoryContextSwitchTo(p->cx);
	r->phys_preds = palloc(o->npreds * sizeof(SiftColPred));
	r->cf = palloc(o->npreds * sizeof(SiftCfiltPred));
	r->cf_ok = palloc0(o->npreds);
	r->sq = palloc0(o->npreds * sizeof(SiftSkipQuery *));
	exc = sift_f2_pin_exc(o->rel, p->pin, &nexc);
	col_has_exc = palloc0(Max(p->pin->part->hdr.ncols, 1));
	for (int i = 0; i < nexc; i++)
		if (exc[i].col < p->pin->part->hdr.ncols)
			col_has_exc[exc[i].col] = true;

	for (int k = 0; k < o->npreds; k++)
	{
		const int	lcol = o->preds[k].col;
		const int	pcol = sift_cmap_direct_col(map, lcol);
		const SiftColDef *def = &schema->cols[lcol];

		r->phys_preds[k] = o->preds[k];
		r->phys_preds[k].col = pcol;
		r->cf[k] = s->cf[k];
		r->cf[k].pred = &r->phys_preds[k];
		r->cf[k].part = NULL;
		r->cf[k].fsst_part = NULL;
		r->cf_ok[k] = s->cf_ok[k] && pcol >= 0;
		if (pcol < 0)
			continue;
		if ((SIFT_COLOP_IS_EXT(o->preds[k].op) || (r->cf_ok[k] && r->cf[k].str)) && !sift_f2_undecided(def, &o->preds[k]))
		{
			const SiftPartDict *dict = sift_part_dict_load(o->rel, p->pin->part, pcol, SIFT_DICT_KIND_STR);

			if (dict != NULL)
			{
				SiftDictPredCache *dc = sift_dict_pred_prepare(&r->phys_preds[k], dict->n, dict->off, dict->bytes);

				r->cf[k].part = dc;
				meets &= dc->n_matches + dc->n_maybe > 0 || col_has_exc[pcol];
			}
			else if (r->cf_ok[k] && r->cf[k].str && (o->preds[k].op == SIFT_COLOP_EQ || o->preds[k].op == SIFT_COLOP_IN || o->preds[k].op == SIFT_COLOP_PREFIX))
			{
				const SiftPartDict *fd = sift_part_dict_load(o->rel, p->pin->part, pcol, SIFT_DICT_KIND_FSST);

				if (fd != NULL)
					r->cf[k].fsst_part = sift_fsst_pred_prepare(fd->fsst, &r->phys_preds[k]);
			}
		}
	}
	pfree(col_has_exc);
	if (!meets && !has_delta && map == NULL)
	{
		MemoryContextSwitchTo(old);
		return false;
	}
	r->skip = sift_skip_open(o->rel, p->pin->part);
	if (r->skip != NULL)
		for (int k = 0; k < o->npreds; k++)
			if (r->phys_preds[k].col >= 0)
				r->sq[k] = sift_skip_query(r->skip, &schema->cols[o->preds[k].col], &r->phys_preds[k], r->cf[k].part, &s->psets[k]);
	if (map == NULL && !has_delta && !s->replaying)
	{
		const SiftPointDir *pd = sift_f2_pin_point(o->rel, p->pin);

		if (pd != NULL && sift_point_dir_cands(o->rel, p->pin->part, pd, schema, o->preds, o->npreds, p->cx, &r->cands))
			r->has_cands = true;
	}
	if (s->lf.af.granules_seen == 0 && map == NULL)
		sift_f2_seed_filter(o->rel, p->pin->part, p->d, o->preds, o->npreds, &s->lf.af);
	MemoryContextSwitchTo(old);
	return true;
}

static bool
granule_attr_patched(const SiftStorePart *p, uint32 g, const SiftColDeltaGranMap *patches, bool all_patched, uint64 attrs)
{
	if (all_patched)
		return true;
	return patches != NULL && (patches->attnum_bloom & attrs) != 0;
}

static bool
dyn_granules_aligned(const SiftPart *part, const SiftGranuleDesc *gdir, const SiftDynPart *dp)
{
	SiftDynStats st = sift_dyn_part_stats(dp);
	uint32		g0;

	if (st.ngranules == 0 || st.ngranules != part->hdr.ngranules || st.nrows != part->hdr.nrows)
		return false;
	if (st.ngranules == 1)
		return true;
	g0 = gdir[0].nrows;
	if (g0 == 0 || (uint64) (st.ngranules - 1) * g0 >= st.nrows || (uint64) st.ngranules * g0 < st.nrows)
		return false;
	for (uint32 i = 1; i + 1 < st.ngranules; i++)
		if (gdir[i].nrows != g0)
			return false;
	return gdir[st.ngranules - 1].nrows <= g0;
}

static bool
dyn_legacy_att_safe(Relation rel, AttrNumber attno)
{
	TupleDesc	td = RelationGetDescr(rel);
	int			njsonb = 0;

	for (int a = 1; a <= td->natts; a++)
	{
		Form_pg_attribute att = TupleDescAttr(td, a - 1);

		if (att->attisdropped)
		{
			if (a < attno)
				return false;
			continue;
		}
		if (att->atttypid == JSONBOID)
			njsonb++;
	}
	return njsonb == 1;
}

static SiftStorePrune
dyn_prune_granule(const SiftStorePart *p, uint32 g, const SiftColDeltaGranMap *patches, bool all_patched)
{
	const SiftStoreScanOpts *o = p->s->o;
	const SiftDynPart *dp;
	int16		dp_att;

	if (o->ndyn_preds <= 0 || (p->pin->part->hdr.fmt21_flags & SIFT_PART_F21_DYN_JSONB) == 0)
		return SIFT_STORE_PRUNE_KEEP;
	dp = sift_f2_pin_dyn(o->rel, p->pin);
	if (dp == NULL || !dyn_granules_aligned(p->pin->part, p->pin->gdir, dp))
		return SIFT_STORE_PRUNE_KEEP;
	dp_att = sift_dyn_part_attno(dp);
	for (int i = 0; i < o->ndyn_preds; i++)
	{
		const SiftDynPred *d = &o->dyn_preds[i];
		int			sc;
		const SiftDynZone *z;

		if (dp_att > 0)
		{
			if (d->attno != dp_att)
				continue;
		}
		else if (!dyn_legacy_att_safe(o->rel, d->attno))
			continue;
		if (granule_attr_patched(p, g, patches, all_patched, sift_cd_att_bit(d->attno)))
			continue;
		sc = sift_dyn_find_subcol(dp, d->key, d->klen);
		if (sc < 0)
			continue;
		z = sift_dyn_subcol_zone(dp, sc, g);
		if (z == NULL)
			continue;
		if (d->kind == SIFT_DYNP_STR_EQ)
		{
			const uint16 str_only = SIFT_DYN_TAG_BIT(SIFT_DYN_ABSENT) | SIFT_DYN_TAG_BIT(SIFT_DYN_NULL) |
				SIFT_DYN_TAG_BIT(SIFT_DYN_STRING) | SIFT_DYN_TAG_BIT(SIFT_DYN_BLOB);

			if ((d->unambig_str || (z->type_mask & ~str_only) == 0) &&
				!sift_dyn_skip_may_match_str(z, d->str, d->slen))
				return SIFT_STORE_PRUNE_SKIP;
		}
		else
		{
			const uint16 int_only = SIFT_DYN_TAG_BIT(SIFT_DYN_ABSENT) | SIFT_DYN_TAG_BIT(SIFT_DYN_NULL) |
				SIFT_DYN_TAG_BIT(SIFT_DYN_INT64);

			if ((z->flags & SIFT_DYN_Z_HAS_FLOAT) != 0)
				continue;
			if (!(d->guarded_num || (z->type_mask & ~int_only) == 0))
				continue;
			if (!sift_dyn_zone_may_match_i64(z, d->lo, d->hi))
				return SIFT_STORE_PRUNE_ZONE;
			if (d->kind == SIFT_DYNP_I64_EQ && !sift_dyn_skip_may_match_i64(z, d->lo))
				return SIFT_STORE_PRUNE_SKIP;
		}
	}
	return SIFT_STORE_PRUNE_KEEP;
}

SiftStorePrune
sift_store_granule_prune(SiftStorePart *p, uint32 g, bool count_stats, bool *out_decided, bool *out_exceptions)
{
	const SiftStoreScan *s = p->s;
	const SiftStoreScanOpts *o = s->o;
	const SiftPartRead *r = p->r;
	const SiftColSchema *schema = s->store->schema;
	const uint32 nrows = p->pin->gdir[g].nrows;
	const SiftColDeltaGranMap *patches;
	const bool	all_patched = s->delta == NULL && p->has_col_delta;
	int			nexc = 0;
	const SiftVariantExcSummary *exc;
	bool		local_dec[64];
	bool		local_exc[64];
	bool	   *dec = out_decided != NULL ? out_decided : (o->npreds <= 64 ? local_dec : palloc0(o->npreds));
	bool	   *excf = out_exceptions != NULL ? out_exceptions : (o->npreds <= 64 ? local_exc : palloc0(o->npreds));
	SiftStorePrune res = SIFT_STORE_PRUNE_KEEP;

	if (r->has_cands && sift_point_cands_next(&r->cands, g) != g)
	{
		res = SIFT_STORE_PRUNE_SILENT;
		goto done;
	}
	if (o->npreds == 0 && o->nzones == 0 && o->ndyn_preds == 0)
		goto done;
	if (o->npreds > 0)
	{
		memset(dec, 0, o->npreds);
		memset(excf, 0, o->npreds);
	}
	patches = s->delta != NULL ? sift_col_delta_scan_granule(s->delta, p->e, p->pin, g) : NULL;
	exc = sift_f2_pin_exc(o->rel, p->pin, &nexc);
	for (int k = 0; k < o->npreds; k++)
	{
		const int	lcol = o->preds[k].col;
		const int	pcol = r->phys_preds[k].col;
		const bool	col_patched = granule_attr_patched(p, g, patches, all_patched, sift_cd_att_bit(s->store->leaf_attno[lcol]));
		const bool	has_exc = pcol < 0 || sift_f2_exc_has(exc, nexc, g, pcol);
		const SiftZone *zones;

		excf[k] = col_patched || has_exc;
		if (pcol < 0 || col_patched)
			continue;
		zones = sift_f2_pin_zones(o->rel, p->pin, pcol);
		if (zones != NULL)
		{
			ZoneVerdict zv = sift_f2_zone_verdict(&schema->cols[lcol], &o->preds[k], &zones[g], nrows, has_exc, &s->psets[k]);

			if (zv == Z_NONE)
			{
				res = SIFT_STORE_PRUNE_ZONE;
				goto done;
			}
			dec[k] = zv == Z_ALL;
		}
	}
	if (o->nzones > 0 && !all_patched && patches == NULL)
		for (int i = 0; i < o->nzones; i++)
			if (!sift_f2_zone_admits(o->rel, schema, p->pin, &o->zones[i], g, nrows, exc, nexc, r->phys))
			{
				res = SIFT_STORE_PRUNE_ZONE;
				goto done;
			}
	if (r->skip != NULL)
		for (int k = 0; k < o->npreds; k++)
		{
			const int	pcol = r->phys_preds[k].col;
			const SiftZone *zones;
			SiftSkipVerdict sv;

			if (r->sq[k] == NULL || dec[k] || excf[k] || pcol < 0)
				continue;
			SiftSkipKind sk = 0;

			zones = sift_f2_pin_zones(o->rel, p->pin, pcol);
			sv = sift_skip_probe_kind(o->rel, p->pin->part, r->skip, r->sq[k], g, zones != NULL && zones[g].nnull == 0, &sk);
			if (sv == SIFT_SKIP_PRUNE)
			{
				res = sift_skip_kind_is_bloom(sk) ? SIFT_STORE_PRUNE_BLOOM : SIFT_STORE_PRUNE_SKIP;
				goto done;
			}
			if (sv == SIFT_SKIP_ALL_MATCH)
				dec[k] = true;
		}
	if (o->ndyn_preds > 0)
	{
		SiftStorePrune dpr = dyn_prune_granule(p, g, patches, all_patched);

		if (dpr != SIFT_STORE_PRUNE_KEEP)
			res = dpr;
	}
done:
	if (out_decided == NULL && dec != local_dec)
		pfree(dec);
	if (out_exceptions == NULL && excf != local_exc)
		pfree(excf);
	if (count_stats && o->grans != NULL && !s->replaying)
	{
		if (res == SIFT_STORE_PRUNE_ZONE)
			o->grans->pruned_zone++;
		else if (res == SIFT_STORE_PRUNE_BLOOM)
			o->grans->pruned_bloom++;
		else if (res == SIFT_STORE_PRUNE_SKIP)
			o->grans->pruned_skip++;
	}
	return res;
}

uint32
sift_store_filter_chunks(SiftStorePart *p, uint32 g, uint64 *active)
{
	StoreGranFilter gf = {.p = p,.gb = p->r->gb};

	INSTR_TIME_SET_CURRENT(gf.t0);
	p->s->lf.ctx = &gf;
	return sift_lf_granule(&p->s->lf, g, p->r->gb->nrows, active).n_active;
}

/* True when a query with non-filter payload columns has an equality/IN/LIKE predicate likely to drop granules (avoid prefetching payload columns before PREWHERE runs). */
bool
sift_store_pred_likely_selective(const SiftStorePart *p)
{
	const SiftStoreScanOpts *o = p->s->o;

	if (!p->r->has_out_only || o->npreds == 0)
		return false;
	for (int k = 0; k < o->npreds; k++)
	{
		SiftColOp	op = o->preds[k].op;

		if (op == SIFT_COLOP_EQ || op == SIFT_COLOP_IN || op == SIFT_COLOP_PREFIX ||
			op == SIFT_COLOP_CONTAINS || op == SIFT_COLOP_SUFFIX || op == SIFT_COLOP_ICONTAINS)
			return true;
	}
	return false;
}

int
sift_store_extract_sparse_rows(const uint64 *mask, uint32 live, int n, uint16 *rows)
{
	int			m = 0;

	if (live == 0 || live * 4 >= (uint32) n || live > SIFT_POINT_ROWS_MAX)
		return 0;
	for (int from = 0; from < n; from += SIFT_VEC_LEN)
	{
		uint16		k = sift_aggk->mask_to_sel16(rows + m, mask + from / 64, (uint16) Min(SIFT_VEC_LEN, n - from));

		if (from > 0)
			for (uint16 i = 0; i < k; i++)
				rows[m + i] += (uint16) from;
		m += k;
	}
	return m;
}

bool
sift_store_init_point_cands(SiftStorePart *p, int n, uint64 *candidates)
{
	SiftPartRead *r = p->r;
	const SiftStoreScan *s = p->s;
	uint16		pt_rows[SIFT_POINT_ROWS_MAX];
	int			ncand;

	memset(candidates, 0, sizeof(uint64) * SIFT_DV_MASK_WORDS);
	if (r->has_cands)
	{
		ncand = sift_point_cands_rows(&r->cands, r->gb->granule_id, pt_rows, SIFT_POINT_ROWS_MAX);
		if (ncand == 0)
			return false;
		if (ncand > 0)
		{
			const int	chunk = r->cands.pred->col + 1;

			(void) sift_f2_gbuf_ensure_chunks(s->o->rel, r->gb, &chunk, 1);
			ncand = sift_point_cands_verify(&r->cands, &r->gb->view, pt_rows, ncand);
			r->decided[r->cands.pred_idx] = true;
			if (s->o->grans != NULL && !s->replaying)
				s->o->grans->point_rows += ncand;
			if (ncand == 0)
				return false;
			for (int i = 0; i < ncand; i++)
				candidates[pt_rows[i] >> 6] |= UINT64CONST(1) << (pt_rows[i] & 63);
			return true;
		}
	}
	for (int w = 0; w * 64 < n; w++)
		candidates[w] = ~UINT64CONST(0) >> (64 - Min(n - w * 64, 64));
	return true;
}

void
sift_store_filter_deferred_pdel(SiftStorePart *p, int n, bool is_table)
{
	const SiftStoreScan *s = p->s;
	SiftPartRead *r = p->r;
	const uint32 g = r->gb->granule_id;
	bool		may_hit;

	if (is_table)
	{
		const SiftTidIndexEntry *tidx = (p->px != NULL || s->staged_px != NULL) ? &sift_f2_pin_tidx(s->o->rel, p->pin)[g] : NULL;

		may_hit = (p->px != NULL && sift_pdel_idx_may_hit_granule(p->px, tidx)) ||
			(s->staged_px != NULL && sift_pdel_idx_may_hit_granule(s->staged_px, tidx));
	}
	else
		may_hit = r->pend_hit;
	if (!may_hit)
		return;
	sift_store_ensure_want_chunks(p, NULL, true);
	r->tids = sift_f2_gbuf_tids(r->gb);
	for (int w = 0; w * 64 < n; w++)
		for (uint64 bits = r->live[w] | r->maybe[w]; bits != 0; bits &= bits - 1)
		{
			const int	row = w * 64 + pg_rightmost_one_pos64(bits);

			if ((p->px != NULL && sift_pdel_idx_has(p->px, r->tids[row])) ||
				(is_table && sift_pdel_idx_has(s->staged_px, r->tids[row])))
			{
				uint64		bit = ~(UINT64CONST(1) << (row & 63));

				r->live[w] &= bit;
				r->maybe[w] &= bit;
			}
		}
}

static Verdict
row_verdict(const SiftStorePart *p, int row)
{
	const SiftStoreScan *s = p->s;
	Verdict		all = V_YES;

	for (int k = 0; k < s->o->npreds; k++)
	{
		const SiftColPred *pr;
		Verdict		v;

		if (p->r->decided[k])
			continue;
		pr = &s->o->preds[k];
		v = sift_f2_pred_row(&s->store->schema->cols[pr->col], pr, &s->psets[k], &p->r->views[pr->col], row);
		if (v == V_NO)
			return V_NO;
		all = v == V_MAYBE && !(s->o->ext_recheck && (pr->op == SIFT_COLOP_IIN || pr->exc_pass)) ? V_MAYBE : all;
	}
	return all;
}

static bool
select_candidates(const SiftStorePart *p, int n, uint64 *candidates)
{
	const SiftStoreScan *s = p->s;
	bool		exact = true;

	if (s->o->snap->snapshot_type != SNAPSHOT_MVCC || s->tvis.serializable)
	{
		for (int k = 0; k < s->o->npreds; k++)
			if (!p->r->decided[k])
				return false;
		return true;
	}
	for (int k = 0; k < s->o->npreds; k++)
	{
		const SiftColPred *pr;

		if (p->r->decided[k])
			continue;
		pr = &s->o->preds[k];
		exact &= sift_f2_pred_int_refuse(&s->store->schema->cols[pr->col], pr, &p->r->views[pr->col], n, candidates);
	}
	return exact;
}

void
sift_store_eval_undecided(SiftStorePart *p, int n, uint32 live, uint64 *candidates)
{
	const SiftStoreScan *s = p->s;
	SiftPartRead *r = p->r;
	uint64		cand[SIFT_DV_MASK_WORDS];
	uint16		sparse_rows[SIFT_POINT_ROWS_MAX + SIFT_SEL_SLACK];
	bool	   *undec_want;
	int			nsparse;
	bool		exact;

	live = 0;
	for (int w = 0; w * 64 < n; w++)
	{
		cand[w] = candidates[w];
		r->live[w] = 0;
		live += pg_popcount64(cand[w]);
	}
	if (live == 0)
		return;
	undec_want = palloc0(s->store->ncols);
	for (int k = 0; k < s->o->npreds; k++)
		if (!r->decided[k])
			memset(&undec_want[s->o->preds[k].col], true, sift_f2_pred_nleaves(s->store->schema->cols, &s->o->preds[k]));
	sift_store_ensure_want_chunks(p, undec_want, false);
	nsparse = sift_store_extract_sparse_rows(cand, live, n, sparse_rows);
	sift_store_scan_load_views(p, undec_want, cand, nsparse > 0 ? sparse_rows : NULL, nsparse);
	pfree(undec_want);
	exact = select_candidates(p, n, cand);
	for (int w = 0; w * 64 < n; w++)
		for (uint64 bits = cand[w]; bits != 0; bits &= bits - 1)
		{
			const int	row = w * 64 + pg_rightmost_one_pos64(bits);
			Verdict		v = exact ? V_YES : row_verdict(p, row);

			if (v == V_MAYBE && !s->o->emit_maybe)
				ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("a qual of the aggregate cannot be decided on the stored values"),
								errhint("Run the statement with sift.enable_agg = off: the heap decides such a qual.")));
			r->live[w] |= (uint64) (v == V_YES) << (row & 63);
			r->maybe[w] |= (uint64) (v == V_MAYBE) << (row & 63);
		}
}
