#include "postgres.h"
#include "core/bounds.h"
#include "core/store/fold.h"

#include "col/f2/col_delta/idx.h"
#include "col/f2/scope/int.h"
#include "col/f2/view.h"
#include "core/f2/gate.h"
#include "core/page_io.h"
#include "core/memtrack.h"

static void
delta_fallback(const char *slug, const char *message)
{
	if (sift_scope_xs_on && sift_scope_xs.fallback == NULL)
	{
		sift_scope_xs.fallback = message;
		strlcpy(sift_scope_xs.delta.reason, slug, sizeof(sift_scope_xs.delta.reason));
	}
}

static void
map_peak(void *arg)
{
	sift_phase_visit(sift_resource_id(scope_read_overlay, map_peak_visits, count));
	(void) sift_mem_used(arg);
}

static uint32
selected_rows(Relation rel, const SiftColDeltaGranMap *gm, const bool *want, SiftF2ScopeParts *p, bool pending, uint32 nrows, uint16 *rows)
{
	sift_phase_visit(sift_resource_id(scope_read_overlay, selected_rows_visits, count));
	const SiftF2Store *store = p->store;
	SiftColDeltaPatchIter it;
	bool	   *selected = palloc0(nrows);
	uint32		n = 0;

	sift_col_delta_patches_all(&it, gm);
	for (const SiftColDeltaPatch *patch; (patch = sift_col_delta_patch_next(&it)) != NULL;)
	{
		int			att = patch->attnum;
		int			leaf = sift_f2s_is_table(store) && att > 0 && att <= store->natts ? store->att_first[att] : att - 1;

		if (patch->row_ordinal >= nrows)
			SIFT_CORRUPT(rel, "Column delta row %u is outside granule %u.", patch->row_ordinal, gm->granule_id);
		if (leaf >= 0 && leaf < store->ncols)
			p->patched_leaves[leaf] = true;
		if (att == SIFT_CD_ATT_TID_REMAP ? pending : leaf >= 0 && leaf < store->ncols && want[leaf])
			selected[patch->row_ordinal] = true;
	}
	for (uint32 i = 0; i < nrows; i++)
		if (selected[i])
		{
			Assert(n <= i);
			rows[n++] = i;
		}
	return n;
}

static bool
replace_rows(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, const SiftColDeltaGranMap *gm, const bool *want,
			 uint16 *rows, uint32 n, MemoryContext owner)
{
	sift_phase_visit(sift_resource_id(scope_read_overlay, replace_rows_visits, count));
	const uint32 g = gm->granule_id;
	const SiftDvGran *dv = sift_f2s_slot_dv(p, s, g);
	uint16	   *dead = palloc(SIFT_GRANULE_ROWS * sizeof(uint16));
	uint32		nd = dv != NULL ? sift_dv_visible_rows(dv, p->snap, dead, SIFT_GRANULE_ROWS) : 0;
	SiftGranuleDesc gd;
	char	   *rec = sift_f2s_slot_granule_cols(p, s, g, want, &gd);
	SiftGranuleView v = sift_granule_open_part(p->rel, s->part, rec, gd.data_len, &gd);
	/* check-memory: allow bounded to one granule */
	SiftRowBuf *rb = sift_rowbuf_new(&p->store->spec);
	const int	ncols = sift_f2s_is_table(p->store) ? p->store->natts : rb->ncols;
	ColView    *views = palloc0(ncols * sizeof(ColView));
	uint32		live = 0;

	const SiftRowVer *vers = sift_vis_granule_inserts_settled(&s->d, &gd, sift_vis_snap_xmin(p->snap)) ? NULL :
		sift_part_read_vers(p->rel, s->part, sift_f2s_slot_gdir(p, s), g);

	rb->n = gd.nrows;
	rb->tid = palloc(SIFT_GRANULE_ROWS * sizeof(uint64));
	sift_granule_tids(&v, rb->tid);
	for (int c = 0; c < rb->ncols; c++)
		if (want[c])
			views[sift_f2_delta_attnum(p->store, c) - 1] = sift_f2_decode_view(&p->store->schema->cols[c], &v,
				c, rb->n, false, n < SIFT_POINT_ROWS_MAX ? rows : NULL, n);
	sift_cdi_patch_granule(gm, ncols, sift_cdi_schema_parent(p->store->schema, CurrentMemoryContext), views, rb->tid, rb->n, CurrentMemoryContext, NULL, NULL);
	for (int c = 0; c < rb->ncols; c++)
	{
		const ColView *view;

		if (!want[c])
			continue;
		view = &views[sift_f2_delta_attnum(p->store, c) - 1];
		rb->i[c] = (int64 *) view->i;
		rb->f[c] = (double *) view->f;
		rb->s[c] = (const char **) view->s;
		rb->slen[c] = (uint32 *) view->slen;
		rb->isnull[c] = (bool *) view->isnull;
		rb->tag[c] = (uint8 *) view->tag;
		rb->xpay[c] = (const char **) view->xpay;
		rb->xplen[c] = (uint32 *) view->xplen;
		if (sift_rowbuf_is_group(rb, c))
		{
			uint32 *first = rb->estart[c] = palloc0((rb->n + 1) * sizeof(uint32));

			for (int r = 0; r < rb->n; r++)
				first[r + 1] = first[r] + (view->isnull[r] ? 0 : (uint32) view->i[r]);
			rb->nelem[c] = first[rb->n];
		}
	}
	if (!sift_f2s_rows_exact(p, rb))
	{
		delta_fallback(SIFT_DELTA_UNSUPPORTED_PATCH, "patched columns cannot be decoded exactly");
		return false;
	}
	for (uint32 i = 0; i < n; i++)
	{
		s->replaced[s->nreplaced++] = ((uint64) g << 16) | rows[i];
		if (!sift_f2s_has_row(dead, nd, rows[i]) &&
			(vers == NULL || sift_vis_inserted_cached(&p->xc, vers[rows[i]].xmin, vers[rows[i]].cmin)))
		{
			Assert(live <= i);
			rows[live++] = rows[i];
		}
	}
	MemoryContext old = MemoryContextSwitchTo(owner);
	if (p->added == NULL)
		p->added = sift_f2s_rowset_new(p, true);
	sift_f2s_added_rows(p->added, p, rb, s->px, SIFT_F2S_SRC_PART | (uint32) (s - p->s), g, rows, live);
	MemoryContextSwitchTo(old);
	return true;
}

static bool
replace_part(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, SiftMemTracker *mt, uint64 *remaining)
{
	sift_phase_visit(sift_resource_id(scope_read_overlay, replace_part_visits, count));
	const int	k = s->partition;
	const SiftPartTailView *tail = &p->tails[k];
	const SiftColDeltaMapObserver observer = {.before_release = map_peak, .arg = mt, .pages_read = sift_scope_xs_on ? &sift_scope_xs.delta.pages : NULL};
	SiftPart   *part = sift_f2s_slot_part(p, s);
	SiftDeltaReader reader = {.snapshot = p->snap};
	const SiftColDeltaPartMap *map;
	const SiftColDeltaGranMap *gm;
	const SiftF2ScopeCfg *sc = p->sc;
	const uint8 want_extra = sc->nrings > 1 ? (uint8) ((1U << (sc->nrings - 1)) - 1) : 0;
	const bool time_dirty = tail->has_col_delta && sc->time_leaf >= 0 &&
		(p->rel->rd_index == NULL ? (tail->col_delta.flags & (SIFT_CDLA_DIRTY_TIME0 | SIFT_CDLA_DIRTY_TIME1)) != 0 :
		 ((sift_f2_rel(p->rel)->spec.time_cols[0] - 1 == sc->time_leaf && (tail->col_delta.flags & SIFT_CDLA_DIRTY_TIME0)) ||
		  (sift_f2_rel(p->rel)->spec.time_cols[1] - 1 == sc->time_leaf && (tail->col_delta.flags & SIFT_CDLA_DIRTY_TIME1))));
	const SiftScopeReadMask *mask = !time_dirty && p->meta != NULL && (p->nfkeys > 0 || !p->added_span.all) ? sift_f2s_keys_mask(p, &p->added_span) : NULL;
	MemoryContext owner = GetMemoryChunkContext(p);
	bool	   *want;

	sift_f2_delta_ops.open(&reader, &(SiftDeltaPart) {p->rel, &p->mr.entries[k], tail, p->mr.version, part, &p->xc, &observer});
	map = reader.source;
	if (mt->peak_bytes > mt->budget || mt->admit_denied)
		goto failed;
	if (map == NULL)
		return true;
	(void) sift_f2s_slot_phys(p, s, sc->member_leaf);
	if (s->map != NULL)
	{
		delta_fallback(SIFT_DELTA_SCHEMA_CONVERSION, "column delta requires schema conversion");
		goto failed;
	}
	want = palloc0(part->hdr.ncols);
	sift_f2s_project_want(p, s, sc, p->need, SIFT_F2S_NEED_ALL, want_extra, p->excl_leaf, want);
	if (p->predicate != NULL)
		sift_f2s_predicate_want(p, s, want);
	s->replaced = MemoryContextAlloc(owner, Min(map->npatches, *remaining) * sizeof(uint64));
	while ((gm = sift_f2_delta_ops.next(&reader)) != NULL)
	{
		if (gm->granule_id < s->phys_first || gm->granule_id >= s->phys_first + s->ng)
			continue;
		if (mask != NULL && !sift_rmask_want_span(mask, s->base + (gm->granule_id - s->phys_first), 1))
			continue;
		const SiftGranuleDesc *gd = sift_f2s_slot_gdesc(p, s, gm->granule_id);
		MemoryContext old = MemoryContextSwitchTo(sift_f2s_gcx_reset(p));
		uint16		rows[SIFT_GRANULE_ROWS];
		uint32		n;

		if (gd->nrows > lengthof(rows))
			SIFT_SEG_CORRUPT(p->rel, s->part_gen, "Granule %u has %u rows.", gm->granule_id, gd->nrows);
		n = selected_rows(p->rel, gm, want, p, s->px != NULL, gd->nrows, rows);
		if (s->px == NULL && sift_f2s_gran_counted(p, s, gm))
			n = 0;

		if (n > *remaining)
		{
			MemoryContextSwitchTo(old);
			delta_fallback(SIFT_DELTA_ROW_LIMIT_SLUG, "column delta row limit exceeded");
			goto failed;
		}
		if (n > 0)
		{
			*remaining -= n;
			if (sift_mem_would_exceed(mt, gd->data_len) || !replace_rows(p, s, gm, want, rows, n, owner))
			{
				MemoryContextSwitchTo(old);
				goto failed;
			}
		}
		MemoryContextSwitchTo(old);
		if (sift_mem_pressure(mt, true) == SIFT_MEM_HARD)
			goto failed;
	}
	sift_f2_delta_ops.close(&reader);
	s->unseen |= s->nreplaced != 0;
	p->has_replacements |= s->nreplaced != 0;
	return true;

failed:
	sift_f2_delta_ops.close(&reader);
	return false;
}

bool
sift_f2s_replacements(SiftF2ScopeParts *p, uint64 cap, uint64 eligible)
{
	sift_phase_visit(sift_resource_id(scope_read_overlay, f2s_replacements_visits, count));
	const uint64 limit = Min(cap, Max(UINT64CONST(64), eligible / 10));
	uint64		remaining = limit;
	MemoryContext owner = GetMemoryChunkContext(p);
	SiftMemTracker mt;
	bool		ok = true;
	bool	   *read = palloc0(Max(p->mr.n, 1));

	SIFT_F2_GATE(SIFT_F2_GATE_SCOPE_DELTAS);
	sift_mem_init(&mt, "scope column delta", owner, false, SIFT_BUDGET_WORK_MEM, 1, 1);
	sift_mem_rebase(&mt);
	for (int i = 0; ok && i < p->n + p->nadd; i++)
	{
		SiftF2ScopeSlot *s = &p->s[i];
		const int	k = s->partition;
		MemoryContext old;

		if (k < 0 || s->pruned || s->part_gen == 0 || !p->tails[k].has_col_delta)
			continue;
		if (p->patched_leaves == NULL)
			p->patched_leaves = MemoryContextAllocZero(owner, p->store->ncols);
		if (!read[k])
		{
			SIFT_XS_ADD(delta.partitions, 1);
			read[k] = true;
		}
		old = MemoryContextSwitchTo(sift_f2s_cx(p, &p->cd_cx, "sift scope column delta"));
		ok = replace_part(p, s, &mt, &remaining);
		MemoryContextSwitchTo(old);
		MemoryContextReset(p->cd_cx);
	}
	if (!ok)
		delta_fallback(SIFT_DELTA_OVERLAY_MEMORY_LIMIT_SLUG, "column delta memory limit exceeded");
	else
		SIFT_XS_ADD(delta.updates, limit - remaining);
	if (sift_scope_xs_on)
		sift_scope_xs.delta.peak = Max(sift_scope_xs.delta.peak, mt.peak_bytes);
	sift_mem_end(&mt);
	pfree(read);
	return ok;
}
