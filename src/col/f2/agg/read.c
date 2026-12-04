/*
 * col/f2/agg/read.c - the granules of an index of format major 2 for the operators of Sift Aggregate (col/f2/agg/read.h).
 */
#include "postgres.h"

#include "core/page_io.h"

#include "access/table.h"
#include "port/atomics.h"
#include "storage/bufmgr.h"
#include "utils/memutils.h"
#include "utils/snapmgr.h"

#include "agg/stats.h"
#include "col/am.h"
#include "col/f2/del/delvec.h"
#include "col/f2/del/delvec_delta.h"
#include "col/f2/meta.h"
#include "core/f2/col_delta_anchor.h"
#include "col/f2/agg/bridge.h"
#include "col/f2/agg/colstat.h"
#include "col/f2/agg/read.h"
#include "col/f2/l0/stage.h"
#include "col/f2/l0/slab.h"
#include "col/f2/rowbuf/rowbuf.h"
#include "col/f2/view.h"
#include "col/granule/granule.h"
#include "core/memtrack.h"

/*
 * Asked by the vet once a batch, after it read the map: a VACUUM removes rows from the index (a new manifest) before it marks their pages all-visible (core/f2/vis.h), and the rows of a bridge
 * come from parts merged together, so the manifest of the plan is what the map is held to. The version only grows: once moved on, the map is not trusted for the rest of the scan
 */
static bool
vm_trusted(void *arg)
{
	F2AggCtx   *c = arg;

	pg_read_barrier();
	c->vm_untrusted |= !IsMVCCSnapshot(c->snap) || sift_vis_f2_manifest_now(c->index) != c->plan->manifest_version;
	return !c->vm_untrusted;
}

F2AggCtx *
f2agg_begin(MemoryContext cx, Snapshot snap, Oid indexoid)
{
	MemoryContext old = MemoryContextSwitchTo(cx);
	F2AggCtx    *c = palloc0(sizeof(F2AggCtx));

	c->cx = cx;
	c->snap = snap;
	c->index = index_open(indexoid, AccessShareLock);
	c->heap = table_open(c->index->rd_index->indrelid, AccessShareLock);
	c->f = sift_f2_rel(c->index);
	c->rel = sift_col_rel_private(c->index, cx);
	c->schema = c->rel->schema;
	sift_stage_flush(c->index);
	{
		int			nstaged;
		uint64	   *staged = sift_stage_dead(c->index, snap, &nstaged);

		c->staged_px = sift_f2_staged_index(staged, nstaged);
	}
	c->plan = sift_plan_cache_get(c->index, cx);
	sift_xid_cache_init(&c->xc, snap);
	sift_agg_vet_begin(&c->vet, c->heap, snap, &c->stats);
	sift_agg_vis_ask_index(&c->vet, c->index);
	sift_agg_vet_fence(&c->vet, vm_trusted, c);
	MemoryContextSwitchTo(old);
	return c;
}

void
f2agg_end(F2AggCtx *c)
{
	if (c->dirty_rows > 0)
		sift_stat_add(SIFT_STAT_ROWS_DIRTY, (int64) c->dirty_rows);
	sift_agg_vet_end(&c->vet);
	table_close(c->heap, AccessShareLock);
	index_close(c->index, AccessShareLock);
}

const SiftPendDelIndex *
f2agg_pending(F2AggCtx *c, const SiftPartitionEntry *e)
{
	return sift_f2_pending_index(c->index, e, c->snap, c->staged_px);
}

bool
f2agg_time_dirty(F2AggCtx *c, const SiftPartitionEntry *e)
{
	return (e->flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0 && (sift_manifest_read_col_delta(c->index, e).flags & (SIFT_CDLA_DIRTY_TIME0 | SIFT_CDLA_DIRTY_TIME1)) != 0;
}

bool
f2agg_entry_meets_time(F2AggCtx *c, const SiftPartitionEntry *e, const SiftF2TimeWin *w)
{
	return sift_f2_entry_meets_time(e, w) || f2agg_time_dirty(c, e);
}

bool
f2agg_part_meets_time(F2AggCtx *c, const SiftPartitionEntry *e, const SiftPartDesc *d, const SiftF2TimeWin *w)
{
	return sift_f2_part_meets_time(d, w) || f2agg_time_dirty(c, e);
}

F2AggPart *
f2agg_part_open(F2AggCtx *c, const SiftPartitionEntry *e, const SiftPartDesc *d, const SiftPendDelIndex *px)
{
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift f2 agg part");
	MemoryContext old = MemoryContextSwitchTo(cx);
	F2AggPart  *p = palloc0(sizeof(F2AggPart));
	uint64		tlen;

	p->cx = cx;
	p->e = e;
	p->d = d;
	p->px = px;
	p->part = sift_part_open_desc(c->index, d, (uint32) e->part_id);
	p->ngranules = p->part->hdr.ngranules;
	p->dir = sift_part_granule_dir(c->index, p->part);
	p->cd = sift_cdi_part_map(c->index, e, p->part, &c->xc);
	c->vm_untrusted |= sift_dvd_part_takes(d);
	if (d->dv_blk != InvalidBlockNumber)
	{
		uint16	   *rows = palloc(Max(p->ngranules, 1) * sizeof(uint16));

		for (uint32 g = 0; g < p->ngranules; g++)
			rows[g] = p->dir[g].nrows;
		p->dv = sift_dv_read(c->index, d, (uint32) e->part_id, rows);
		pfree(rows);
	}
	if (px != NULL)
	{
		p->tix = sift_part_read_section(c->index, p->part, SEC_TID_INDEX, &tlen);
		if (p->tix == NULL || tlen != (uint64) p->ngranules * sizeof(*p->tix))
			SIFT_SEG_CORRUPT(c->index, p->part->hdr.part_gen, "The part has no usable TID index.");
	}
	MemoryContextSwitchTo(old);
	return p;
}

void
f2agg_part_close(F2AggPart *p)
{
	if (p != NULL)
		MemoryContextDelete(p->cx);
}

static ColView
view_of(const SiftColDef *d, const SiftGranuleView *v, int c, int n)
{
	ColView		cv = {0};
	bool	   *nl = palloc(n);
	uint8	   *tg = palloc(n);

	cv.kind = d->store == SIFT_COLS_INT ? SIFT_CELL_INT : (d->store == SIFT_COLS_STR || d->store == SIFT_COLS_VAR) ? SIFT_CELL_STR : SIFT_CELL_F8;
	if (cv.kind == SIFT_CELL_INT)
	{
		int64	   *iv = palloc(n * sizeof(int64));

		sift_granule_ints(v, c, iv, nl);
		cv.i = iv;
	}
	else if (cv.kind == SIFT_CELL_F8)
	{
		double	   *fv = palloc(n * sizeof(double));

		sift_granule_f8(v, c, fv, nl);
		cv.f = fv;
	}
	else
	{
		SiftStrCell *sc = palloc(n * sizeof(SiftStrCell));
		const char **sp = palloc(n * sizeof(char *));
		uint32	   *sl = palloc(n * sizeof(uint32));

		sift_granule_strs(v, c, sc);
		for (int r = 0; r < n; r++)
		{
			sp[r] = sc[r].p;
			sl[r] = sc[r].len;
			nl[r] = sc[r].isnull;
		}
		cv.s = sp;
		cv.slen = sl;
	}
	sift_granule_tags(v, c, tg);
	cv.isnull = nl;
	cv.tag = tg;
	if (d->type == SIFT_COLT_NUMERIC)
		sift_f2_decode_payloads(v, c, &cv);
	return cv;
}

static void
live_rows(uint64 *live, int n, const uint64 *dead, const SiftPendDelIndex *px, const uint64 *tid, bool pend_hit)
{
	const int	words = (n + 63) / 64;

	for (int w = 0; w < words; w++)
		live[w] = ~UINT64CONST(0);
	if (n & 63)
		live[words - 1] = (UINT64CONST(1) << (n & 63)) - 1;
	if (dead != NULL)
		for (int w = 0; w < words; w++)
			live[w] &= ~dead[w];
	if (pend_hit)
		for (int r = 0; r < n; r++)
			if (sift_pdel_idx_has(px, tid[r]))
				live[r >> 6] &= ~(UINT64CONST(1) << (r & 63));
}

/* The addresses of the rows of the granule, as its column deltas moved them; the chunk of the addresses is loaded first */
static void
granule_tids(F2AggCtx *c, F2AggGranState *st)
{
	const int	tid_chunk = SIFT_COL_TID_IDX;

	sift_lazy_granule_load(c->index, &st->lg, &tid_chunk, 1);
	st->gran.tid = palloc(st->gran.n * sizeof(uint64));
	sift_granule_tids(&st->v, st->gran.tid);
	if (st->gm != NULL)
		sift_cdi_remap_tids(st->gm, st->gran.tid, st->gran.n);
}

/* The addresses are decoded here only when a pending delete or a column delta needs them for the live rows; the columns of the granule bring them otherwise */
void
f2agg_granule_begin(F2AggCtx *c, const F2AggPart *p, uint32 g, F2AggGranState *st)
{
	const SiftDvGran *dg = p->dv != NULL ? sift_dv_granule(p->dv, g) : NULL;
	const SiftColDeltaGranMap *gm = p->cd != NULL ? sift_col_delta_gran_map(p->cd, g) : NULL;
	const bool	pend_hit = p->px != NULL && (sift_cdi_gran_remaps(gm) || sift_pdel_idx_may_hit_granule(p->px, &p->tix[g]));
	uint64		dead[SIFT_DV_MASK_WORDS];
	bool		any_dead = false;

	st->p = p;
	st->g = g;
	st->gm = gm;
	sift_lazy_granule_open(c->index, p->part, g, &st->lg);
	st->v = sift_granule_open_part(c->index, p->part, st->lg.rec, st->lg.gd.data_len, &st->lg.gd);
	st->gran.n = st->lg.gd.nrows;
	st->gran.views = palloc0(c->schema->ncols * sizeof(ColView));
	st->gran.tid = NULL;
	if (pend_hit || gm != NULL)
		granule_tids(c, st);
	if (dg != NULL)
		any_dead = sift_dv_mask64(dg, c->snap, dead) > 0;
	if (any_dead)
		c->dirty_rows += st->gran.n;
	st->gran.live = palloc((st->gran.n + 63) / 64 * sizeof(uint64));
	live_rows(st->gran.live, st->gran.n, any_dead ? dead : NULL, p->px, st->gran.tid, pend_hit);
}

static void
granule_views(F2AggCtx *c, F2AggGranState *st, const int *leaves, int nleaves, const uint16 *rows, int nrows)
{
	int		   *chunks;
	int			nc = 0;

	if (nleaves == 0)
		return;
	chunks = palloc(nleaves * sizeof(int));
	for (int i = 0; i < nleaves; i++)
	{
		const int	leaf = leaves[i];

		if (st->gran.views[leaf].isnull != NULL || st->gran.views[leaf].keyp != NULL)
			continue;
		chunks[nc++] = leaf + 1;
	}
	if (nc > 0)
		sift_lazy_granule_load(c->index, &st->lg, chunks, nc);
	pfree(chunks);
	for (int i = 0; i < nleaves; i++)
	{
		const int	leaf = leaves[i];

		if (st->gran.views[leaf].isnull != NULL || st->gran.views[leaf].keyp != NULL)
			continue;
		if (c->f->key_leaf[leaf])
			st->gran.views[leaf].keyp = sift_f2_decode_keyp(&st->v, leaf, st->gran.n);
		else if (rows == NULL)
			st->gran.views[leaf] = view_of(&c->schema->cols[leaf], &st->v, leaf, st->gran.n);
		else
			st->gran.views[leaf] = sift_f2_decode_view(&c->schema->cols[leaf], &st->v, leaf, st->gran.n, false, rows, nrows);
	}
	if (st->gm != NULL)
		sift_cdi_patch_granule(st->gm, c->schema->ncols, st->gran.views, st->gran.tid, st->gran.n, CurrentMemoryContext);
}

void
f2agg_granule_cols_rows(F2AggCtx *c, F2AggGranState *st, const int *leaves, int nleaves, const uint16 *rows, int nrows)
{
	if (st->gran.tid == NULL)
		granule_tids(c, st);
	granule_views(c, st, leaves, nleaves, rows, nrows);
}

void
f2agg_granule_views(F2AggCtx *c, F2AggGranState *st, const int *leaves, int nleaves)
{
	granule_views(c, st, leaves, nleaves, NULL, 0);
}

void
f2agg_granule_cols(F2AggCtx *c, F2AggGranState *st, const int *leaves, int nleaves)
{
	f2agg_granule_cols_rows(c, st, leaves, nleaves, NULL, 0);
}

void
f2agg_granule(F2AggCtx *c, const F2AggPart *p, uint32 g, const int *leaves, int nleaves, F2AggGran *out)
{
	F2AggGranState st;

	f2agg_granule_begin(c, p, g, &st);
	f2agg_granule_cols(c, &st, leaves, nleaves);
	*out = st.gran;
}

void
f2agg_slab(F2AggCtx *c, const SiftPartitionEntry *e, const SiftPendDelIndex *px, bool sorted, const int *leaves, int nleaves, F2AggGran *out)
{
/* check-memory: allow bounded to one micro-slab: SIFT_L0_SLAB_MAX_PAGES pages */
	SiftRowBuf *rb = sift_rowbuf_new(&c->f->spec);
	BlockNumber *pages;
	int			npages;

	sift_l0_slab_read(c->index, e->part_id, e->l0_slab_blk, rb, &c->f->spec, c->snap, &pages, &npages);
	if (sorted)
		sift_rowbuf_sort(rb, &c->f->spec);
	out->n = rb->n;
	out->views = palloc0(c->schema->ncols * sizeof(ColView));
	for (int i = 0; i < nleaves; i++)
	{
		const int	leaf = leaves[i];

		out->views[leaf] = (ColView) {.kind = rb->kinds[leaf],.i = rb->i[leaf],.f = rb->f[leaf],.s = (const char *const *) rb->s[leaf],
		.slen = rb->slen[leaf],.isnull = rb->isnull[leaf],.tag = rb->tag[leaf],.xpay = rb->xpay[leaf],.xplen = rb->xplen[leaf]};
		if (c->f->key_leaf[leaf])
		{
			bool	   *kp = palloc(Max(rb->n, 1));

			for (int r = 0; r < rb->n; r++)
				kp[r] = sift_key_row_present(rb->isnull[leaf][r], rb->tag[leaf] != NULL ? rb->tag[leaf][r] : 0);
			out->views[leaf].keyp = kp;
		}
	}
	out->tid = rb->tid;
	out->live = palloc(((rb->n + 63) / 64 + 1) * sizeof(uint64));
	live_rows(out->live, rb->n, NULL, px, rb->tid, px != NULL);
}

SiftZone *
f2agg_zones(F2AggCtx *c, const F2AggPart *p, int leaf)
{
	const SiftSecDirEntry *zs = sift_part_section(p->part, SEC_ZONES);
	const uint32 ng = p->ngranules;
	MemoryContext old;
	SiftZone   *z;

	if (zs == NULL || zs->len != (uint64) p->part->hdr.ncols * ng * sizeof(SiftZone))
		return NULL;
	old = MemoryContextSwitchTo(p->cx);
	z = palloc(ng * sizeof(SiftZone));
	sift_part_read_section_bytes(c->index, p->part, zs, (uint64) leaf * ng * sizeof(SiftZone), (uint64) ng * sizeof(SiftZone), z);
	for (uint32 g = 0; p->cd != NULL && g < ng; g++)
	{
		const SiftColDeltaGranMap *gm = sift_col_delta_gran_map(p->cd, g);

		if (gm != NULL && (gm->attnum_bloom & sift_cd_att_bit((int16) (leaf + 1))) != 0)
			z[g].flags = SIFT_ZONE_NONE;
	}
	MemoryContextSwitchTo(old);
	return z;
}

uint16
f2agg_vet(F2AggCtx *c, const uint64 *tid, int n, SiftVetWhy why, uint64 *mask)
{
	SiftBatchSel bs;
	const int	words = (n + 63) / 64;
	uint16		left;

	memset(bs.mask, 0, sizeof(bs.mask));
	memcpy(bs.mask, mask, words * sizeof(uint64));
	left = sift_agg_vet_mask(&c->vet, tid, 0, why, n, &bs);
	memcpy(mask, bs.mask, words * sizeof(uint64));
	return left;
}

SiftVetWhy
f2agg_part_why(F2AggCtx *c, const F2AggPart *p)
{
	return p == NULL ? SIFT_VET_L0_SLAB : sift_agg_vis_part_settled(&c->vet, p->d) ? SIFT_VET_NONE : p->cd != NULL ? SIFT_VET_COL_DELTA : SIFT_VET_UNSETTLED;
}

bool
f2agg_fetch(F2AggCtx *c, uint64 addr, const AttrNumber *attnos, int n, Datum *values, bool *isnull)
{
	if (!sift_agg_vet_fetch(&c->vet, addr))
		return false;
	for (int i = 0; i < n; i++)
		values[i] = slot_getattr(c->vet.slot, attnos[i], &isnull[i]);
	return true;
}

static bool
plain_leaf(const SiftColDef *d)
{
	return d->lane == 0 && d->kind == SIFT_COLK_SCALAR && !(d->flags & (SIFT_COLD_LOSSY | SIFT_COLD_DERIVED)) && d->path[0] == '\0';
}

static bool
leaf_serves(const SiftColDef *d, SiftAggClass cls)
{
	switch (cls)
	{
		case SAGG_C_I32:
		case SAGG_C_I64:
		case SAGG_C_BOOL:
			return d->store == SIFT_COLS_INT && d->lanes <= 1;
		case SAGG_C_F64:
			return d->store == SIFT_COLS_F4 || d->store == SIFT_COLS_F8;
		case SAGG_C_TEXT:
			return d->store == SIFT_COLS_STR && d->type == SIFT_COLT_TEXT;
		default:
			return false;
	}
}

SiftF2OrderMatch
sift_f2_agg_order_match(Oid indexoid, int att, bool want_desc, bool want_nulls_first)
{
	Relation	ix = index_open(indexoid, AccessShareLock);
	const SiftColRel *r = sift_col_rel_private(ix, CurrentMemoryContext);
	const SiftF2Rel *f = sift_f2_rel(ix);
	SiftF2OrderMatch m = SF2_ORDER_NONE;

	if (!r->stale && f->nkey >= 1 && r->schema->cols[f->key_cols[0]].attno == att && plain_leaf(&r->schema->cols[f->key_cols[0]]))
		m = sift_f2_order_match(f->spec.sort_flags[0] & SIFT_KEY_DESC, f->spec.sort_flags[0] & SIFT_KEY_NULLS_FIRST, want_desc, want_nulls_first);
	index_close(ix, AccessShareLock);
	return m;
}

bool
sift_f2_agg_resolve_path(Oid indexoid, int att, const char *path, SiftAggClass cls, int *leaf_out)
{
	Relation	ix = index_open(indexoid, AccessShareLock);
	const SiftColRel *r = sift_col_rel_private(ix, CurrentMemoryContext);
	bool		found = false;

	for (int c = 0; !r->stale && !found && c < r->schema->ncols; c++)
	{
		const SiftColDef *d = &r->schema->cols[c];

		found = d->attno == att && d->lane == 0 && d->kind == SIFT_COLK_SCALAR && !(d->flags & (SIFT_COLD_LOSSY | SIFT_COLD_DERIVED | SIFT_COLD_ASTEXT)) &&
			strcmp(d->path, path) == 0 && leaf_serves(d, cls);
		if (found)
			*leaf_out = c;
	}
	index_close(ix, AccessShareLock);
	return found;
}
