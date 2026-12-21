/*
 * col/f2/sink/ext.c - the rows of a relation of format major 2 taken a slice at a time (col/f2/sink/ext.h). Of an index: the partitions of the plan snapshot in the order of their keys,
 * for each the rows of its slab (not yet in a part) and then its parts, for each part its granules; a granule is read for the chunks the consumer named, decoded to vectors in slices of
 * SIFT_VEC_LEN rows (ext_slice.c). A sift_table gives its granules through its store (ext_table.c), cut into the same slices.
 */
#include "postgres.h"

#include "core/page_io.h"

#include "catalog/pg_class_d.h"
#include "miscadmin.h"
#include "utils/memutils.h"

#include "col/am.h"
#include "col/f2/del/delvec.h"
#include "col/f2/cache.h"
#include "col/f2/col_delta/idx.h"
#include "col/f2/pull_prune.h"
#include "col/f2/sink/ext_int.h"
#include "col/f2/l0/href_fetch.h"
#include "col/f2/l0/slab.h"
#include "col/f2/l0/stage.h"
#include "col/f2/part/format.h"
#include "col/f2/part/pin_scan.h"
#include "col/f2/del/pend.h"
#include "col/f2/rowbuf/rowbuf.h"
#include "col/granule/granule.h"
#include "core/cachebudget.h"
#include "core/memtrack.h"
#include "core/xid_cache.h"
#include "agg/vexpr/str.h"

static const SiftF2PullHost index_host;
static const SiftPlanSnapshot no_partitions;

static void
index_leaves(SiftF2Pull *p)
{
	const SiftF2Rel *f = sift_f2_rel(p->index);
	p->host = &index_host;
	p->kinds = f->kinds;
	p->key_leaf = f->key_leaf;
	sift_f2_pull_prune_begin(&p->prune, p->index, &p->spec);
}

static void
index_begin(SiftF2Pull *p)
{
	int			nstaged;
	uint64	   *staged;
	index_leaves(p);
	sift_stage_flush(p->index);
	staged = sift_stage_dead(p->index, p->snap, &nstaged);
	p->staged_px = sift_f2_staged_index(staged, nstaged);
	p->plan = sift_plan_hydrated_get(p->index, p->cx);
}

static SiftF2Pull *
pull_new(Relation rel, Snapshot snap, const SiftF2PullSpec *spec)
{
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift f2 pull");
	SiftF2Pull *p = MemoryContextAllocZero(cx, sizeof(SiftF2Pull));
	const int	nc = Max(spec->ncols, 1);
	const int	nm = Max(spec->nmasks, 1);
	const int	ng = Max(spec->ngroups, 1);
	const int	nchunks = 2 + spec->ngroups + spec->ncols + spec->nmasks + spec->ngroups * SIFT_F2_PULL_MAX_CHILD;
	p->index = rel;
	p->snap = snap;
	sift_xid_cache_init(&p->xc, snap);
	p->spec = *spec;
	if (spec->ncols > 0)
	{
		p->spec.col = MemoryContextAlloc(cx, spec->ncols * sizeof(SiftF2PullCol));
		memcpy(p->spec.col, spec->col, spec->ncols * sizeof(SiftF2PullCol));
	}
	else
		p->spec.col = NULL;
	if (spec->nmasks > 0)
	{
		p->spec.mask = MemoryContextAlloc(cx, spec->nmasks * sizeof(SiftF2PullMask));
		memcpy(p->spec.mask, spec->mask, spec->nmasks * sizeof(SiftF2PullMask));
	}
	else
		p->spec.mask = NULL;
	if (spec->ngroups > 0)
	{
		p->spec.group = MemoryContextAlloc(cx, spec->ngroups * sizeof(SiftF2PullGroup));
		memcpy(p->spec.group, spec->group, spec->ngroups * sizeof(SiftF2PullGroup));
	}
	else
		p->spec.group = NULL;
	p->grp = MemoryContextAllocZero(cx, ng * sizeof(PullGroup));
	p->cur = MemoryContextAllocZero(cx, nc * sizeof(SiftGranVecCursor));
	p->cur_on = MemoryContextAllocZero(cx, nc * sizeof(bool));
	p->child_cur = MemoryContextAllocZero(cx, ng * SIFT_F2_PULL_MAX_CHILD * sizeof(SiftGranVecCursor));
	p->vec = MemoryContextAllocZero(cx, nc * sizeof(SiftVec));
	p->valid = MemoryContextAllocZero(cx, nc * sizeof(uint64 *));
	p->nan = MemoryContextAllocZero(cx, nc * sizeof(uint64 *));
	p->bools = MemoryContextAllocZero(cx, nc * sizeof(int64 *));
	p->masks = MemoryContextAllocZero(cx, nm * sizeof(SiftVexprMaskIn));
	p->mbits = MemoryContextAllocZero(cx, nm * sizeof(uint64 *));
	p->mcur = MemoryContextAllocZero(cx, nm * sizeof(SiftGranVecCursor));
	p->mcur_on = MemoryContextAllocZero(cx, nm * sizeof(bool));
	p->es = MemoryContextAllocZero(cx, ng * sizeof(SiftF2ElemStream));
	p->xtag = MemoryContextAllocZero(cx, nc * sizeof(uint8 *));
	p->chunks = MemoryContextAlloc(cx, nchunks * sizeof(int));
	p->cx = cx;
	p->ecx = sift_mem_allocset_create(cx, "sift f2 pull partition");
	p->pcx = sift_mem_allocset_create(cx, "sift f2 pull part");
	p->gcx = sift_mem_allocset_create(cx, "sift f2 pull granule");
	return p;
}

static SiftF2Pull *
pull_vectors(SiftF2Pull *p)
{
	const SiftF2PullSpec *spec = &p->spec;
	for (int i = 0; i < spec->ncols; i++)
	{
		p->vec[i] = (SiftVec) {.type = spec->col[i].type,.scale = spec->col[i].scale};
		p->vec[i].data = MemoryContextAllocAligned(p->cx, SIFT_VEC_LEN * sift_vec_cell_size(spec->col[i].type) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0);
		p->valid[i] = MemoryContextAllocZero(p->cx, SIFT_VEC_WORDS * sizeof(uint64));
		p->vec[i].valid = p->valid[i];
		if (spec->col[i].nan)
			p->nan[i] = MemoryContextAllocZero(p->cx, SIFT_VEC_WORDS * sizeof(uint64));
		if (spec->col[i].type == SVEC_STRVIEW && !spec->col[i].jtype && p->kinds[spec->col[i].leaf] == SIFT_CELL_INT)
			p->bools[i] = MemoryContextAllocAligned(p->cx, SIFT_VEC_LEN * sizeof(int64) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0);
	}
	for (int m = 0; m < spec->nmasks; m++)
		p->mbits[m] = MemoryContextAllocZero(p->cx, SIFT_VEC_WORDS * sizeof(uint64));
	return p;
}

SiftF2Pull *
sift_f2_pull_begin(Relation rel, Snapshot snap, const SiftF2PullSpec *spec)
{
	SiftF2Pull *p = pull_new(rel, snap, spec);
	MemoryContext old = MemoryContextSwitchTo(p->cx);
	if (rel->rd_rel->relkind == RELKIND_INDEX)
		index_begin(p);
	else
		sift_f2_pull_table_begin(p);
	MemoryContextSwitchTo(old);
	return pull_vectors(p);
}

SiftF2Pull *
sift_f2_pull_begin_units(Relation index, Snapshot snap, const SiftF2PullSpec *spec, const struct SiftPendDelIndex *staged)
{
	SiftF2Pull *p = pull_new(index, snap, spec);
	MemoryContext old = MemoryContextSwitchTo(p->cx);
	index_leaves(p);
	p->staged_px = staged;
	p->plan = &no_partitions;
	MemoryContextSwitchTo(old);
	return pull_vectors(p);
}

static void close_cursors(SiftF2Pull *p);

static void
release_pin(SiftF2Pull *p)
{
	if (p->pin != NULL)
	{
		sift_f2_pin_unhold(p->pin);
		p->pin = NULL;
	}
}

const SiftF2PullStats *sift_f2_pull_stats(const SiftF2Pull *p) { return &p->stats; }
void sift_f2_pull_end(SiftF2Pull *p) { close_cursors(p); release_pin(p); if (p->host->end != NULL) p->host->end(p); sift_cache_delete_context(p->cx); }

/* ---- the pending deletes of an entry, its parts, its granules ---- */

static void
begin_entry(SiftF2Pull *p)
{
	MemoryContextReset(p->ecx);
	p->e = &p->plan->partitions[p->ent];
	p->tv = &p->plan->tails[p->ent];
	p->manifest_ver = p->plan->manifest_version;
	p->list = &p->plan->partlists[p->ent];
	p->pi = 0;
	p->slab_pending = !p->spec.skip_slabs && (p->l0_head = p->tv->l0_head) != InvalidBlockNumber;
	p->px = NULL;
	{
		MemoryContext old = MemoryContextSwitchTo(p->ecx);

		p->px = sift_f2_pending_index_head(p->index, p->e->part_id, p->tv->pd_head, p->snap, p->staged_px);
		MemoryContextSwitchTo(old);
	}
	p->ent++;
}

static void
begin_part(SiftF2Pull *p)
{
	MemoryContext old;
	release_pin(p);
	MemoryContextReset(p->pcx);
	old = MemoryContextSwitchTo(p->pcx);
	SiftScanCacheStats *prev_cache = sift_cache_stats_push(&p->stats.cache);
	p->pd = &p->list->parts[p->pi++];
	p->pin = sift_f2_pin_hold(sift_f2_scan_pin(p->index, p->pd, (uint32) p->e->part_id));
	p->part = p->pin->part;
	p->dir = p->pin->gdir;
	p->dv = p->pd->dv_blk != InvalidBlockNumber ? sift_f2_pin_dv(p->index, p->pin) : NULL;
	p->tix = p->px != NULL ? sift_f2_pin_tidx(p->index, p->pin) : NULL;
	if (p->px != NULL && p->tix == NULL)
		SIFT_SEG_CORRUPT(p->index, p->part->hdr.part_gen, "The part has no usable TID index.");
	p->cd = sift_cdi_snapshot_map((SiftDeltaPart) {p->index, p->e, p->tv, p->manifest_ver, p->part, &p->xc, NULL});
	sift_f2_pull_prune_open(&p->prune, p->index, p->pin, p->cd, &p->stats);
	sift_cache_stats_pop(prev_cache);
	sift_f2_pull_ahead_reset(p);
	MemoryContextSwitchTo(old);
}

void
sift_f2_pull_unit(SiftF2Pull *p, const SiftParPartRef *ref, uint32 first, uint32 n)
{
	const bool	same_entry = p->e != NULL && p->unit_e.part_id == ref->part_id;
	MemoryContext old;
	p->unit_e = sift_par_part_entry(ref);
	p->unit_tv = sift_par_part_tail_view(ref);
	p->e = &p->unit_e; p->tv = &p->unit_tv; p->manifest_ver = ref->manifest_ver; p->l0_head = ref->l0_head;
	if (!same_entry)
	{
		MemoryContextReset(p->ecx);
		old = MemoryContextSwitchTo(p->ecx);
		p->px = sift_f2_pending_index_head(p->index, p->e->part_id, p->tv->pd_head, p->snap, p->staged_px);
		MemoryContextSwitchTo(old);
		p->unit_part = NULL;
	}
	p->part = NULL;
	p->slab_pending = (ref->hdr.flags & SIFT_PAR_PART_L0_SLAB) != 0;
	p->unit_list = (SiftPlanPartList) {.part_id = ref->part_id,.manifest_gen = ref->manifest_gen,.nparts = 1,.parts = &p->unit_pd};
	p->list = &p->unit_list;
	p->pi = 1;
	if (p->slab_pending)
		return;
	if (p->unit_part == NULL || p->unit_pd.part_gen != ref->desc.part_gen)
	{
		p->unit_pd = ref->desc;
		p->pi = 0;
		begin_part(p);
		p->unit_part = p->part;
	}
	p->part = p->unit_part;
	sift_f2_pull_prune_range(&p->prune, ref->g_base + first, ref->g_base + first + n);
	sift_f2_pull_ahead_reset(p);
}

/* the leaves a granule is first read for: the _tid and the lengths of the arrays, which say which rows are live and where the elements are before any column is read */
static int
head_chunks(const SiftF2Pull *p, int *chunks)
{
	int			nc = 0;
	chunks[nc++] = SIFT_COL_TID_IDX;
	for (int g = 0; g < p->spec.ngroups; g++)
		if (p->spec.group[g].leaf >= 0)
			chunks[nc++] = p->spec.group[g].leaf + 1;
	return nc;
}

/* the parent leaves of a granule that is not ruled out: the columns and the keys; child chunks load after row masks narrow the surviving runs */
static int
body_chunks(const SiftF2Pull *p, int *chunks)
{
	int			nc = 0;
	for (int i = 0; i < p->spec.ncols; i++)
		chunks[nc++] = p->spec.col[i].leaf + 1;
	for (int m = 0; m < p->spec.nmasks; m++)
		chunks[nc++] = p->spec.mask[m].leaf + 1;
	return nc;
}

/* The cursors of the granule are closed before its memory goes: what a batch points to lives until then */
static void
close_cursors(SiftF2Pull *p)
{
	for (int i = 0; i < p->spec.ncols; i++)
		if (p->cur_on[i])
		{
			sift_vec_cursor_close(&p->cur[i]);
			p->cur_on[i] = false;
		}
	for (int c = 0; c < p->nchild_cur; c++)
		sift_vec_cursor_close(&p->child_cur[c]);
	p->nchild_cur = 0;
	for (int m = 0; m < p->spec.nmasks; m++)
		if (p->mcur_on[m])
		{
			sift_vec_cursor_close(&p->mcur[m]);
			p->mcur_on[m] = false;
		}
}

/* a value a vector cannot hold (an exception of a chunk): the consumer reads the rows of the granule from the heap, as it does those of a slab */
static void
sift_f2_pull_poison_granule(SiftF2Pull *p)
{
	memset(p->poison, 0xff, ((p->n + 63) / 64) * sizeof(uint64));
}

void
sift_f2_pull_reset_granule(SiftF2Pull *p)
{
	static uint64 last_gcx_gen = 0;
	close_cursors(p);
	MemoryContextReset(p->gcx);
	p->gcx_gen = ++last_gcx_gen;
	memset(p->grp, 0, Max(p->spec.ngroups, 1) * sizeof(PullGroup));
	memset(p->es, 0, Max(p->spec.ngroups, 1) * sizeof(SiftF2ElemStream));
	memset(p->xtag, 0, Max(p->spec.ncols, 1) * sizeof(*p->xtag));
	for (int i = 0; i < p->spec.ncols; i++)
		p->vec[i].dict = NULL;
}

/* a layout of the n rows of the granule with no element */
static SiftArrayLayout
zero_layout(SiftF2Pull *p)
{
	const uint32 *zeros = MemoryContextAllocZero(p->gcx, (p->n + 2) * sizeof(uint32));
	return (SiftArrayLayout) {.n_parents = p->n,.n_elems = 0,.block_elem_off = zeros,.lengths = zeros,.offsets = zeros};
}

void
sift_f2_pull_no_layout(SiftF2Pull *p, int g)
{
	PullGroup  *gr = &p->grp[g];

	gr->has_layout = false;
	gr->lay = zero_layout(p);
	gr->n_elems = 0;
	gr->doc_valid = MemoryContextAllocZero(p->gcx, ((p->n + 63) / 64 + 1) * sizeof(uint64));
	sift_f2_pull_empty_children(p, g);
	sift_f2_pull_poison_granule(p);
}

/* a value a vector of a column cannot hold: the rows of the granule are the consumer's when it reads arrays, else the scan has no answer */
void
sift_f2_pull_unholdable(SiftF2Pull *p)
{
	if (p->spec.ngroups == 0)
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("a column of the index holds a value its vector cannot"),
				errhint("Read the column through a scan that decodes exceptions.")));
	sift_f2_pull_poison_granule(p);
}


/* a leaf of a key of a jsonb document the consumer reads holds, on some rows, a value of another type than its own (the payload of its exception): those rows are poison, the consumer reads them from the heap */
static bool
key_leaf_col(const SiftF2Pull *p, int i)
{
	return p->key_leaf[p->spec.col[i].leaf];
}

static void
poison_key_rows(SiftF2Pull *p)
{
	uint8	   *tag = palloc(Max(p->n, 1));

	for (int i = 0; i < p->spec.ncols; i++)
	{
		if (!key_leaf_col(p, i))
			continue;
		sift_granule_tags(&p->gv, p->spec.col[i].leaf, tag);
		for (uint32 w = 0; w < (p->n + 63) / 64; w++)
			for (uint64 bits = p->live[w]; bits != 0; bits &= bits - 1)
			{
				const uint32 r = w * 64 + (uint32) __builtin_ctzll(bits);

				if (tag[r] != 0 && tag[r] != SIFT_COLTAG_JNULL)
					p->poison[w] |= UINT64CONST(1) << (r & 63);
			}
	}
}

/* the poison rows of the keys, and the runs of the elements of the surviving rows (p->live is already pruned) that each group decodes */
static void
elem_rows(SiftF2Pull *p)
{
	poison_key_rows(p);
	for (int g = 0; g < p->spec.ngroups; g++)
		if (p->grp[g].has_layout && !p->spec.group[g].image)
			p->grp[g].every_elem = sift_f2_pull_elem_runs(&p->grp[g].lay, p->live, p->n, &p->grp[g].runs, &p->grp[g].nruns);
}

/* the layout of array column g: a row is poison when the granule keeps no layout of it, or the row's document holds no array there */
static void
begin_group(SiftF2Pull *p, int g)
{
	PullGroup  *gr = &p->grp[g];
	const int	gl = p->spec.group[g].leaf;
	uint8	   *tag;

	gr->doc_valid = palloc0(((p->n + 63) / 64 + 1) * sizeof(uint64));
	gr->has_layout = gl >= 0 && sift_granule_array_layout_valid(&p->gv, gl, &gr->lay, gr->doc_valid);
	if (!gr->has_layout)
	{
		sift_f2_pull_no_layout(p, g);
		return;
	}
	tag = palloc(Max(p->n, 1));
	sift_granule_tags(&p->gv, gl, tag);
	for (uint32 w = 0; w < (p->n + 63) / 64; w++)
		for (uint64 bits = p->live[w]; bits != 0; bits &= bits - 1)
		{
			const uint32 r = w * 64 + (uint32) __builtin_ctzll(bits);

			if (sift_f2_pull_array_unheld(tag[r], p->spec.group[g].absent_empty))
				p->poison[w] |= UINT64CONST(1) << (r & 63);
		}
	gr->n_elems = gr->lay.n_elems;
}

static void
begin_layout(SiftF2Pull *p)
{
	const uint32 words = (p->n + 63) / 64;

	p->poison = palloc0((words + 1) * sizeof(uint64));
	for (int g = 0; g < p->spec.ngroups; g++)
		if (p->spec.group[g].image)
			sift_f2_pull_image_group(p, g);
		else
			begin_group(p, g);
	for (uint32 w = 0; w < words; w++)
		p->poison[w] &= p->live[w];
}

static bool
live_any(const SiftF2Pull *p)
{
	uint64		any = 0;

	for (uint32 w = 0; w < (p->n + 63) / 64; w++)
		any |= p->live[w];
	return any != 0;
}

static bool
live_slice_any(const uint64 *live, uint16 off, uint16 cnt)
{
	const uint32 w0 = off >> 6;
	const uint32 nw = (cnt + 63) >> 6;
	uint64		any = 0;

	Assert((off & 63) == 0);
	for (uint32 w = 0; w < nw; w++)
	{
		uint64		bits = live[w0 + w];

		if ((w + 1) * 64 > cnt)
			bits &= (UINT64CONST(1) << (cnt - w * 64)) - 1;
		any |= bits;
	}
	return any != 0;
}

static void
init_live(SiftF2Pull *p, const uint64 *dead)
{
	const uint32 words = (p->n + 63) / 64;

	p->live = palloc0((Max(words, SIFT_CFILT_WORDS) + 1) * sizeof(uint64));
	for (uint32 w = 0; w < words; w++)
	{
		uint64		bits = dead != NULL ? ~dead[w] : ~UINT64CONST(0);

		if ((w + 1) * 64 > p->n)
			bits &= (UINT64CONST(1) << (p->n - w * 64)) - 1;
		p->live[w] = bits;
	}
}

static void
apply_pending_deletes(SiftF2Pull *p)
{
	const uint32 words = (p->n + 63) / 64;
	const bool	any_tid = p->is_slab || sift_cdi_gran_remaps(p->gm) || (p->px != NULL && sift_pdel_idx_may_hit_granule(p->px, &p->tix[p->g]));

	if (p->px == NULL || !any_tid)
		return;
	for (uint32 w = 0; w < words; w++)
		for (uint64 bits = p->live[w]; bits != 0; bits &= bits - 1)
		{
			const uint32 r = w * 64 + (uint32) __builtin_ctzll(bits);

			if (sift_pdel_idx_has(p->px, p->tids[r]))
				p->live[w] &= ~(UINT64CONST(1) << (r & 63));
		}
}

static void
finish_live(SiftF2Pull *p, const uint64 *dead)
{
	init_live(p, dead);
	apply_pending_deletes(p);
}

/* a live row whose array the columns cannot hold: the consumer reads it from the heap, so the zones of the elements say nothing of it */
static bool
live_poison(const SiftF2Pull *p)
{
	for (uint32 w = 0; w < (p->n + 63) / 64; w++)
		if (p->live[w] & p->poison[w])
			return true;
	return false;
}

/* what the zones and the dictionaries of the element leaves say of the elements of the granule */
static SiftF2ElemVerdict
elems_ruled_out(const SiftF2Pull *p)
{
	return p->spec.nelem_pred > 0 && p->grp[0].has_layout ? sift_f2_pull_prune_elems(&p->prune, &p->gv, p->g, p->grp[0].n_elems) : SIFT_F2_ELEMS_MAYBE;
}

/* no element: every row has empty arrays, and the elements are not read; the rows a layout cannot hold are still the consumer's */
static void
empty_layout(SiftF2Pull *p)
{
	const SiftArrayLayout zero = zero_layout(p);

	for (int g = 0; g < p->spec.ngroups; g++)
	{
		p->grp[g].lay = zero;
		p->grp[g].n_elems = 0;
	}
}

/* A granule of the part, row-pruned before loading _tid, array layouts, and body chunks; false: not read into batches */
static bool
begin_granule(SiftF2Pull *p)
{
	const SiftDvGran *dg = p->dv != NULL ? sift_dv_granule(p->dv, p->g) : NULL;
	uint64		dead[SIFT_DV_MASK_WORDS];
	bool		any_dead = false;
	SiftF2ElemVerdict elems;
	MemoryContext old;
	uint64	   *tids;

	sift_f2_pull_reset_granule(p);
	old = MemoryContextSwitchTo(p->gcx);
	p->is_slab = false;
	p->slab_visible = false;
	sift_lazy_granule_open_desc(p->index, p->part, p->g, &p->dir[p->g], &p->lg);
	p->gv = sift_granule_open_part(p->index, p->part, p->lg.rec, p->lg.gd.data_len, &p->lg.gd);
	p->n = p->lg.gd.nrows;
	p->off = 0;
	if (dg != NULL)
		any_dead = sift_dv_mask64(dg, p->snap, dead) > 0;
	if (any_dead)
		p->stats.dirty_rows += p->n;
	init_live(p, any_dead ? dead : NULL);
	if (!live_any(p))
	{
		p->stats.granules_read++;
		MemoryContextSwitchTo(old);
		return false;
	}
	sift_f2_pull_prune_rows(&p->prune, &p->lg, &p->gv, p->g, p->live);
	if (!live_any(p))
	{
		p->stats.granules_read++;
		MemoryContextSwitchTo(old);
		return false;
	}
	sift_lazy_granule_load(p->index, &p->lg, p->chunks, head_chunks(p, p->chunks));
	tids = palloc(Max(p->n, 1) * sizeof(uint64));
	sift_granule_tids(&p->gv, tids);
	p->gm = sift_f2_delta_ops.changes(p->cd, p->g);
	if (p->gm != NULL)
		sift_cdi_remap_tids(p->gm, tids, p->n);
	p->tids = tids;
	apply_pending_deletes(p);
	if (!live_any(p))
	{
		p->stats.granules_read++;
		MemoryContextSwitchTo(old);
		return false;
	}
	if (p->spec.ngroups > 0)
	{
		begin_layout(p);
		if (p->gm != NULL)
		{
			SiftColDeltaPatchIter it;
			const SiftColDeltaPatch *de;

			sift_col_delta_patches_all(&it, p->gm);
			while ((de = sift_col_delta_patch_next(&it)) != NULL)
			{
				if (de->row_ordinal >= p->n)
					continue;
				bool		touches = false;

				for (int g = 0; !touches && g < p->spec.ngroups; g++)
				{
					const int16 gl = p->spec.group[g].leaf;

					if (p->spec.group[g].image != 0)
						continue;
					if ((de->flags & SIFT_CDCOL_GROUP_REPLACE) != 0 || (gl >= 0 && de->attnum == gl + 1))
						touches = true;
					for (int c = 0; !touches && c < p->spec.group[g].nchild; c++)
					{
						const int16 cl = p->spec.group[g].child[c].leaf;

						if (cl >= 0 && de->attnum == cl + 1)
							touches = true;
					}
				}
				if (touches)
					p->poison[de->row_ordinal >> 6] |= UINT64CONST(1) << (de->row_ordinal & 63);
			}
		}
	}
	elems = elems_ruled_out(p);
	if (elems != SIFT_F2_ELEMS_MAYBE && !live_poison(p))
	{
		if (elems == SIFT_F2_ELEMS_NONE_DICT)
			p->stats.granules_elem_dict_skipped++;
		else
			p->stats.granules_elem_skipped++;
		MemoryContextSwitchTo(old);
		return false;
	}
	if (elems != SIFT_F2_ELEMS_MAYBE)
	{
		empty_layout(p);
		p->stats.granules_elem_elided++;
	}
	sift_lazy_granule_load(p->index, &p->lg, p->chunks, body_chunks(p, p->chunks));
	if (p->spec.ngroups > 0)
	{
		elem_rows(p);
		sift_f2_pull_decode_groups(p);
	}
	p->stats.granules_read++;
	MemoryContextSwitchTo(old);
	return true;
}

static void
begin_slab(SiftF2Pull *p)
{
	const SiftF2Rel *f = sift_f2_rel(p->index);
	MemoryContext old;

	sift_f2_pull_reset_granule(p);
	old = MemoryContextSwitchTo(p->gcx);
	p->slab_pending = false;
/* check-memory: allow bounded to one micro-slab: SIFT_L0_SLAB_MAX_PAGES pages */
	p->rb = sift_rowbuf_new(&f->spec);
	const bool	href = sift_f2_pull_read_slab(p, f);

	p->is_slab = true;
	p->slab_visible = p->snap != NULL && href;
	p->gm = NULL;
	p->n = p->rb->n;
	p->off = 0;
	p->tids = p->rb->tid;
	finish_live(p, NULL);
	p->poison = palloc((((p->n + 63) / 64) + 1) * sizeof(uint64));
	memset(p->poison, 0xff, (((p->n + 63) / 64) + 1) * sizeof(uint64));
	for (int g = 0; g < p->spec.ngroups; g++)
		sift_f2_pull_no_layout(p, g);
	MemoryContextSwitchTo(old);
}

static bool
pull_gen_skipped(const uint64 *gens, int n, uint64 gen)
{
	int			lo = 0,
				hi = n;

	while (lo < hi)
	{
		const int	mid = lo + ((hi - lo) >> 1);

		if (gens[mid] < gen)
			lo = mid + 1;
		else
			hi = mid;
	}
	return lo < n && gens[lo] == gen;
}

/* the next granule, slab or part; false at the end of the index */
static bool
advance(SiftF2Pull *p)
{
	for (;;)
	{
		if (p->part != NULL && sift_f2_pull_next_granule(p))
		{
			if (begin_granule(p))
				return true;
			continue;
		}
		if (p->spec.gran_bail != NULL && *p->spec.gran_bail)
			return false;
		p->part = NULL;
		if (p->slab_pending)
		{
			begin_slab(p);
			if (p->n > 0)
				return true;
			continue;
		}
		if (p->e != NULL && p->pi < p->list->nparts)
		{
			if (pull_gen_skipped(p->spec.skip_gens, p->spec.nskip_gens, p->list->parts[p->pi].part_gen) ||
				sift_f2_pull_prune_part(&p->prune, p->e, &p->list->parts[p->pi], &p->stats))
			{
				p->pi++;
				p->stats.parts_skipped++;
			}
			else
				begin_part(p);
			continue;
		}
		if (p->ent >= p->plan->npartitions)
			return false;
		if (sift_f2_pull_prune_entry(&p->prune, &p->plan->partitions[p->ent]))
		{
			p->ent++;
			p->stats.partitions_skipped++;
			continue;
		}
		begin_entry(p);
	}
}

static void
fill_elems(SiftF2Pull *p, int g, uint16 off, uint16 cnt)
{
	const PullGroup *gr = &p->grp[g];
	SiftF2ElemStream *es = &p->es[g];

	es->layout = (SiftArrayLayout) {.n_parents = cnt,.n_elems = gr->lay.n_elems,.block_elem_off = gr->lay.block_elem_off + off / 64,.lengths = gr->lay.lengths + off,.offsets = gr->lay.offsets + off};
	es->n_elems = gr->n_elems;
	es->elem_lo = gr->has_layout ? gr->lay.offsets[off] : 0;
	es->elem_hi = gr->has_layout ? gr->lay.offsets[off + cnt] : 0;
	es->gcx_gen = p->gcx_gen;
	for (int c = 0; c < p->spec.group[g].nchild; c++)
	{
		es->child_data[c] = gr->child_data[c];
		es->child_valid[c] = gr->child_valid[c];
		es->child_type[c] = gr->child_type[c];
		es->child_dict[c] = gr->child_dict[c];
		SIFT_INVARIANT(es->child_dict[c] == NULL || es->child_dict[c]->gcx_gen == es->gcx_gen || es->child_dict[c]->part,
					   "an element dictionary of the granule is of the granule, or of its part");
	}
	es->poison = p->poison + off / 64;
	es->doc_valid = gr->doc_valid + off / 64;
}

static const SiftF2PullHost index_host = {.advance = advance,.fill_slice = sift_f2_pull_index_fill_slice,.payload = sift_f2_pull_index_payload};

const char *
sift_f2_pull_payload(SiftF2Pull *p, int i, uint16 row, uint32 *len)
{
	const SiftVec *v = &p->vec[i];

	if (v->valid == NULL || ((v->valid[row >> 6] >> (row & 63)) & 1))
		return NULL;
	return p->host->payload(p, i, (uint32) p->slice_off + row, len);
}

const SiftF2ExtBatch *
sift_f2_pull_next(SiftF2Pull *p)
{
	uint16		cnt;
	uint16		off;

	for (;;)
	{
		while (p->off >= p->n)
		{
			CHECK_FOR_INTERRUPTS();
			if (!p->host->advance(p))
				return NULL;
		}
		off = (uint16) p->off;
		cnt = (uint16) Min(SIFT_VEC_LEN, p->n - p->off);
		p->off += cnt;
		if (live_slice_any(p->live, off, cnt))
			break;
	}
	p->slice_off = off;
	p->host->fill_slice(p, off, cnt);
	p->out = (SiftF2ExtBatch) {.n = cnt,.col = p->vec,.masks = p->masks,.tid = p->tids + off,.live = p->live + off / 64,.visible = p->host->visible || (p->is_slab && p->slab_visible),.part = p->part != NULL ? p->pd : NULL,.granule = p->g};
	if (p->spec.ngroups > 0)
	{
		for (int g = 0; g < p->spec.ngroups; g++)
			fill_elems(p, g, off, cnt);
		p->out.elem = p->es;
	}
	return &p->out;
}
