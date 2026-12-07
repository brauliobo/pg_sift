/*
 * col/f2/proj/build.c - the projections of a relation of format major 2 bound to its parts: the columns a spec may name, the shape of the parts of a projection, the rows of a base
 * part, and the refresh that writes the projection parts of the base parts that have none and commits them with their links.
 *
 * A refresh of a partition builds its projection parts without the partition's part lock, which would stop every writer of the partition for as long as the build: it takes the lock for the
 * commit, finds then which base parts are still there with the deletion vector they were built over (every commit that drops parts or changes a deletion vector takes the same lock) and links
 * those only, the others are released; the commit that adds the projection parts is an edit of the partition with no part change, only a delta of the projection directory.
 */
#include "core/host.h"

#include "access/htup_details.h"
#include "catalog/pg_type_d.h"
#include "commands/vacuum.h"
#include "utils/lsyscache.h"
#include "storage/lmgr.h"

#include "col/f2/agg/proj/pred.h"
#include "col/f2/cache.h"
#include "col/f2/compact/compact.h"
#include "col/f2/del/delvec.h"
#include "col/f2/del/delvec_delta.h"
#include "col/f2/part/idx.h"
#include "col/f2/proj/overlay.h"
#include "col/f2/proj/proj.h"
#include "col/f2/store/store.h"
#include "col/f2/part/format.h"
#include "core/crash_point.h"
#include "core/compat.h"
#include "core/f2/fsm/fsm.h"
#include "core/f2/fsm/release_guard.h"
#include "core/horizon.h"
#include "core/limits.h"
#include "core/maint/pace.h"
#include "core/memtrack.h"
#include "core/part_lock.h"

void
sift_proj_part_spec(const SiftF2Store *store, const SiftProjSpec *s, const SiftProjColumns *cols, SiftProjPartSpec *out)
{
	memset(out, 0, sizeof(*out));
	out->nlay = sift_proj_layout(s, cols, out->lay);
	for (int i = 0; i < out->nlay; i++)
	{
		bool		value = out->lay[i].role == SPR_KEY || out->lay[i].role == SPR_INCLUDE || out->lay[i].role == SPR_MIN || out->lay[i].role == SPR_MAX;

		out->kinds[i] = out->lay[i].kind;
		out->hints[i] = value ? store->hints[out->lay[i].leaf] : SIFT_CHINT_AUTO;
		out->scales[i] = value ? store->scales[out->lay[i].leaf] : 0;
	}
	out->spec.ncols = out->nlay;
	out->spec.kinds = out->kinds;
	out->spec.hints = out->hints;
	out->spec.scales = out->scales;
	out->spec.nsort = s->nkeys;
	out->spec.sort_cols = out->sort;
	for (int i = 0; i < s->nkeys; i++)
	{
		out->sort[i] = i;
		out->spec.sort_flags[i] = (s->key[i].desc ? SIFT_KEY_DESC : 0) | (s->key[i].nulls_first ? SIFT_KEY_NULLS_FIRST : 0);
	}
}

SiftProjColumns
sift_proj_columns_of_store(Relation rel, const SiftF2Store *store)
{
	TupleDesc	td = RelationGetDescr(rel);
	SiftProjColumn *col = palloc0(Max(store->ncols, 1) * sizeof(SiftProjColumn));

	for (int l = 0; l < store->ncols; l++)
	{
		int			attno = store->leaf_attno[l];
		bool		own = attno >= 1 && attno <= td->natts;
		Form_pg_attribute att = TupleDescAttr(td, own ? attno - 1 : 0);
		bool		keyed = store->key_leaf != NULL && store->key_leaf[l];
		bool		grouped = store->parent != NULL && store->parent[l] >= 0;
		bool		plain = own && !keyed && !grouped && att->atttypid != JSONBOID && !type_is_array(att->atttypid);

		col[l].name = plain ? pstrdup(NameStr(att->attname)) : psprintf("#%d", l);
		col[l].kind = store->kinds[l];
		col[l].usable = plain;
		col[l].time = !plain ? SPT_NONE : att->atttypid == TIMESTAMPOID ? SPT_TIMESTAMP : att->atttypid == DATEOID ? SPT_DATE : att->atttypid == TIMESTAMPTZOID ? SPT_TIMESTAMPTZ : SPT_NONE;
		col[l].numeric = plain && att->atttypid == NUMERICOID;
		col[l].scale = col[l].numeric ? store->scales[l] : 0;
		col[l].boolean = plain && att->atttypid == BOOLOID;
	}
	return (SiftProjColumns) {store->ncols, col};
}

/* The projection parts a refresh built for one projection, and the parts of the projection they replace (candidates: a replaced part goes only when the part that replaces it is committed) */
typedef struct Built
{
	uint64	   *cand_proj;
	uint64	   *cand_src;
	int			ncand;
	uint64	   *drop_proj;
	uint64	   *drop_src;
	int			ndrop;
	SiftPartDesc *parts;
	SiftProjLink *links;
	int			n;
	int			cap;
	uint16		proj_id;
	SiftUncommittedGuard *guard;
} Built;

static void
built_add(Built *b, SiftPartDesc part, SiftProjLink link)
{
	if (b->n == b->cap)
	{
		b->cap = Min(Max(b->cap * 2, 16), (int) (MaxAllocSize / sizeof(SiftPartDesc)));
		/* check-memory: allow the projection parts of one partition refresh */
		b->parts = b->parts != NULL ? repalloc(b->parts, b->cap * sizeof(SiftPartDesc)) : palloc(b->cap * sizeof(SiftPartDesc));
		/* check-memory: allow the projection links of one partition refresh */
		b->links = b->links != NULL ? repalloc(b->links, b->cap * sizeof(SiftProjLink)) : palloc(b->cap * sizeof(SiftProjLink));
	}
	b->parts[b->n] = part;
	b->links[b->n++] = link;
	if (b->guard != NULL)
		sift_uncommitted_guard_track_part(b->guard, &part, SIFT_PROJ_PART_ID);
}

typedef struct BuildRows
{
	Relation	rel;
	const SiftManifestProjRef *ref;
	const SiftProjSpec *spec;
	const SiftProjColumns *cols;
	const SiftProjPartSpec *pps;
	const SiftPartDesc *base;
	SiftProjCube *cube;
	MemoryContext cube_cx;		/* what the cube holds: it is made and fed in it, so that its size is the size of the context */
	SiftRowBuf *out;
	SiftCell   *cells;
	const SiftProjPred *where;
	Built	   *built;
	int			ncols;
	uint64		budget;
	uint32		added;
	bool		where_exc;		/* a row holds a value its WHERE could not judge, or a key, measure or FILTER of it an exception tag: the part is read from its base part */
} BuildRows;

static void
add_out_row(BuildRows *b, uint64 tid, const SiftCell *cells)
{
	uint8		key[SIFT_BOUND_BYTES];

	sift_row_key(&b->pps->spec, cells, tid, key);
	sift_rowbuf_add(b->out, tid, FrozenTransactionId, 0, 0, key, cells, NULL);
}

static void
flush_out_part(BuildRows *b)
{
	MemoryContext write_cx;
	MemoryContext old;
	SiftColIn  *in;
	uint64		gen;
	SiftRows	rowset;
	SiftCompressTier tier;
	SiftPartDesc part;
	SiftProjLink link;

	if (b->out->n == 0)
		return;
	write_cx = sift_mem_allocset_create(CurrentMemoryContext, "sift projection write");
	old = MemoryContextSwitchTo(write_cx);
	in = palloc(b->pps->nlay * sizeof(SiftColIn));
	gen = sift_manifest_new_gen(b->rel, 1);
	sift_rowbuf_sort(b->out, &b->pps->spec);
	/* STOR[STOR-COL-03]: the projection part inherits the base part level and tier (cold base: cold codecs) */
	tier = b->base->level >= SIFT_MAX_PART_LEVEL ? SIFT_TIER_COLD_L2 : SIFT_TIER_WARM_L1;
	(void) sift_rowbuf_cluster(b->out, &b->pps->spec, tier);
	rowset = sift_rowbuf_rows(b->out, in, &b->pps->spec);
	rowset.bulk_tail = true;
	part = sift_part_write_rows(b->rel, SIFT_PROJ_PART_ID, gen, Max(b->base->level, 1), tier, &rowset);
	link = sift_proj_link_make(b->ref, b->spec, b->base, gen, b->where_exc);
	MemoryContextSwitchTo(old);
	MemoryContextDelete(write_cx);
	built_add(b->built, part, link);
	sift_rowbuf_free(b->out);
	b->out = sift_rowbuf_new(&b->pps->spec);
	sift_mem_release_os(b->budget);
}

static bool
add_cube_rows(void *arg, const SiftCell *rows, uint64 first, int n, int ncols)
{
	BuildRows   *b = arg;

	for (int g = 0; g < n; g++)
	{
		if (b->out->n > 0 && b->out->mem_bytes >= b->budget)
			flush_out_part(b);
		add_out_row(b, first + (uint64) g + 1, rows + (Size) g * ncols);
	}
	return true;
}

static bool
cube_over(const BuildRows *b)
{
	return MemoryContextMemAllocated(b->cube_cx, true) > b->budget;
}

static void
flush_cube(BuildRows *b)
{
	MemoryContext old;

	if (sift_proj_cube_size(b->cube) > 0)
	{
		(void) sift_proj_cube_rows(b->cube, add_cube_rows, b);
		flush_out_part(b);
	}
	MemoryContextReset(b->cube_cx);
	old = MemoryContextSwitchTo(b->cube_cx);
	b->cube = sift_proj_cube_new(b->spec, b->cols);
	MemoryContextSwitchTo(old);
	b->added = 0;
	sift_mem_release_os(b->budget);
}

static void
build_row(BuildRows *b, const SiftRowBuf *rows, int r)
{
	for (int c = 0; c < b->ncols; c++)
		b->cells[c] = sift_rowbuf_cell(rows, c, r);
	if (b->spec->nwhere > 0)
	{
		b->where_exc |= !sift_proj_preds_decidable(b->where, b->spec->nwhere, b->cells);
		if (!sift_proj_preds_pass(b->where, b->spec->nwhere, b->cells))
			return;
	}
	b->where_exc |= !sift_proj_spec_row_decidable(b->spec, b->cells);
	if (b->cube != NULL)
	{
		MemoryContext old = MemoryContextSwitchTo(b->cube_cx);

		(void) sift_proj_cube_add(b->cube, b->cells, 1);
		MemoryContextSwitchTo(old);
		if ((++b->added & 255) == 0 && cube_over(b))
			flush_cube(b);
	}
	else
	{
		SiftCell   *kept = palloc(b->pps->nlay * sizeof(SiftCell));

		if (b->out->n > 0 && b->out->mem_bytes >= b->budget)
			flush_out_part(b);
		for (int i = 0; i < b->pps->nlay; i++)
			kept[i] = b->cells[b->pps->lay[i].leaf];
		add_out_row(b, rows->tid[r], kept);
		pfree(kept);
	}
}

/* A base part written under another schema of the table (a column added, dropped or retyped since) holds its columns elsewhere than the leaves of the store: it is projected once a compaction has written it again */
static bool
has_schema_of_store(Relation rel, const SiftF2Store *store, const SiftPartDesc *base, uint32 part_id)
{
	return store->host->build_col_map == NULL || store->host->build_col_map(store, rel, sift_part_open_desc(rel, base, part_id), CurrentMemoryContext) == NULL;
}

/*
 * The projection part(s) of one base part, written and their links made, in the memory context the caller resets after it. Both AGG and SORT projections flush and split into parts
 * whenever their in-memory buffer reaches the budget, so large base parts are never abandoned and re-scanned.
 */
static void
write_part(Relation rel, const SiftF2Store *store, const SiftManifestProjRef *ref, const SiftProjSpec *spec, const SiftProjColumns *cols, const SiftProjPartSpec *pps,
		   const SiftPartDesc *base, uint32 base_part_id, uint64 budget, Built *built)
{
	BuildRows	b = {.rel = rel,.ref = ref,.spec = spec,.cols = cols,.pps = pps,.base = base,.cube_cx = sift_mem_allocset_create(CurrentMemoryContext, "sift projection cube"),
		.out = sift_rowbuf_new(&pps->spec),.cells = palloc(Max(store->ncols, 1) * sizeof(SiftCell)),.built = built,.ncols = store->ncols,.budget = budget};
	SiftProjCursor *cur = sift_proj_cursor_open(rel, base, base_part_id, &store->spec, false);
	const SiftRowBuf *rows;
	int			r;
	int			start_n = built->n;

	b.where = sift_proj_compile_preds(CurrentMemoryContext, spec->where, spec->nwhere);
	if (spec->kind == SIFT_PROJ_AGG)
	{
		MemoryContext old = MemoryContextSwitchTo(b.cube_cx);

		b.cube = sift_proj_cube_new(spec, cols);
		MemoryContextSwitchTo(old);
	}
	while (sift_proj_cursor_next(cur, &rows, &r))
		build_row(&b, rows, r);
	sift_proj_cursor_close(cur);
	if (b.cube != NULL)
	{
		if (sift_proj_cube_size(b.cube) > 0)
			flush_cube(&b);
	}
	else if (b.out->n > 0)
		flush_out_part(&b);
	if (b.where_exc)
		for (int i = start_n; i < built->n; i++)
			built->links[i].flags |= SIFT_PROJLINK_HAS_WHERE_EXC;
}

static void
refresh_projection(Relation rel, const SiftF2Store *store, const SiftProjColumns *cols, const SiftManifestProjRef *ref, const SiftProjSpec *spec, const SiftPartDesc *base, int nbase,
				   uint64 base_part_id, uint64 budget, Built *out)
{
	SiftProjParts cur = sift_manifest_read_proj_parts(rel, ref);
	SiftProjRefreshPlan plan = sift_proj_refresh_plan(ref, base, nbase, &cur);
	SiftProjPartSpec *pps = palloc(sizeof(SiftProjPartSpec));
	MemoryContext part_cx = sift_mem_allocset_create(CurrentMemoryContext, "sift projection part");
	SiftPartGenIndex by_gen;

	sift_proj_part_spec(store, spec, cols, pps);
	out->cap = Max(plan.nbuild, 1);
	out->parts = palloc(out->cap * sizeof(SiftPartDesc));
	out->links = palloc(out->cap * sizeof(SiftProjLink));
	out->proj_id = ref->proj_id;
	sift_part_gen_idx_init(&by_gen, base, nbase);
	for (int i = 0; i < plan.nbuild; i++)
	{
		MemoryContext old = MemoryContextSwitchTo(part_cx);
		const SiftPartDesc *base_part = sift_part_gen_idx_find(&by_gen, plan.build_gens[i]);

		sift_vacuum_delay_point();
		if (has_schema_of_store(rel, store, base_part, (uint32) base_part_id))
			write_part(rel, store, ref, spec, cols, pps, base_part, (uint32) base_part_id, budget, out);

		MemoryContextSwitchTo(old);
		MemoryContextReset(part_cx);
		sift_f2_pace_pay();
	}
	MemoryContextDelete(part_cx);
	sift_part_gen_idx_free(&by_gen);
	out->ncand = plan.ndrop;
	out->cand_proj = memcpy(palloc(Max(plan.ndrop, 1) * sizeof(uint64)), plan.drop_proj_gens, plan.ndrop * sizeof(uint64));
	out->cand_src = memcpy(palloc(Max(plan.ndrop, 1) * sizeof(uint64)), plan.drop_src_gens, plan.ndrop * sizeof(uint64));
	sift_proj_refresh_plan_free(&plan);
}

/* What the refresh of a partition read of its base parts before it built from them: a projection part is linked only to a base part that is still there with the deletion vector it was built over */
static SiftProjBaseSnap
base_snap(Relation rel, SiftPartDesc *parts, int nparts)
{
	SiftProjBaseSnap s;
	uint32	   *dv_len = palloc0(Max(nparts, 1) * sizeof(uint32));

	for (int i = 0; i < nparts; i++)
		dv_len[i] = sift_dv_refresh_desc(rel, &parts[i]);
	sift_proj_base_snap_init_idx(&s, parts, nparts, dv_len);
	return s;
}

typedef struct NameRefIdx
{
	const char *name;
	int			idx;
} NameRefIdx;

static int
name_idx_cmp(const void *a, const void *b)
{
	return strcmp(((const NameRefIdx *) a)->name, ((const NameRefIdx *) b)->name);
}

/* The parts built from a base part that changed since are kept in discard (for release after commit), the others stay; the parts of the projection they replace go with them */
static void
keep_unchanged(Built *b, const SiftProjBaseSnap *was, const SiftProjBaseSnap *now, SiftUncommittedGuard *discard)
{
	SiftU64Set	built_src;
	int			kept = 0;

	for (int k = 0; k < b->n; k++)
	{
		if (sift_proj_base_unchanged(was, now, b->links[k].src_gen))
		{
			b->parts[kept] = b->parts[k];
			b->links[kept++] = b->links[k];
		}
		else
			sift_uncommitted_guard_track_part(discard, &b->parts[k], SIFT_PROJ_PART_ID);
	}
	b->n = kept;
	b->ndrop = 0;
	b->drop_proj = palloc(Max(b->ncand, 1) * sizeof(uint64));
	b->drop_src = palloc(Max(b->ncand, 1) * sizeof(uint64));
	sift_u64_set_init(&built_src, b->n);
	for (int k = 0; k < b->n; k++)
		sift_u64_set_add(&built_src, b->links[k].src_gen);
	for (int i = 0; i < b->ncand; i++)
		if (sift_u64_set_has(&built_src, b->cand_src[i]))
		{
			b->drop_proj[b->ndrop] = b->cand_proj[i];
			b->drop_src[b->ndrop++] = b->cand_src[i];
		}
	sift_u64_set_free(&built_src);
}

static const SiftProjDef *
def_of(const SiftProjDef *defs, int ndefs, const SiftManifestProjRef *ref)
{
	for (int i = 0; i < ndefs; i++)
		if (strcmp(defs[i].name, ref->name) == 0 && defs[i].spec_ok && defs[i].hash == ref->spec_hash)
			return &defs[i];
	return NULL;
}

/*
 * The partition is projected as it is found: no row of it is held up for the build, and the part lock is taken for the commit only, which first finds what changed since. The parts it reads
 * stay out of the reclaim through the xmin of this backend, or under the read guard where that xmin leaves the horizon (VACUUM): the build reuses the extents freed before it either way
 */
static int
refresh_partition(Relation rel, const SiftF2Store *store, const SiftProjColumns *cols, const SiftProjDef *defs, int ndefs, const SiftPartitionEntry *entry)
{
	uint64		budget = (uint64) sift_limit_or(proj_cube_budget, sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 2));
	SiftManifestRead mr;
	SiftColMetaPageData meta;
	SiftManifestProjRef *refs;
	int			nrefs,
				nbase,
				nnow,
				nd = 0,
				built = 0;
	SiftPartDesc *base,
			   *now;
	SiftProjBaseSnap was,
				after;
	SiftProjDelta *deltas;
	Built	   *bs = NULL;
	bool volatile guarded = sift_horizon_read_guard(rel);
	volatile bool committed = false;
	volatile bool part_locked = false;
	SiftUncommittedGuard guard;
	SiftUncommittedGuard discard;
	MemoryContext old_cx = CurrentMemoryContext;

	sift_uncommitted_guard_init(&guard, rel);
	sift_uncommitted_guard_init(&discard, rel);
	PG_TRY();
	{
		mr = sift_manifest_read_range(rel, entry->key_lo, entry->key_hi);
		meta = sift_col_meta_read(rel);
		refs = sift_manifest_read_projs(rel, &meta, &nrefs);
		if (mr.n == 1 && mr.entries[0].part_id == entry->part_id && nrefs > 0 && !(mr.entries[0].flags & SIFT_PARTENTRY_HAS_COL_DELTA))
		{
			bs = palloc0(nrefs * sizeof(Built));
			base = sift_manifest_read_parts(rel, &mr.entries[0], &nbase);
			was = base_snap(rel, base, nbase);
			for (int i = 0; i < nrefs; i++)
			{
				const SiftProjDef *def = refs[i].state == SIFT_PROJ_STALE ? NULL : def_of(defs, ndefs, &refs[i]);

				bs[i].guard = &guard;
				if (def != NULL)
					refresh_projection(rel, store, cols, &refs[i], &def->spec, base, nbase, entry->part_id, budget, &bs[i]);
			}
		}
	}
	PG_CATCH();
	{
		ErrorData  *edata;

		MemoryContextSwitchTo(old_cx);
		edata = CopyErrorData();
		FlushErrorState();
		sift_horizon_read_unguard(rel, guarded);
		HOLD_INTERRUPTS();
		sift_uncommitted_guard_abort_quiet(&guard);
		RESUME_INTERRUPTS();
		ReThrowError(edata);
	}
	PG_END_TRY();
	sift_horizon_read_unguard(rel, guarded);
	if (bs == NULL)
	{
		sift_uncommitted_guard_disarm(&guard);
		sift_uncommitted_guard_disarm(&discard);
		return 0;
	}
	PG_TRY();
	{
		LockPage(rel, SIFT_PART_LOCK_BLKNO(entry->part_id), ExclusiveLock);
		part_locked = true;
		mr = sift_manifest_read_range(rel, entry->key_lo, entry->key_hi);
		now = mr.n == 1 && mr.entries[0].part_id == entry->part_id && !(mr.entries[0].flags & SIFT_PARTENTRY_HAS_COL_DELTA) ? sift_manifest_read_parts(rel, &mr.entries[0], &nnow) : NULL;
		after = base_snap(rel, now, now != NULL ? nnow : 0);
		deltas = palloc(nrefs * sizeof(SiftProjDelta));
		for (int i = 0; i < nrefs; i++)
		{
			if (bs[i].parts != NULL)
				keep_unchanged(&bs[i], &was, &after, &discard);
			if (bs[i].n == 0)
				continue;
			deltas[nd++] = (SiftProjDelta) {.proj_id = refs[i].proj_id,.drop_proj_gens = bs[i].drop_proj,.ndrop_parts = bs[i].ndrop,.add_parts = bs[i].parts,.nadd_parts = bs[i].n,
											.drop_src_gens = bs[i].drop_src,.ndrop_links = bs[i].ndrop,.add_links = bs[i].links,.nadd_links = bs[i].n};
			built += bs[i].n;
		}
		sift_proj_base_snap_free(&was);
		sift_proj_base_snap_free(&after);
		if (nd > 0)
		{
			SiftManifestProjUpdate upd = {.deltas = deltas,.ndeltas = nd};
			SiftManifestEdit e = {.part_id = entry->part_id,.key_lo = entry->key_lo,.update_projs = &upd,.committed = &committed};

			SIFT_CRASH_POINT(f2_proj_refresh_post_p1_pre_p2);
			sift_manifest_commit(rel, &e);
			committed = true;
			sift_uncommitted_guard_disarm(&guard);
		}
		else
		{
			/* Nothing to commit: every built part was discarded and must be released. */
			sift_uncommitted_guard_abort_quiet(&guard);
			sift_uncommitted_guard_disarm(&discard);
		}
		UnlockPage(rel, SIFT_PART_LOCK_BLKNO(entry->part_id), ExclusiveLock);
		part_locked = false;
	}
	PG_CATCH();
	{
		ErrorData  *edata;

		MemoryContextSwitchTo(old_cx);
		edata = CopyErrorData();
		FlushErrorState();
		if (part_locked)
			UnlockPage(rel, SIFT_PART_LOCK_BLKNO(entry->part_id), ExclusiveLock);
		HOLD_INTERRUPTS();
		if (committed)
		{
			sift_uncommitted_guard_disarm(&guard);
			sift_uncommitted_guard_abort_quiet(&discard);
		}
		else
		{
			sift_uncommitted_guard_disarm(&discard);
			sift_uncommitted_guard_abort_quiet(&guard);
		}
		RESUME_INTERRUPTS();
		ReThrowError(edata);
	}
	PG_END_TRY();
	sift_uncommitted_guard_abort_quiet(&discard);
	return built;
}

static void
commit_directory(Relation rel, const SiftManifestProjUpdate *upd, volatile bool *committed)
{
	(void) sift_manifest_commit_directory(rel, &(SiftManifestEdit) {.update_projs = upd,.committed = committed});
}

static uint16
free_proj_id(const SiftManifestProjRef *refs, int nrefs)
{
	const int	max_id = (int) sift_limit(proj_id_max, SIFT_PROJ_ID_MAX);
	uint16		id = 1;

	for (int i = 0; i < nrefs && refs[i].proj_id == id; i++)
		id++;
	if (id > max_id)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("sift: the relation has the most projections there can be (%d)", max_id),
						errhint("Drop a projection with sift.drop_projection() before creating another.")));
	return id;
}

static void
register_projection(Relation rel, const char *name, const SiftProjSpec *spec, uint32 spec_hash)
{
	SiftColMetaPageData meta = sift_col_meta_read(rel);
	int			nrefs;
	SiftManifestProjRef *refs = sift_manifest_read_projs(rel, &meta, &nrefs);
	SiftProjDelta d = {.create = true};
	SiftManifestProjUpdate upd = {.deltas = &d, .ndeltas = 1};

	d.proj_id = free_proj_id(refs, nrefs);
	d.ref.proj_id = d.proj_id;
	d.ref.kind = spec->kind;
	d.ref.state = SIFT_PROJ_BUILDING;
	d.ref.spec_hash = spec_hash;
	d.ref.flags = sift_proj_spec_flags(spec);
	strlcpy(d.ref.name, name, sizeof(d.ref.name));
	commit_directory(rel, &upd, NULL);
}

static uint16
next_free_proj_id(const SiftManifestProjRef *refs, int nrefs, uint16 start_id, int *cursor)
{
	uint16		id = start_id;
	int			i = *cursor;

	while (i < nrefs)
	{
		if (refs[i].proj_id < id)
		{
			i++;
			continue;
		}
		if (refs[i].proj_id == id)
		{
			id++;
			i++;
			continue;
		}
		break;
	}
	if (id > SIFT_PROJ_ID_MAX)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("sift: the relation has the most projections there can be (%d)", SIFT_PROJ_ID_MAX),
				errhint("Drop a projection with sift.drop_projection() before creating another.")));
	*cursor = i;
	return id;
}

/*
 * The directory follows sift.projection_defs, which is transactional and the directory is not: unmatched or schema-stale projections are dropped and missing ones entered in one
 * coalesced directory commit instead of O(P) commits.
 */
static void
register_lost(Relation rel, const SiftProjDef *defs, int ndefs)
{
	SiftColMetaPageData meta = sift_col_meta_read(rel);
	int			nrefs;
	const SiftManifestProjRef *refs = sift_manifest_read_projs(rel, &meta, &nrefs);
	NameRefIdx *def_idx = palloc(Max(ndefs, 1) * sizeof(NameRefIdx));
	NameRefIdx *ref_idx = palloc(Max(nrefs, 1) * sizeof(NameRefIdx));
	bool	   *dropping = palloc0(Max(nrefs, 1) * sizeof(bool));
	uint16	   *drop_ids = palloc(Max(nrefs, 1) * sizeof(uint16));
	SiftProjDelta *deltas = palloc0(Max(ndefs, 1) * sizeof(SiftProjDelta));
	int			ndrop = 0,
				ndeltas = 0,
				cursor = 0;
	uint16		next_id = 1;

	for (int k = 0; k < ndefs; k++)
		def_idx[k] = (NameRefIdx) {defs[k].name, k};
	for (int i = 0; i < nrefs; i++)
		ref_idx[i] = (NameRefIdx) {refs[i].name, i};
	qsort(def_idx, ndefs, sizeof(NameRefIdx), name_idx_cmp);
	qsort(ref_idx, nrefs, sizeof(NameRefIdx), name_idx_cmp);
	for (int i = 0; i < nrefs; i++)
	{
		NameRefIdx	key = {.name = refs[i].name};
		const NameRefIdx *found = ndefs > 0 ? bsearch(&key, def_idx, (size_t) ndefs, sizeof(NameRefIdx), name_idx_cmp) : NULL;
		const SiftProjDef *def = found != NULL ? &defs[found->idx] : NULL;

		if (def == NULL || (def->spec_ok && def->hash != refs[i].spec_hash))
		{
			dropping[i] = true;
			drop_ids[ndrop++] = refs[i].proj_id;
		}
	}
	for (int i = 0; i < ndefs; i++)
	{
		NameRefIdx	key = {.name = defs[i].name};
		const NameRefIdx *found;
		bool		keep;

		if (!defs[i].spec_ok)
			continue;
		found = nrefs > 0 ? bsearch(&key, ref_idx, (size_t) nrefs, sizeof(NameRefIdx), name_idx_cmp) : NULL;
		keep = found != NULL && !dropping[found->idx];
		if (!keep)
		{
			uint16		pid = next_free_proj_id(refs, nrefs, next_id, &cursor);
			SiftProjDelta *d = &deltas[ndeltas++];

			next_id = pid + 1;
			d->create = true;
			d->proj_id = pid;
			d->ref.proj_id = pid;
			d->ref.kind = defs[i].spec.kind;
			d->ref.state = SIFT_PROJ_BUILDING;
			d->ref.spec_hash = defs[i].hash;
			d->ref.flags = sift_proj_spec_flags(&defs[i].spec);
			strlcpy(d->ref.name, defs[i].name, sizeof(d->ref.name));
		}
	}
	if (ndrop > 0 || ndeltas > 0)
	{
		SiftManifestProjUpdate upd = {.drop_ids = drop_ids, .ndrop = ndrop, .deltas = deltas, .ndeltas = ndeltas};

		commit_directory(rel, &upd, NULL);
		if (ndrop > 0)
			SIFT_CRASH_POINT(f2_proj_drop_post_p2);
	}
	pfree(def_idx);
	pfree(ref_idx);
	pfree(dropping);
	pfree(drop_ids);
	pfree(deltas);
}

/* Every projection still building once all partitions are refreshed is made ready in one coalesced directory commit */
static void
ready_built(Relation rel)
{
	SiftColMetaPageData meta = sift_col_meta_read(rel);
	int			nrefs;
	const SiftManifestProjRef *refs = sift_manifest_read_projs(rel, &meta, &nrefs);
	SiftProjDelta *deltas = palloc0(Max(nrefs, 1) * sizeof(SiftProjDelta));
	int			nd = 0;

	for (int i = 0; i < nrefs; i++)
		if (refs[i].state == SIFT_PROJ_BUILDING)
			deltas[nd++] = (SiftProjDelta) {.proj_id = refs[i].proj_id, .set_state = true, .state = SIFT_PROJ_READY};
	if (nd > 0)
	{
		SiftManifestProjUpdate upd = {.deltas = deltas, .ndeltas = nd};

		SIFT_CRASH_POINT(f2_proj_build_pre_commit);
		commit_directory(rel, &upd, NULL);
	}
	pfree(deltas);
}

int
sift_proj_refresh(Relation rel, const SiftF2Store *store)
{
	int			ndefs,
				built = 0;
	SiftProjColumns cols = sift_proj_columns_of_store(rel, store);
	SiftProjDef *defs = sift_proj_defs_load(rel, &cols, &ndefs);
	SiftManifestRead mr;
	MemoryContext partition_cx;

	register_lost(rel, defs, ndefs);
	if (sift_col_meta_read(rel).nprojs == 0)
		return 0;
	partition_cx = sift_mem_allocset_create(CurrentMemoryContext, "sift projection partition");
	mr = sift_manifest_read_range(rel, NULL, NULL);
	for (int i = 0; i < mr.n; i++)
	{
		MemoryContext old = MemoryContextSwitchTo(partition_cx);

		built += refresh_partition(rel, store, &cols, defs, ndefs, &mr.entries[i]);
		MemoryContextSwitchTo(old);
		MemoryContextReset(partition_cx);
		sift_f2_pace_pay();
	}
	MemoryContextDelete(partition_cx);
	ready_built(rel);
	sift_mem_release_os(sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1));
	return built;
}

/* from the registry in shared memory, which every commit of the projection directory updates: the planner of a relation without projections reads no block of it */
bool
sift_proj_relation_has(Relation rel)
{
	return (sift_f2_manifest_meta(rel).ro_compat_flags & SIFT_ROCOMPAT_PROJECTIONS) != 0;
}

SiftExtent *
sift_proj_part_extents(Relation rel, const SiftPartDesc *d, int *n)
{
	return sift_part_blocks(sift_part_open(rel, d->header_blk, d->part_gen, SIFT_PROJ_PART_ID), n);
}

void
sift_proj_create(Relation rel, const SiftF2Store *store, const char *name, const SiftProjSpec *spec, const SiftProjColumns *cols, const char *canonical)
{
	register_projection(rel, name, spec, sift_proj_spec_hash(canonical, spec, cols));
	(void) sift_proj_refresh(rel, store);
}

bool
sift_proj_drop(Relation rel, const char *name)
{
	SiftColMetaPageData meta = sift_col_meta_read(rel);
	int			nrefs;
	SiftManifestProjRef *refs = sift_manifest_read_projs(rel, &meta, &nrefs);
	const SiftManifestProjRef *ref = sift_proj_find(refs, nrefs, name);
	uint16		id;
	SiftManifestProjUpdate upd = {.drop_ids = &id, .ndrop = 1};

	if (ref == NULL)
		return false;
	id = ref->proj_id;
	commit_directory(rel, &upd, NULL);
	SIFT_CRASH_POINT(f2_proj_drop_post_p2);
	return true;
}

static const SiftManifestProjRef *
ref_by_id(const SiftManifestProjRef *refs, int nrefs, uint16 id)
{
	for (int i = 0; i < nrefs; i++)
		if (refs[i].proj_id == id)
			return &refs[i];
	return NULL;
}

/* The commit of a move: the directory is left as it is when the projection, the part or its link is gone by then (a compaction or a drop got there first); true when it was applied */
static bool
commit_move(Relation rel, SiftProjDelta *d, volatile bool *committed, volatile bool *applied_out)
{
	SiftManifestProjUpdate upd = {.deltas = d,.ndeltas = 1};
	volatile bool local_applied = false;
	volatile bool *applied = applied_out != NULL ? applied_out : &local_applied;

	d->move_if_present = true;
	d->move_applied = applied;
	commit_directory(rel, &upd, committed);
	return *applied;
}

bool
sift_proj_move_part(Relation rel, uint16 proj_id, uint64 proj_gen)
{
	SiftPartDesc moved = {0};
	SiftProjLink moved_link = {0};
	volatile bool joinable = false;
	uint64		gen = 0,
				granules,
				writer_bytes;
	SiftProjDelta delta;
	volatile bool committed = false;
	volatile bool applied = false;
	bool		moved_ok = false;
	MemoryContext old_cx = CurrentMemoryContext;

	sift_horizon_vacuum_read_begin(rel);
	PG_TRY();
	{
		SiftColMetaPageData meta = sift_col_meta_read(rel);
		int			nrefs;
		const SiftManifestProjRef *refs = sift_manifest_read_projs(rel, &meta, &nrefs);
		const SiftManifestProjRef *ref = ref_by_id(refs, nrefs, proj_id);
		SiftProjParts cur;
		const SiftPartDesc *d = NULL;
		SiftProjLink *link = NULL;
		SiftPart   *src;

		if (ref != NULL)
		{
			cur = sift_manifest_read_proj_parts(rel, ref);
			for (int i = 0; i < cur.nparts; i++)
				d = cur.parts[i].part_gen == proj_gen ? &cur.parts[i] : d;
			for (int i = 0; i < cur.nlinks; i++)
				link = cur.links[i].proj_gen == proj_gen ? &cur.links[i] : link;
			if (d != NULL && link != NULL)
			{
				src = sift_part_open_desc(rel, d, SIFT_PROJ_PART_ID);
				joinable = sift_parts_joinable(rel, &src, 1, false);
				if (joinable)
				{
					gen = sift_manifest_new_gen(rel, 1);
					moved = sift_part_write_joined(rel, SIFT_PROJ_PART_ID, gen, d->level, &src, d, 1, false, NULL, NULL, &granules, &writer_bytes);
					moved_link = *link;
					moved_link.proj_gen = gen;
				}
			}
		}
	}
	PG_CATCH();
	{
		sift_horizon_vacuum_read_end(rel);
		sift_fsm_note_orphans(&rel->rd_locator);
		PG_RE_THROW();
	}
	PG_END_TRY();
	sift_horizon_vacuum_read_end(rel);
	if (!joinable)
		return false;
	delta = (SiftProjDelta) {.proj_id = proj_id,.drop_proj_gens = &proj_gen,.ndrop_parts = 1,.add_parts = &moved,.nadd_parts = 1,
		.drop_src_gens = &moved_link.src_gen,.ndrop_links = 1,.add_links = &moved_link,.nadd_links = 1};
	PG_TRY();
	{
		moved_ok = commit_move(rel, &delta, &committed, &applied);
	}
	PG_CATCH();
	{
		ErrorData  *edata;

		MemoryContextSwitchTo(old_cx);
		edata = CopyErrorData();
		FlushErrorState();
		HOLD_INTERRUPTS();
		if (!(committed && applied))
			sift_fsm_release_part_quiet(rel, moved.header_blk, moved.part_gen, SIFT_PROJ_PART_ID);
		RESUME_INTERRUPTS();
		ReThrowError(edata);
	}
	PG_END_TRY();
	if (moved_ok)
		return true;
	sift_fsm_release_part_quiet(rel, moved.header_blk, moved.part_gen, SIFT_PROJ_PART_ID);
	return false;
}

/* The tail of a projection part moved, its blocks read under the guard that keeps the reclaim from reusing them (no part lock is held) */
bool
sift_proj_move_tail(Relation rel, uint16 proj_id, uint64 gen, BlockNumber header, BlockNumber cut, const SiftExtent *to, int nto)
{
	MemoryContext old_cx = CurrentMemoryContext;
	SiftUncommittedGuard * volatile guard = NULL;
	volatile bool committed = false,
				applied = false;

	PG_TRY();
	{
		SiftPartMove mv = {0};
		SiftPartDesc moved = {0};
		bool		found = false;

		guard = palloc(sizeof(*guard));
		sift_uncommitted_guard_init(guard, rel);
		sift_horizon_vacuum_read_begin(rel);
		PG_TRY(2);
		{
			SiftColMetaPageData meta = sift_col_meta_read(rel);
			int			nrefs;
			const SiftManifestProjRef *refs = sift_manifest_read_projs(rel, &meta, &nrefs);
			const SiftManifestProjRef *ref = ref_by_id(refs, nrefs, proj_id);
			SiftProjParts parts = ref != NULL ? sift_manifest_read_proj_parts(rel, ref) : (SiftProjParts) {0};

			for (int i = 0; i < parts.nparts; i++)
			{
				const SiftPartDesc *from = &parts.parts[i];

				if (from->part_gen == gen && from->header_blk == header)
				{
					mv = sift_part_move_tail_guarded(rel, sift_part_open_desc(rel, from, SIFT_PROJ_PART_ID), cut, to, nto, guard);
					moved = *from;
					found = true;
					break;
				}
			}
		}
		PG_FINALLY(2);
		{
			sift_horizon_vacuum_read_end(rel);
		}
		PG_END_TRY(2);
		if (found)
		{
			SiftPartDesc orig = moved;
			SiftProjDelta delta = {.proj_id = proj_id,.move_from = &orig,.move_release = mv.freed,.nmove_release = mv.nfreed,
				.drop_proj_gens = &gen,.ndrop_parts = 1,.add_parts = &moved,.nadd_parts = 1};

			moved.header_blk = mv.header_blk;
			(void) commit_move(rel, &delta, &committed, &applied);
		}
	}
	PG_CATCH();
	{
		ErrorData  *edata;

		MemoryContextSwitchTo(old_cx);
		edata = CopyErrorData();
		FlushErrorState();
		HOLD_INTERRUPTS();
		sift_uncommitted_guard_finish(guard, committed && applied);
		if (!(committed && applied))
			sift_fsm_release_quiet(rel, to, nto, InvalidFullTransactionId);
		RESUME_INTERRUPTS();
		ReThrowError(edata);
	}
	PG_END_TRY();
	sift_uncommitted_guard_finish(guard, applied);
	if (!applied)
		sift_fsm_release(rel, to, nto, InvalidFullTransactionId);
	pfree(guard);
	return applied;
}

bool
sift_proj_move_dir(Relation rel, uint16 proj_id)
{
	SiftProjDelta delta = {.proj_id = proj_id};

	return commit_move(rel, &delta, NULL, NULL);
}
