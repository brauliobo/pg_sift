/*
 * col/f1/seg_write/add.c - what a batch adds to a segment: points, sets, runs, hll, excepts,
 * the pre-aggregates and the row versions
 * one function for each section the writer keeps in memory
 */
#include "core/host.h"
#include "core/limits.h"
#include "core/memtrack.h"
#include "col/hll.h"
#include "col/f1/setsum.h"
#include "col/f1/gorder/gorder.h"
#include "col/f1/seg_write/int.h"

/* The entry (key, address) of the next row with a value of the leaf: does it still follow the heap */
static inline void
track_order(PointAcc *a, int64 key, uint64 tid)
{
	a->unordered |= a->n > 0 && (key < a->last_key || tid < a->last_tid);
	a->last_key = key;
	a->last_tid = tid;
}

/* The room an array of the entries of a leaf has for `need` of them when it has `cap` */
static inline uint32
grow_cap(uint32 cap, uint32 need)
{
	return (uint32) Max(Max(cap + cap / 4, 4096), need);
}

static inline uint32
grow_ncap(uint32 ncap, uint32 need)
{
	return Max(Max(ncap * 2, 1024), need);
}

/*
 * The rows of a unit to the order array of a leaf that has no other use of its entries: they go to the sets, which keep what the writer may hold and spill the rest. The room the
 * entries would take as arrays (cap, ncap) is still tracked: it is what sift_colw_memory weighs a segment by, so that it is cut where it always was.
 */
static void
add_spooled(PointAcc *a, const SiftCPaggCol *v, const SiftKey *rowkeys)
{
	if (a->n + v->n > a->cap)
		a->cap = grow_cap(a->cap, a->n + v->n);
	if (v->nulls && a->nn + v->n > a->ncap)
		a->ncap = grow_ncap(a->ncap, a->nn + v->n);
	for (uint32 i = 0; i < v->n; i++)
	{
		uint64		code = sift_cpoint_tid_code(rowkeys[i]);

		/* no offset number of a heap page of 8 kB reaches the codes' room, but a key from elsewhere must not be listed wrongly */
		if ((rowkeys[i] & 0xFFFF) >= SIFT_CPOINT_TID_MAXOFF)
		{
			a->bad = true;
			return;
		}
		if (sift_col_bit_test(v->nulls, i))
		{
			sift_eset_add(&a->nulls, 0, code);
			a->nn++;
			continue;
		}
		track_order(a, v->key[i], rowkeys[i]);
		sift_eset_add(&a->vals, v->key[i], code);
		a->n++;
	}
}

/* Adds the rows of the unit just encoded to the point directories of the leaves that ask for one (the keys of cols: the segment's codes of a dictionary leaf) */
static void
add_points(SiftColSegWriter *w, const SiftColBatch *b, const SiftCPaggCol *cols)
{
	const SiftKey *rowkeys = b->keys;

	SiftMemTracker mt_col_writer_spool;

	sift_mem_init_sub(&mt_col_writer_spool, "col_writer_spool", w->scxt, false, w->tracker.budget);
	for (int c = 0; w->pt && c < w->schema->ncols; c++)
	{
		PointAcc   *a = &w->pt[c];
		const SiftCPaggCol *v = &cols[c];

		bool		wt = a->tids || a->ord;		/* the entries carry heap addresses */
		const SiftCPaggCol *gv = a->ord && segw_gorder_grouped(w, c) ? &cols[w->pagg.gorder_group - 1] : NULL;	/* the group of each row */

		if (!(a->want || a->ord) || a->bad)
			continue;
		a->spool = a->ord && !a->want && gv == NULL;
		if (a->spool && a->vals.cxt == NULL)
		{
			sift_eset_init(&a->vals, w->scxt, !sift_cgord_leaf_text(&w->schema->cols[c]), segw_set_rows(w));
			sift_eset_init(&a->nulls, w->scxt, true, segw_set_rows(w));
		}
		if (a->ord && w->inl[c])
			a->bad = true;
		if (sift_col_bits_any(v->ovf, v->n) || (gv && sift_col_bits_any(gv->ovf, gv->n)))
			a->bad = true;
		if (!v->ready || (gv && !gv->ready) || a->bad || w->rows + v->n >= SIFT_CPOINT_SEG_ROWS)
		{
			a->bad = true;
			segw_drop_spool(a);
			continue;
		}
		if (a->spool)
		{
			add_spooled(a, v, rowkeys);
			if (a->bad)
				segw_drop_spool(a);
			continue;
		}
		if (a->n + v->n > a->cap)
		{
			MemoryContext old = MemoryContextSwitchTo(w->pcxt);

			a->cap = grow_cap(a->cap, a->n + v->n);
			SIFT_REGROW_HUGE_IN(CurrentMemoryContext, a->key, (Size) a->cap * sizeof(int64));
			if ((a->want && !a->tids) || segw_elem_point(w, c))
				SIFT_REGROW_HUGE_IN(CurrentMemoryContext, a->row, (Size) a->cap * sizeof(uint32));
			if (wt)
				SIFT_REGROW_HUGE_IN(CurrentMemoryContext, a->tid, (Size) a->cap * sizeof(uint64));
			MemoryContextSwitchTo(old);
		}
		if (a->ord && v->nulls && a->nn + v->n > a->ncap)
		{
			MemoryContext old = MemoryContextSwitchTo(w->pcxt);

			a->ncap = grow_ncap(a->ncap, a->nn + v->n);
			SIFT_REGROW_HUGE_IN(CurrentMemoryContext, a->ntid, (Size) a->ncap * sizeof(uint64));
			if (gv)
			{
				SIFT_REGROW_HUGE_IN(CurrentMemoryContext, a->ngk, (Size) a->ncap * sizeof(int64));
				SIFT_REGROW_HUGE_IN(CurrentMemoryContext, a->ngok, (Size) a->ncap);
			}
			MemoryContextSwitchTo(old);
		}
		if (gv && a->n + v->n > a->gcap)
		{
			MemoryContext old = MemoryContextSwitchTo(w->pcxt);

			a->gcap = a->cap;
			SIFT_REGROW_HUGE_IN(CurrentMemoryContext, a->gk, (Size) a->gcap * sizeof(int64));
			SIFT_REGROW_HUGE_IN(CurrentMemoryContext, a->gok, (Size) a->gcap);
			MemoryContextSwitchTo(old);
		}
		if (segw_elem_point(w, c))
		{
			const uint32 *eoff = b->col[w->schema->cols[c].parent].eoff;

			for (uint32 r = 0; r < b->nrows; r++)
				for (uint32 j = eoff[r]; j < eoff[r + 1]; j++)
				{
					if (sift_col_bit_test(v->nulls, j))
						continue;
					a->key[a->n] = v->key[j];
					a->row[a->n++] = (uint32) w->rows + r;
				}
			continue;
		}
		for (uint32 i = 0; i < v->n; i++)
		{
			/* no offset number of a heap page of 8 kB reaches the codes' room, but a key from elsewhere must not be listed wrongly */
			if (wt && (rowkeys[i] & 0xFFFF) >= SIFT_CPOINT_TID_MAXOFF)
			{
				a->bad = true;
				break;
			}
			if (sift_col_bit_test(v->nulls, i))
			{
				if (a->ord)
				{
					if (gv)
					{
						bool		gnull = sift_col_bit_test(gv->nulls, i);

						a->ngok[a->nn] = !gnull;
						a->ngk[a->nn] = gnull ? 0 : gv->key[i];
					}
					a->ntid[a->nn++] = rowkeys[i];
				}
				continue;
			}
			if (gv)
			{
				bool		gnull = sift_col_bit_test(gv->nulls, i);

				a->gok[a->n] = !gnull;
				a->gk[a->n] = gnull ? 0 : gv->key[i];
			}
			if (a->ord)
				track_order(a, v->key[i], rowkeys[i]);
			a->key[a->n] = v->key[i];
			if (wt)
				a->tid[a->n] = rowkeys[i];
			if (a->row)
				a->row[a->n] = (uint32) w->rows + i;
			a->n++;
		}
	}
	sift_mem_assert_within(&mt_col_writer_spool);
}

/*
 * The keys of each leaf of key_columns, from the keys of the unit just encoded (in the segment's codes for a dictionary leaf; none for an inline one): all of
 * them as a bitmap or a list where that takes the share of the unit's bytes (unit_bytes) that the leaves left, else, for a leaf the user named, a summary
 * (up to SIFT_CSET_LIMIT keys exactly, a bloom filter beyond). A leaf the build chose (keyauto) has no summary: it was chosen for its lists.
 */
static void
add_sets(SiftColSegWriter *w, const SiftCPaggCol *cols, Size unit_bytes)
{
	int64	   *keys = NULL;
	const Size	pres_pct = (Size) sift_limit(presence_pct, SIFT_CSET_PRES_PCT);
	Size		left = unit_bytes / 100 * pres_pct;	/* the key lists and bitmaps of all the leaves of a unit share this, the first leaves first */
	bool	   *filter = NULL;	/* the leaves of a default key_columns that got no list: a bloom filter of what the lists left */

	for (int c = 0; w->set && c < w->schema->ncols; c++)
	{
		SetAcc	   *a = &w->set[c];
		uint32		nd;
		Size		had = a->blobs.len;

		if (a->blobs.data == NULL)
			continue;
		a->off[w->nsb] = a->blobs.len;
		if (cols[c].ready && cols[c].n > 1)
		{
			if (w->pagg.pres[c] && sift_cset_build_pres(&cols[c], left, &a->blobs))
			{
				left -= a->blobs.len - had;
				a->any = w->anysets = w->anypres = true;
				a->kinds |= SETS_PRES;
				w->anyrunl |= a->blobs.data[had] == SIFT_CSET_RUNS;
			}
			else if (w->pagg.pres[c] && w->pagg.keyauto)
			{
				if (filter == NULL)
					filter = palloc0(w->schema->ncols * sizeof(bool));
				filter[c] = true;
			}
			else if (w->pagg.set[c] && !w->pagg.keyauto)
			{
				SIFT_REGROW(keys, (Size) cols[c].n * sizeof(int64));
				nd = sift_cset_keys(&cols[c], keys);
				if (sift_cset_build(keys, nd, (uint32) sift_limit(set_keys, SIFT_CSET_LIMIT), &a->blobs))
				{
					a->any = w->anysets = true;
					a->kinds |= a->blobs.data[a->off[w->nsb]] == SIFT_CSET_EXACT ? SETS_EXACT : SETS_BLOOM;
				}
			}
		}
		a->off[w->nsb + 1] = a->blobs.len;
	}
	left += unit_bytes / 100 * (SIFT_CSET_FILTER_PCT > pres_pct ? SIFT_CSET_FILTER_PCT - pres_pct : 0);
	for (int c = 0; filter && c < w->schema->ncols; c++)
	{
		SetAcc	   *a = &w->set[c];
		uint32		nd;
		Size		had = a->blobs.len;

		if (!filter[c])
			continue;
		SIFT_REGROW(keys, (Size) cols[c].n * sizeof(int64));
		nd = sift_cset_keys(&cols[c], keys);
		if (sift_cset_build_filter(keys, nd, left, &a->blobs))
		{
			left -= a->blobs.len - had;
			a->any = w->anysets = true;
			a->kinds |= SETS_BLOOM;
			a->off[w->nsb + 1] = a->blobs.len;
		}
	}
	if (filter)
		pfree(filter);
	if (keys)
		pfree(keys);
}

/* The sorted run of each leaf that asks for one, from the keys of the unit just encoded */
static void
add_runs(SiftColSegWriter *w, const SiftCPaggCol *cols, const SiftKey *addr, Size unit_bytes)
{
	Size		left = unit_bytes / 100 * (Size) sift_limit(presence_pct, SIFT_CSET_PRES_PCT);	/* the default runs of a table share this, as the key lists do */

	for (int c = 0; w->run && c < w->schema->ncols; c++)
	{
		SetAcc	   *a = &w->run[c];

		if (a->blobs.data == NULL)
			continue;
		a->off[w->nsb] = a->blobs.len;
		if (sift_crun_build(&w->schema->cols[c], &cols[c], addr, !w->keyed && w->setting >= SIFT_COL_FORMAT_PRESENCE, &a->blobs))
		{
			Size		len = a->blobs.len - a->off[w->nsb];

			if (w->pagg.table && len > left)
				a->blobs.len = a->off[w->nsb];
			else
			{
				left -= Min(len, left);
				a->any = w->anyruns = true;
				w->anyheads |= a->blobs.data[a->off[w->nsb] + 2] != 0;
				a->kinds |= a->blobs.data[a->off[w->nsb]] == SIFT_CRUN_ORD ? RUNS_ORD : RUNS_IDENT;
			}
		}
		a->off[w->nsb + 1] = a->blobs.len;
	}
}

/* The sketch of each leaf that asks for one, from the unit just encoded */
static void
add_hll(SiftColSegWriter *w, const SiftCPaggCol *cols)
{
	for (int c = 0; w->hll && c < w->schema->ncols; c++)
	{
		SetAcc	   *a = &w->hll[c];

		if (a->blobs.data == NULL)
			continue;
		a->off[w->nsb] = a->blobs.len;
		if (sift_hll_build(&w->schema->cols[c], &cols[c], w->dict[c], &a->blobs))
		{
			a->any = w->anyhll = true;
			a->kinds |= a->blobs.data[a->off[w->nsb]];
		}
		a->off[w->nsb + 1] = a->blobs.len;
	}
}

/*
 * The exceptions of the unit (docs/COL-PREAGG.md 11): when one INT leaf is NULL in nearly every row (a soft-delete stamp), the cube and the element rollups of the few
 * rows where it is not, with the dims and measures of the unit's own blobs (cube bytes from cubeat, element bytes from ecubeat). `leaf IS NULL` over the unit is then
 * its aggregates minus these. The blob starts with the leaf; a unit with none has an empty one (sift_cpagg_excepts).
 */
static void
add_excepts(SiftColSegWriter *w, const SiftColBatch *b, const SiftCPaggCol *cols, Size cubeat, Size ecubeat)
{
	int			ncols = w->schema->ncols;
	const uint32 **eoff = palloc0(ncols * sizeof(uint32 *));

	w->xcubeoff[w->nsb] = w->xcube.len;
	w->xecubeoff[w->nsb] = w->xecube.len;
	for (int c = 0; c < ncols; c++)
		if (w->schema->cols[c].parent >= 0)
			eoff[c] = b->col[w->schema->cols[c].parent].eoff;
	if (w->excepts &&
		sift_cpagg_excepts(w->schema, &w->pagg, cols, eoff, b->nrows, -1, (const uint8 *) w->cube.data + cubeat, w->cube.len - cubeat,
						   (const uint8 *) w->ecube.data + ecubeat, w->ecube.len - ecubeat, &w->xcube, &w->xecube))
		w->anyexc = true;
	w->xcubeoff[w->nsb + 1] = w->xcube.len;
	w->xecubeoff[w->nsb + 1] = w->xecube.len;
	pfree(eoff);
}

/*
 * The pre-aggregates of the unit just encoded (docs/COL-PREAGG.md): the exact sums of its INT leaves and the cube blob, from the batch's
 * columns with the dictionary leaves in the segment's codes (what a reader of the unit sees).
 */
void
segw_add_preagg(SiftColSegWriter *w, const SiftColBatch *b, Size unit_bytes)
{
	int			ncols = w->schema->ncols;
	SiftCPaggCol *cols = palloc(ncols * sizeof(SiftCPaggCol));
	bool	   *dim = palloc0(ncols * sizeof(bool));
	int64	  **tk = palloc0(ncols * sizeof(int64 *));
	SiftCLeafAgg *la = w->lagg + (Size) w->nsb * ncols;
	Size		cubeat,
				ecubeat;

	for (int d = 0; d < w->pagg.ndims; d++)
		dim[w->pagg.dim[d].leaf] = true;
	for (int r = 0; r < w->pagg.nrollups; r++)
		for (int d = 0; d < w->pagg.rollup[r].ndims; d++)
			dim[w->pagg.rollup[r].dim[d]] = true;
	for (int c = 0; c < ncols; c++)
	{
		const SiftCVals *v = &b->col[c];
		const SiftColDef *def = &w->schema->cols[c];

		cols[c] = (SiftCPaggCol) {v->key, v->nulls, v->ovf, v->n, def->store != SIFT_COLS_VAR && !w->inl[c]};
		if (def->store == SIFT_COLS_STR && (dim[c] || (w->set && w->set[c].blobs.data) || (w->hll && w->hll[c].blobs.data) || (w->pt && (w->pt[c].want || w->pt[c].ord))) && !w->inl[c])
		{
			tk[c] = palloc(Max(v->n, 1) * sizeof(int64));
			for (uint32 i = 0; i < v->n; i++)
				tk[c][i] = sift_col_bit_test(v->nulls, i) ? 0 : w->dictmap[c][v->key[i]];
			cols[c].key = tk[c];
		}
		if (def->store == SIFT_COLS_INT)
		{
			const SiftCZone *z = w->zones + (Size) w->nsb * ncols + c;

			cols[c].ranged = z->nvals > z->nnull;
			cols[c].lo = z->min;
			cols[c].hi = z->max;
			sift_cpagg_leaf_in(&cols[c], z->min, z->max, &la[c]);
		}
	}
	w->cubeoff[w->nsb] = cubeat = w->cube.len;
	w->ecubeoff[w->nsb] = ecubeat = w->ecube.len;
	/* a key-cut unit holds fewer rows than a superblock: its cube may take what the cube of the unit of that many rows would. With less, the dims that fit differ from unit to unit and the groups of units (superunits) keep none */
	sift_cpagg_cube(w->schema, &w->pagg, cols, b->nrows, w->keyed && b->nrows < w->aim_rows ? (Size) ((uint64) unit_bytes * w->aim_rows / b->nrows) : unit_bytes, &w->cube, w->format >= PAGG_ECUBE_MINOR ? &w->ecube : NULL);
	w->cubeoff[w->nsb + 1] = w->cube.len;
	w->ecubeoff[w->nsb + 1] = w->ecube.len;
	w->anymeaslen |= w->pagg.measlen && w->ecube.len > ecubeat;
	add_excepts(w, b, cols, cubeat, ecubeat);
	add_sets(w, cols, unit_bytes);
	add_runs(w, cols, b->keys, unit_bytes);
	add_hll(w, cols);
	if (w->kt)
		sift_ktab_add(w->kt, cols, b->nrows);
	add_points(w, b, cols);
	segw_kg_add(w, cols, b->nrows);
	for (int c = 0; c < ncols; c++)
		if (tk[c])
			pfree(tk[c]);
	pfree(tk);
	pfree(dim);
	pfree(cols);
}

/* Keeps the version vectors of the unit just encoded (the batch's, when it has any unfrozen row) and folds the range of the xids */
void
segw_add_vers(SiftColSegWriter *w, const SiftColBatch *b)
{
	VersUnit   *vu = &w->vunit[w->nsb];
	bool		first = true;

	if (!b->hasver)
		return;
	for (uint32 i = 0; i < b->nrows; i++)
	{
		uint32		x = b->xmin[i];

		if (x == 0)
		{
			vu->flags |= VU_FROZEN;
			continue;
		}
		if (first || sift_cver_xid_precedes(x, vu->xmin_lo))
			vu->xmin_lo = x;
		if (first || sift_cver_xid_precedes(vu->xmin_hi, x))
			vu->xmin_hi = x;
		vu->cmin_hi = Max(vu->cmin_hi, b->cmin[i]);
		first = false;
	}
	if (first)
		return;
	vu->flags |= VU_VEC;
	vu->off = w->vblob.len;
	sift_cver_encode(b->xmin, b->nrows, &w->vblob);
	vu->xlen = w->vblob.len - vu->off;
	sift_cver_encode(b->cmin, b->nrows, &w->vblob);
	vu->clen = w->vblob.len - vu->off - vu->xlen;
	if (!w->anyver || sift_cver_xid_precedes(vu->xmin_lo, w->vmin))
		w->vmin = vu->xmin_lo;
	if (!w->anyver || sift_cver_xid_precedes(w->vmax, vu->xmin_hi))
		w->vmax = vu->xmin_hi;
	w->anyver = true;
}
