/*
 * col/f2/pull_prune.c - what the predicates of a pull leave of an index (col/f2/pull_prune.h): the key set, the key plan and the time window are made once, then each partition, part and granule
 * is asked. The granules of a part are those the key marks (or the zones of the lead key column) reach, less those a zone of a leaf of the predicates rules out (sift_f2_zone_verdict, the verdict
 * the scans of the index use); a granule with a value the leaf could not hold is never ruled out by the zone of that leaf.
 */
#include "postgres.h"

#include "agg/kern/kern.h"
#include "core/cmp.h"

#include "col/f2/col_delta/idx.h"
#include "col/f2/key_sig.h"
#include "col/f2/marks.h"
#include "col/f2/pull_prune.h"
#include "col/f2/pred/pred.h"
#include "col/f2/scope/route.h"
#include "col/f2/store/scan.h"
#include "col/f2/part/format.h"
#include "core/f2/manifest/manifest.h"
#include "table/f2/col_delta/col_delta.h"

void
sift_f2_pull_prune_begin(SiftF2PullPrune *pr, Relation index, const SiftF2PullSpec *spec)
{
	*pr = (SiftF2PullPrune) {.index = index,.npred = spec->npred,.pred = spec->pred,.nzone_tests = spec->nzones,.zone_tests = spec->zones,.nelem = spec->nelem_pred,.elem = spec->elem_pred,.possible = true,.router = spec->router};
	pr->psets = sift_f2_pred_sets_new(CurrentMemoryContext, pr->npred + pr->nelem);
	if (pr->npred == 0)
		return;
	pr->cf = palloc(pr->npred * sizeof(SiftCfiltPred));
	pr->cf_ok = palloc(pr->npred);
	for (int k = 0; k < pr->npred; k++)
		pr->cf_ok[k] = sift_cfilt_compile(&pr->cf[k], &sift_col_rel(index)->schema->cols[pr->pred[k].col], &pr->pred[k]);
	pr->possible = sift_f2_key_set(index, sift_f2_rel(index), pr->pred, pr->npred, &pr->keys) && sift_f2_time_window(sift_f2_rel(index), pr->pred, pr->npred, &pr->win);
	sift_f2_key_plan(sift_f2_rel(index), sift_col_rel(index)->schema->cols, pr->pred, pr->npred, &pr->keys, &pr->plan);
	pr->possible = pr->possible && pr->plan.state != SIFT_KEY_PLAN_EMPTY;
}

SiftF2TimeWin
sift_f2_time_window_clean_flags(uint16 anchor_flags, const SiftF2TimeWin *w)
{
	SiftF2TimeWin clean = *w;

	clean.use[0] &= (anchor_flags & SIFT_CDLA_DIRTY_TIME0) == 0;
	clean.use[1] &= (anchor_flags & SIFT_CDLA_DIRTY_TIME1) == 0;
	return clean;
}

SiftF2TimeWin
sift_f2_time_window_clean(Relation index, const SiftPartitionEntry *e, const SiftF2TimeWin *w)
{
	uint16		dirty = (e->flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0 ? sift_manifest_read_col_delta(index, e).flags : 0;

	return sift_f2_time_window_clean_flags(dirty, w);
}

bool
sift_f2_pull_prune_entry(const SiftF2PullPrune *pr, const SiftPartitionEntry *e)
{
	SiftF2TimeWin win;

	SiftPartTailView tv;

	if (pr->npred == 0)
		return false;
	if (!pr->possible || !sift_f2_entry_overlaps(e, &pr->keys))
		return true;
	sift_part_tail_read(pr->index, e, &tv);
	win = sift_f2_time_window_clean_flags(tv.has_col_delta ? tv.col_delta.flags : 0, &pr->win);
	return !sift_f2_entry_meets_time(e, &win) &&
		!sift_f2_l0_bounds_wanted(&tv, &pr->keys, &pr->win, sift_f2_spec_key_sig(&sift_f2_rel(pr->index)->spec));
}

bool
sift_f2_pull_prune_part(const SiftF2PullPrune *pr, const SiftPartitionEntry *e, const SiftPartDesc *d, SiftF2PullStats *st)
{
	SiftF2TimeWin win;

	if (pr->npred != 0)
	{
		win = sift_f2_time_window_clean(pr->index, e, &pr->win);
		if (!pr->possible || !sift_f2_part_overlaps(d, &pr->keys) || !sift_f2_part_meets_time(d, &win))
			return true;
	}
	if (pr->router != NULL && !sift_scope_router_wants_part(pr->router, d->part_gen))
	{
		if (st != NULL)
			st->granules_router_skipped += sift_scope_router_part_ngranules(pr->router, d->part_gen);
		return true;
	}
	return false;
}

/* exc (n of them, ascending by granule and leaf) names the leaf of granule g */
static bool
names(const SiftVariantExcSummary *exc, int n, uint32 g, int leaf)
{
	int			lo = 0,
				hi = n;

	while (lo < hi)
	{
		int			mid = lo + ((hi - lo) >> 1);

		if (exc[mid].granule < g || (exc[mid].granule == g && exc[mid].col < leaf))
			lo = mid + 1;
		else
			hi = mid;
	}
	return lo < n && exc[lo].granule == g && exc[lo].col == leaf;
}

static bool
has_exception(const SiftF2PullPrune *pr, uint32 g, int leaf)
{
	return names(pr->exc, pr->nexc, g, leaf);
}

static SiftZone *
read_zones(const SiftF2PullPrune *pr, int leaf)
{
	const SiftSecDirEntry *zs = sift_part_section(pr->part, SEC_ZONES);
	const uint32 ng = pr->part->hdr.ngranules;
	SiftZone   *z;

	if (zs == NULL || zs->len != (uint64) pr->part->hdr.ncols * ng * sizeof(SiftZone))
		return NULL;
	z = palloc(ng * sizeof(SiftZone));
	sift_part_read_section_bytes(pr->index, pr->part, zs, (uint64) leaf * ng * sizeof(SiftZone), (uint64) ng * sizeof(SiftZone), z);
	return z;
}

/* a granule whose leaf of a predicate a column delta patches has no zone or dictionary of it that decides for it */
static void
add_patch_exceptions(SiftF2PullPrune *pr, const SiftColDeltaPartMap *cd)
{
	const int	ncols = sift_col_rel(pr->index)->schema->ncols;
	bool	   *pruned_leaf = palloc0(ncols);

	for (int k = 0; k < pr->npred + pr->nelem; k++)
		pruned_leaf[(k < pr->npred ? pr->pred[k] : pr->elem[k - pr->npred]).col] = true;
	if (pr->nzone_tests > 0)
		sift_f2_prune_leaves(pr->zone_tests, pr->nzone_tests, pruned_leaf);
	pr->patch = sift_cdi_exceptions(cd, NULL, 0, pruned_leaf, ncols, &pr->npatch);
	pr->exc = sift_cdi_exceptions(cd, pr->exc, pr->nexc, pruned_leaf, ncols, &pr->nexc);
}

/* of each predicate of the elements on a string leaf coded by a dictionary of the part: whether no string of it passes */
static void
elem_dicts(SiftF2PullPrune *pr, Relation index, const SiftPart *part)
{

	pr->elem_dict_none = palloc0(Max(pr->nelem, 1) * sizeof(bool));
	for (int k = 0; k < pr->nelem; k++)
	{
		const SiftPartDict *d = sift_part_dict_load(index, part, pr->elem[k].col, SIFT_DICT_KIND_STR);
		const SiftDictPredCache *dc = d != NULL && !SIFT_COLOP_IS_EXT(pr->elem[k].op) && !sift_f2_collation_undecided(&pr->elem[k]) ? sift_dict_pred_prepare(&pr->elem[k], d->n, d->off, d->bytes) : NULL;

		pr->elem_dict_none[k] = dc != NULL && dc->n_matches + dc->n_maybe == 0;
	}
}

void
sift_f2_pull_prune_open(SiftF2PullPrune *pr, Relation index, const SiftPart *part, const SiftGranuleDesc *dir, const SiftColDeltaPartMap *cd, SiftF2PullStats *st)
{
	const uint32 ng = part->hdr.ngranules;
	const int	nleaf = pr->npred + pr->nelem;
	uint64		len;
	uint32		kept = 0;

	pr->part = part;
	pr->zs = pr->nzone_tests > 0 ? sift_part_section(part, SEC_ZONES) : NULL;
	pr->dir = dir;
	pr->span = 0;
	pr->next = 0;
	pr->end = ng;
	pr->zones = palloc0(Max(nleaf, 1) * sizeof(SiftZone *));
	pr->zone_by_leaf = pr->nzone_tests > 0 ? palloc0((Size) part->hdr.ncols * sizeof(SiftZone *)) : NULL;
	pr->exc = nleaf + pr->nzone_tests > 0 ? sift_part_read_section(index, part, SEC_VARIANT_EXC, &len) : NULL;
	pr->nexc = pr->exc != NULL ? len / sizeof(SiftVariantExcSummary) : 0;
	add_patch_exceptions(pr, cd);
	for (int k = 0; k < nleaf; k++)
	{
		const int	leaf = (k < pr->npred ? pr->pred[k] : pr->elem[k - pr->npred]).col;

		pr->zones[k] = read_zones(pr, leaf);
		if (pr->zone_by_leaf != NULL && (uint32) leaf < part->hdr.ncols && pr->zone_by_leaf[leaf] == NULL)
			pr->zone_by_leaf[leaf] = pr->zones[k];
	}
	if (pr->zone_by_leaf != NULL)
		pr->zone_by_leaf = sift_f2_prune_preload_zones(index, pr->zone_tests, pr->nzone_tests, part, pr->zs, pr->zone_by_leaf);
	elem_dicts(pr, index, part);
	if (pr->npred == 0)
	{
		pr->nspans = ng > 0;
		pr->spans.items = pr->spans.local;
		pr->spans.items[0][0] = 0;
		pr->spans.items[0][1] = ng;
	}
	else
		pr->nspans = sift_f2_granule_spans(index, part, sift_f2_rel(index), &pr->keys, &pr->plan, &pr->spans, CurrentMemoryContext);
	for (int i = 0; i < pr->nspans; i++)
		kept += pr->spans.items[i][1] - pr->spans.items[i][0];
	st->granules_key_skipped += ng - kept;
	if (pr->router != NULL)
	{
		uint32		after = 0;

		pr->nspans = sift_scope_router_filter_spans(pr->router, part->hdr.part_gen, pr->spans.items, pr->nspans);
		for (int i = 0; i < pr->nspans; i++)
			after += pr->spans.items[i][1] - pr->spans.items[i][0];
		st->granules_router_skipped += kept - after;
	}
}

void
sift_f2_pull_prune_range(SiftF2PullPrune *pr, uint32 lo, uint32 hi)
{
	int			end = pr->nspans;

	pr->span = 0;
	SIFT_BISECT(int, m, pr->span, end, pr->spans.items[m][1] <= lo);
	pr->next = lo;
	pr->end = hi;
}

static bool
zones_rule_out(const SiftF2PullPrune *pr, int from, int n, uint32 g, uint32 nrows)
{
	for (int k = from; k < from + n; k++)
	{
		const SiftColPred *p = k < pr->npred ? &pr->pred[k] : &pr->elem[k - pr->npred];
		const bool	exc = p->op == SIFT_COLOP_KEY_EXISTS ? names(pr->patch, pr->npatch, g, p->col) : has_exception(pr, g, p->col);

		if (pr->zones[k] != NULL && sift_f2_zone_verdict(&sift_col_rel(pr->index)->schema->cols[p->col], p, &pr->zones[k][g], nrows, exc, &pr->psets[k]) == Z_NONE)
			return true;
	}
	return false;
}

bool
sift_f2_pull_prune_next(SiftF2PullPrune *pr, uint32 *g, SiftF2PullStats *st)
{
	while (pr->span < pr->nspans)
	{
		uint32		at;

		pr->next = Max(pr->next, pr->spans.items[pr->span][0]);
		if (pr->next >= pr->spans.items[pr->span][1])
		{
			pr->span++;
			continue;
		}
		if (pr->next >= pr->end)
			break;
		at = pr->next++;
		if (pr->router != NULL && !sift_scope_router_wants(pr->router, pr->part->hdr.part_gen, at))
		{
			st->granules_router_skipped++;
			continue;
		}
		if (!zones_rule_out(pr, 0, pr->npred, at, pr->dir[at].nrows) &&
			(pr->nzone_tests == 0 ||
			 !sift_f2_prune_exclude_part(pr->index, pr->zone_tests, pr->nzone_tests, sift_col_rel(pr->index)->schema,
										 pr->part, pr->zs, (const SiftZone *const *) pr->zone_by_leaf, at, pr->dir[at].nrows, pr->exc, pr->nexc)))
		{
			*g = at;
			return true;
		}
		st->granules_zone_skipped++;
	}
	return false;
}

static void
load_chunk_batch(Relation rel, SiftLazyGranule *lg, int *chunks, int *nc, int cap, int ch)
{
	if (ch < 0 || (uint32) ch >= lg->nchunks || lg->loaded[ch])
		return;
	if (*nc >= cap)
	{
		sift_lazy_granule_load(rel, lg, chunks, *nc);
		*nc = 0;
	}
	chunks[(*nc)++] = ch;
}

/* Narrow rows by an OR-of-conjunctions zone test (such as SSP_RANGE_LIST), loading eligible chunks on demand; undecided leaves keep rows intact */
static bool
prune_rows_zone(const SiftF2PullPrune *pr, const SiftColPrune *z, SiftLazyGranule *lg, const SiftGranuleView *v, uint32 g, uint64 *rows, uint32 nrows)
{
	const SiftColSchema *schema = sift_col_rel(pr->index)->schema;
	const uint32 nw = (nrows + 63) / 64;
	uint64		zmask[SIFT_CFILT_WORDS + 2];
	uint64		kmask[SIFT_CFILT_WORDS + 2];
	uint64		tmp[SIFT_CFILT_WORDS + 2];
	int			chunks[64];
	int			nc = 0;

	if (z->npreds == 1 && z->preds[0].op == SIFT_COLOP_IN && z->preds[0].nvals == 0)
	{
		memset(rows, 0, SIFT_CFILT_WORDS * sizeof(uint64));
		return false;
	}
	if (!z->any || z->nkids == 0 || z->npreds > 0 || z->sip != NULL || z->set != NULL || z->range_head > 0)
		return true;
	for (int j = 0; j < z->nkids; j++)
	{
		const SiftColPrune *kid = &z->kids[j];

		if (kid->nkids > 0 || kid->npreds == 0 || kid->sip != NULL || kid->set != NULL || kid->range_head > 0)
			return true;
		for (int k = 0; k < kid->npreds; k++)
		{
			const SiftColPred *p = &kid->preds[k];
			SiftCfiltPred cp;

			if (p->col < 0 || p->col >= schema->ncols || (uint32) (p->col + 1) >= lg->nchunks ||
				has_exception(pr, g, p->col) || !sift_cfilt_compile(&cp, &schema->cols[p->col], p))
				return true;
		}
	}
	for (int j = 0; j < z->nkids; j++)
		for (int k = 0; k < z->kids[j].npreds; k++)
			load_chunk_batch(pr->index, lg, chunks, &nc, (int) lengthof(chunks), z->kids[j].preds[k].col + 1);
	if (nc > 0)
		sift_lazy_granule_load(pr->index, lg, chunks, nc);
	memset(zmask, 0, nw * sizeof(uint64));
	for (int j = 0; j < z->nkids; j++)
	{
		const SiftColPrune *kid = &z->kids[j];

		memcpy(kmask, rows, nw * sizeof(uint64));
		for (int k = 0; k < kid->npreds; k++)
		{
			const SiftColPred *p = &kid->preds[k];
			SiftCfiltPred cp;
			SiftCfiltResult res;

			if (!sift_cfilt_compile(&cp, &schema->cols[p->col], p))
				return true;
			res = sift_granule_filter_compressed_live(v, &cp, kmask, tmp);
			if (res == SIFT_CFILT_ALL_FALSE)
			{
				memset(kmask, 0, nw * sizeof(uint64));
				break;
			}
			if (res == SIFT_CFILT_BITS && sift_aggk->mask_and_gran(kmask, kmask, tmp, (uint16) nrows) == 0)
				break;
		}
		for (uint32 w = 0; w < nw; w++)
			zmask[w] |= kmask[w];
	}
	return sift_aggk->mask_and_gran(rows, rows, zmask, (uint16) nrows) > 0;
}

void
sift_f2_pull_prune_rows(const SiftF2PullPrune *pr, SiftLazyGranule *lg, const SiftGranuleView *v, uint32 g, uint64 *rows)
{
	uint64		mask[SIFT_CFILT_WORDS + 2];
	uint32		nrows = v->hdr->nrows,
				nw = (nrows + 63) / 64;
	uint64		any = 0;
	int			chunks[64];
	int			nc = 0;

	for (uint32 w = 0; w < nw; w++)
		any |= rows[w];
	if (any == 0)
		return;
	for (int k = 0; k < pr->npred; k++)
	{
		const bool	exc = pr->pred[k].op == SIFT_COLOP_KEY_EXISTS ? names(pr->patch, pr->npatch, g, pr->pred[k].col) : has_exception(pr, g, pr->pred[k].col);

		if (pr->cf_ok[k] && !exc)
			load_chunk_batch(pr->index, lg, chunks, &nc, (int) lengthof(chunks), pr->pred[k].col + 1);
	}
	if (nc > 0)
		sift_lazy_granule_load(pr->index, lg, chunks, nc);
	for (int k = 0; k < pr->npred; k++)
	{
		SiftCfiltResult res;
		const bool	exc = pr->pred[k].op == SIFT_COLOP_KEY_EXISTS ? names(pr->patch, pr->npatch, g, pr->pred[k].col) : has_exception(pr, g, pr->pred[k].col);

		if (!pr->cf_ok[k] || !lg->loaded[pr->pred[k].col + 1] || exc)
			continue;
		res = sift_granule_filter_compressed_live(v, &pr->cf[k], rows, mask);
		if (res == SIFT_CFILT_ALL_FALSE)
		{
			memset(rows, 0, SIFT_CFILT_WORDS * sizeof(uint64));
			return;
		}
		if (res == SIFT_CFILT_BITS && sift_aggk->mask_and_gran(rows, rows, mask, (uint16) nrows) == 0)
			return;
	}
	for (int z = 0; z < pr->nzone_tests; z++)
		if (!prune_rows_zone(pr, &pr->zone_tests[z], lg, v, g, rows, nrows))
			return;
}

bool
sift_f2_pull_elem_runs(const SiftArrayLayout *lay, const uint64 *rows, uint32 n, uint32 (**runs)[2], int *nruns)
{
	uint32		(*out)[2] = palloc((n / 2 + 1) * sizeof(*out));
	int			k = 0;

	for (uint32 r = 0; r < n; r++)
	{
		if (!((rows[r >> 6] >> (r & 63)) & 1) || lay->offsets[r] == lay->offsets[r + 1])
			continue;
		if (k > 0 && out[k - 1][1] == lay->offsets[r])
			out[k - 1][1] = lay->offsets[r + 1];
		else
		{
			out[k][0] = lay->offsets[r];
			out[k++][1] = lay->offsets[r + 1];
		}
	}
	*runs = out;
	*nruns = k;
	return k == 1 && out[0][0] == 0 && out[0][1] == lay->n_elems;
}

bool
sift_f2_pull_prune_all(const SiftF2PullPrune *pr, uint32 g)
{
	if (pr->nzone_tests > 0)
		return false;
	for (int k = 0; k < pr->npred; k++)
	{
		const bool	exc = pr->pred[k].op == SIFT_COLOP_KEY_EXISTS ? names(pr->patch, pr->npatch, g, pr->pred[k].col) : has_exception(pr, g, pr->pred[k].col);

		if (pr->zones[k] == NULL || sift_f2_zone_verdict(&sift_col_rel(pr->index)->schema->cols[pr->pred[k].col], &pr->pred[k], &pr->zones[k][g], pr->dir[g].nrows,
														 exc, &pr->psets[k]) != Z_ALL)
			return false;
	}
	return true;
}

SiftF2ElemVerdict
sift_f2_pull_prune_elems(const SiftF2PullPrune *pr, const SiftGranuleView *v, uint32 g, uint32 n_elems)
{
	if (zones_rule_out(pr, pr->npred, pr->nelem, g, n_elems))
		return SIFT_F2_ELEMS_NONE_ZONE;
	for (int k = 0; k < pr->nelem; k++)
	{
		const int	leaf = pr->elem[k].col;

		const SiftChunkRef *ref = &v->hdr->chunks[leaf + 1];

		if (pr->elem_dict_none[k] && (ref->enc & SIFT_ENC_PART_DICT) && !(ref->flags & SIFT_CHUNK_HAS_OVERFLOW) && !names(pr->patch, pr->npatch, g, leaf))
			return SIFT_F2_ELEMS_NONE_DICT;
	}
	return SIFT_F2_ELEMS_MAYBE;
}
