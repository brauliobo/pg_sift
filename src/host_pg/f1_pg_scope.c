#pragma GCC diagnostic ignored "-Wmissing-prototypes"
/*
 * src/host_pg/f1_pg_scope.c - PostgreSQL Format 1 scope hooks.
 */
#include "host_pg/col_f1_rs.h"
#include "common/pg_prng.h"
#include "col/am/conn_route.h"
#include "core/f1/store/store.h"
#ifdef SIFT_TESTING
int			sift_test_scope_sample_blocks = 0;
#endif
typedef struct SiftScopeFillHead {
	SiftColFill	hook;
	SiftColFill *conn;
	int			nconn;
	void	   *state;
} SiftScopeFillHead;
typedef struct ScopeSrcC {
	Relation	rel;
	Oid			btree;
	AttrNumber	a;
	AttrNumber	b;
	SiftKeyMap *km;
	SiftKeyMap *kma;
} ScopeSrcC;
extern int sift_rs_scope_hook_journals(const SiftScopeFillHead *f, int scope);
extern SiftConnStamp sift_rs_scope_hook_stamp(const SiftScopeFillHead *f, int scope, int journal);
static void
r3_hook_batch(SiftColFill *hook, SiftColBatch *view) {
	SiftScopeFillHead *f = (SiftScopeFillHead *) hook;
	f->conn->batch(f->conn, view);
}
static SiftConnStamp
r3_hook_stamp(const SiftColFill *hook, int i) {
	const SiftScopeFillHead *f = (const SiftScopeFillHead *) hook;
	return f->conn->stamp(f->conn, i);
}
static int
r3_hook_scope_journals(const SiftColFill *hook, int scope) {
	return sift_rs_scope_hook_journals((const SiftScopeFillHead *) hook, scope);
}
static SiftConnStamp
r3_hook_scope_stamp(const SiftColFill *hook, int scope, int journal) {
	return sift_rs_scope_hook_stamp((const SiftScopeFillHead *) hook, scope, journal);
}
static void
r3_hook_end(SiftColFill *hook) {
	SiftScopeFillHead *f = (SiftScopeFillHead *) hook;
	sift_conn_fill_end(f->conn);
	sift_scope_fill_end((struct SiftScopeFill *) f);
}
void
sift_r3_scope_cut_info(const SiftColRel *r, int scope, int *scope_leaf_out, int *time_leaf_out) {
	*scope_leaf_out = r->scope_leaf[scope];
	*time_leaf_out = sift_scope_time_leaf(r->schema->cols, r->schema->ncols);
}
void
sift_r3_scope_fill_init_hook(SiftScopeFillHead *head) {
	head->hook = (SiftColFill) {
		.batch = r3_hook_batch,
		.stamp = r3_hook_stamp,
		.scope_journals = r3_hook_scope_journals,
		.scope_stamp = r3_hook_scope_stamp,
		.end = r3_hook_end,
	};
}
SiftStatus
sift_r3_scope_register_drop(MemoryContext mcxt, void *state, MemoryContextCallbackFunction drop_fn, SiftErrBuf *err) {
	return sift_host_mcxt_register_cb(mcxt, drop_fn, state, err);
}
SiftStatus
sift_r3_scope_snap_begin(Snapshot *snap_out, bool *is_par_out, SiftErrBuf *err) {
	CF_TRY(err,
		*is_par_out = IsInParallelMode();
		*snap_out = *is_par_out ? GetActiveSnapshot() : RegisterSnapshot(GetLatestSnapshot());
	);
}
SiftStatus sift_r3_scope_snap_end(Snapshot snap, SiftErrBuf *err) {
	CF_TRY(err, UnregisterSnapshot(snap));
}
uint32 sift_r3_scope_snap_xmin(Snapshot snap) { return snap->xmin; }
SiftStatus
sift_r3_scope_open_all(Relation index, MemoryContext mcxt, Snapshot snap, int *n_out, int *nsrc_out, ScopeSrcC *srcs_out, SiftConnStamp *stamps_out, int *fk_leaves_out, SiftErrBuf *err) {
	CF_TRY(err,
		SiftScopeSpecs *specs;
		Relation	heap;
		const SiftColRel *r;
		*n_out = 0;
		if (sift_col_is_index(index) && (specs = sift_scope_specs(index)) != NULL) {
			r = sift_col_rel_private(index, mcxt);
			heap = table_open(index->rd_index->indrelid, AccessShareLock);
			*n_out = specs->n;
			for (int i = 0; i < specs->n; i++) {
				const SiftScopeSpec *sp = specs->s[i];
				int			nsrc = sp->joined ? 3 : 1;
				ScopeSrcC  *src = &srcs_out[i * 3];
				SiftConnStamp *stamp = &stamps_out[i * SIFT_SCOPE_JOURNALS];
				nsrc_out[i] = nsrc;
				src[0].btree = sift_scope_relation_index(heap, index, sp, &src[0].rel, &src[0].a, &src[0].b);
				{
					MemoryContext old = MemoryContextSwitchTo(mcxt);
					src[0].km = sift_keymap_open(src[0].rel, src[0].b, true);
					src[0].kma = sift_keymap_transient(src[0].rel, src[0].a);
					MemoryContextSwitchTo(old);
				}
				for (int h = 1; h < nsrc; h++) {
					src[h].btree = sift_scope_hop_index(heap, index, sp, h, &src[h].rel, &src[h].a, &src[h].b);
					src[h].km = h == 1 ? src[0].km : src[0].kma;
					src[h].kma = NULL;
				}
				if (sift_scope_take(index, i, snap, stamp) != SIFT_CONN_OK)
					for (int j = 0; j < nsrc; j++)
						stamp[j].xmin = snap->xmin;
				fk_leaves_out[i] = r->first[r->schema->cols[r->scope_leaf[i]].attno];
			}
			table_close(heap, NoLock);
		}
	);
}
SiftStatus sift_r3_scope_close_rel(Relation rel, SiftErrBuf *err) {
	CF_TRY(err, table_close(rel, NoLock));
}
SiftStatus
sift_r3_scope_carry_info(Relation index, int *n_out, int *nj_out, SiftErrBuf *err) {
	CF_TRY(err,
		SiftScopeSpecs *specs = sift_scope_specs(index);
		*n_out = specs->n;
		for (int i = 0; i < specs->n; i++)
			nj_out[i] = sift_scope_njournals(specs->s[i]);
	);
}
SiftStatus sift_r3_scope_parent_rows(Relation rel, double *out, SiftErrBuf *err) {
	CF_TRY(err, *out = sift_conn_rows_of(rel));
}
Size sift_r3_scope_maint_work_mem_kb(void) { return (Size) maintenance_work_mem; }
SiftStatus
sift_r3_scope_refuse_entries(uint32 max_entries, SiftErrBuf *err) {
	CF_TRY(err, ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("the rows of a batch expand to more than %u scope entries", max_entries), errdetail("Each row has an entry for every scope key of its member."), errhint("Declare the scope with fewer keys for each member, or build the index on partitions of the table."))));
}
SiftStatus
sift_r3_scope_scan_pairs(const ScopeSrcC *src, Snapshot snap, void (*cb) (void *, int64, int64), void *arg, bool collect_km, SiftErrBuf *err) {
	CF_TRY(err,
		if (collect_km && src->km != NULL)
			sift_keymap_collect_begin(src->km);
		sift_conn_scan_pairs(src->rel, src->btree, src->a, src->kma, src->b, src->km, snap, cb, arg);
		if (collect_km && src->km != NULL)
			(void) sift_keymap_collect_end(src->km, false);
	);
}
SiftStatus
sift_r3_scope_probe_begin(MemoryContext cx, const ScopeSrcC *src, AttrNumber by, AttrNumber out_att, Snapshot snap, void **probe_out, SiftErrBuf *err) {
	CF_TRY(err,
		SiftConnProbe *p = sift_conn_probe_begin_on(cx, src->rel, src->btree, by, snap);
		sift_conn_probe_reads(p, out_att, InvalidAttrNumber);
		if (by == src->b && src->km != NULL)
			sift_conn_probe_codec(p, src->km);
		if (by == src->a && src->kma != NULL)
			sift_conn_probe_codec(p, src->kma);
		*probe_out = p;
	);
}
SiftStatus
sift_r3_scope_probe_open_run(void *probe, SiftKeyMap *km, void **run_out, SiftErrBuf *err) {
	CF_TRY(err,
		SiftConnProbeScan *s = palloc0(sizeof(SiftConnProbeScan));
		sift_conn_probe_open((SiftConnProbe *) probe, s);
		if (km != NULL)
			sift_keymap_hold(km);
		*run_out = s;
	);
}
typedef struct R3ProbeKeyCtx {
	AttrNumber	out_att;
	SiftKeyMap *km;
	void		(*cb) (void *, int64);
	void	   *arg;
} R3ProbeKeyCtx;
static bool
r3_probe_collect_key(void *arg, TupleTableSlot *slot) {
	R3ProbeKeyCtx *ctx = arg;
	int64		key;
	if (sift_conn_slot_code(slot, ctx->out_att, ctx->km, &key))
		ctx->cb(ctx->arg, key);
	return true;
}
SiftStatus
sift_r3_scope_probe_key(void *probe, void *run, AttrNumber out_att, SiftKeyMap *km, int64 val, void (*cb) (void *, int64), void *arg, SiftErrBuf *err) {
	CF_TRY(err,
		R3ProbeKeyCtx ctx = {out_att, km, cb, arg};
		sift_conn_probe_key((SiftConnProbe *) probe, (SiftConnProbeScan *) run, val, r3_probe_collect_key, &ctx);
	);
}
SiftStatus
sift_r3_scope_probe_close_run(void *run, SiftKeyMap *km, SiftErrBuf *err) {
	CF_TRY(err,
		if (km != NULL)
			sift_keymap_release(km);
		sift_conn_probe_close((SiftConnProbeScan *) run);
		pfree(run);
	);
}
SiftStatus
sift_r3_scope_fill_member_pg(SiftKeyMap *kma, Oid ty, Datum datum, int64 *out, SiftErrBuf *err) {
	CF_TRY(err,
		int64		k = 0;
		if (kma != NULL)
			(void) sift_keymap_code(kma, datum, &k);
		else
			k = ty == INT2OID ? DatumGetInt16(datum) : ty == INT4OID ? DatumGetInt32(datum) : DatumGetInt64(datum);
		*out = k;
	);
}
SiftStatus
sift_r3_scope_keymap_batch_codes(SiftKeyMap *kma, const SiftColBatch *b, int fk_leaf, int64 *out, SiftErrBuf *err) {
	CF_TRY(err,
		const SiftCVals *fk = &b->col[fk_leaf];
		sift_keymap_batch_codes(kma, b->dict[fk_leaf], fk->key, fk->nulls, b->nrows, true, out);
	);
}
static void
r3_lower_dir_fn(SiftMetaPageData *meta, SiftDirectoryData *dir, Page extra, void *arg) {
	(void) extra;
	sift_rs_scope_floor_lower_cb(meta, dir, (const SiftScopeStamps *) arg);
}
static void
r3_put_dir_fn(SiftMetaPageData *meta, SiftDirectoryData *dir, Page extra, void *arg) {
	(void) dir;
	(void) extra;
	sift_rs_scope_floor_put_cb(meta, (const SiftScopeStamps *) arg);
}
void
sift_r3_meta_floor_get(const SiftMetaPageData *meta, int scope, SiftConnStamp *out) {
	memcpy(out, &meta->scope_floor[scope * SIFT_SCOPE_JOURNALS], SIFT_SCOPE_JOURNALS * sizeof(SiftConnStamp));
}
void
sift_r3_meta_floor_put(SiftMetaPageData *meta, int scope, const SiftConnStamp *stamp) {
	if (memcmp(&meta->scope_floor[scope * SIFT_SCOPE_JOURNALS], stamp, SIFT_SCOPE_JOURNALS * sizeof(SiftConnStamp)) != 0)
		meta->scope_paid[scope] = 0;
	memcpy(&meta->scope_floor[scope * SIFT_SCOPE_JOURNALS], stamp, SIFT_SCOPE_JOURNALS * sizeof(SiftConnStamp));
}
SiftStatus
sift_r3_dir_read_full(Relation index, SiftDirSnapshot **dir_out, const SiftMetaPageData **meta_out, SiftErrBuf *err) {
	CF_TRY(err,
		SiftDirSnapshot *d = sift_dir_read(index);
		*dir_out = d;
		*meta_out = &d->meta;
	);
}
const SiftSegEntry *
sift_r3_dir_segs_raw(const SiftDirectoryData *dir, int *nsegs_out) {
	*nsegs_out = dir->nsegs;
	return dir->segs;
}
SiftStatus sift_r3_scope_dir_update_lower(Relation index, const SiftScopeStamps *mine, SiftErrBuf *err) {
	CF_TRY(err,
		sift_dir_update(index, &(SiftDirChange){.fn = r3_lower_dir_fn, .arg = (void *) mine, .extra = InvalidBuffer});
	);
}
SiftStatus sift_r3_scope_dir_update_put(Relation index, const SiftScopeStamps *fs, SiftErrBuf *err) {
	CF_TRY(err,
		sift_dir_update(index, &(SiftDirChange){.fn = r3_put_dir_fn, .arg = (void *) fs, .extra = InvalidBuffer});
	);
}
SiftStatus
sift_r3_scope_precheck_info(Relation heap, Relation index, int *n_out, uint32 *nblocks_out, SiftErrBuf *err) {
	CF_TRY(err,
		SiftScopeSpecs *specs;
		*n_out = 0;
		*nblocks_out = 0;
		if (sift_col_is_index(index) && (specs = sift_scope_specs(index)) != NULL) {
			*n_out = specs->n;
			*nblocks_out = RelationGetNumberOfBlocks(heap);
		}
	);
}
SiftStatus
sift_r3_scope_precheck_minor_err(Relation index, SiftErrBuf *err) {
	CF_TRY(err, ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("sift_col index \"%s\" has a scope, which sift.col_format_minor %d cannot write", RelationGetRelationName(index), sift_col_format_minor), errdetail("A scope needs the units cut by key, written at sift.col_format_minor %d or more, and a release before 5.0 cannot read it.", SIFT_COL_FORMAT_PRESENCE), errhint("Build it at the normal setting, or build the index without the scope, which an older library reads."))));
}
SiftStatus
sift_r3_scope_sample_open(Relation heap, Snapshot *snap_out, TupleTableSlot **slot_out, SiftErrBuf *err) {
	CF_TRY(err,
		*snap_out = RegisterSnapshot(GetTransactionSnapshot());
		*slot_out = table_slot_create(heap, NULL);
	);
}
SiftStatus
sift_r3_scope_sample_close(Snapshot snap, TupleTableSlot *slot, SiftErrBuf *err) {
	CF_TRY(err,
		ExecDropSingleTupleTableSlot(slot);
		UnregisterSnapshot(snap);
	);
}
SiftStatus
sift_r3_scope_sample_run(struct SiftScopeFill *fill, int scope, Relation heap, Relation index, Snapshot snap, TupleTableSlot *slot, BlockNumber start, uint32 nblocks, int64 **fk, uint64 **nulls, uint32 *cap, uint32 *nrows_out, SiftErrBuf *err) {
	CF_TRY(err,
		SiftScopeSpecs *specs = sift_scope_specs(index);
		AttrNumber	attno = get_attnum(RelationGetRelid(heap), specs->s[scope]->fk);
		Oid			type = get_atttype(RelationGetRelid(heap), attno);
		TableScanDesc scan = table_beginscan_strat(heap, snap, 0, NULL, true, false);
		uint32		n = 0;
		heap_setscanlimits(scan, start, nblocks);
		while (table_scan_getnextslot(scan, ForwardScanDirection, slot)) {
			bool		isnull;
			Datum		d = slot_getattr(slot, attno, &isnull);
			if (n >= *cap) {
				*cap = Max(*cap * 2, 1024);
				*fk = *fk == NULL ? palloc(*cap * sizeof(int64)) : repalloc(*fk, *cap * sizeof(int64));
				*nulls = *nulls == NULL ? palloc((*cap + 63) / 64 * sizeof(uint64)) : repalloc(*nulls, (*cap + 63) / 64 * sizeof(uint64));
			}
			if (n % 64 == 0)
				(*nulls)[n / 64] = 0;
			if (isnull)
				(*nulls)[n / 64] |= UINT64CONST(1) << (n % 64);
			else
				(*fk)[n] = sift_scope_fill_member(fill, scope, type, d);
			n++;
		}
		table_endscan(scan);
		*nrows_out = n;
	);
}
SiftStatus
sift_r3_scope_sample_check_refuse(Relation index, int scope, double ratio, double se, double sigmas, double rows, int n, uint32 run_blocks, uint32 nblocks, SiftErrBuf *err) {
	CF_TRY(err,
		SiftScopeSpecs *specs = sift_scope_specs(index);
		if (ratio - sigmas * se > specs->s[scope]->max_multiplicity) {
			uint64		scaled = (uint64) (rows / ((double) n * run_blocks) * nblocks);
			sift_scope_refuse(specs->s[scope]->key_name, specs->s[scope]->max_multiplicity, (uint64) (ratio * scaled), scaled, true, 0, 0);
		}
	);
}
void sift_r3_pg_prng_seed(uint64 *state, uint64 seed) { pg_prng_seed((pg_prng_state *) state, seed); }
uint64 sift_r3_pg_prng_range(uint64 *state, uint64 lo, uint64 hi) { return pg_prng_uint64_range((pg_prng_state *) state, lo, hi); }
#ifdef SIFT_TESTING
#endif
struct SiftScopeFill *sift_scope_fill_begin(Relation index, MemoryContext mcxt, uint64 rows) { CF_RET(index, struct SiftScopeFill *, NULL, sift_rs_scope_fill_begin(index, mcxt, rows,&_cf_o, &_sift_eb)); }
#ifdef SIFT_TESTING
struct SiftScopeFill *sift_scope_fill_begin_rel(MemoryContext mcxt, Relation rel, Oid btree, AttrNumber member, AttrNumber key, uint64 rows) { CF_RET(NULL, struct SiftScopeFill *, NULL, sift_rs_scope_fill_begin_rel(mcxt, rel, btree, member, key, rows,&_cf_o, &_sift_eb)); }
#endif
struct SiftScopeFill *sift_scope_fill_carry(Relation index, MemoryContext mcxt, const SiftConnStamp (*stamp)[SIFT_SCOPE_JOURNALS]) { CF_RET(index, struct SiftScopeFill *, NULL, sift_rs_scope_fill_carry(index, mcxt, stamp,&_cf_o, &_sift_eb)); }
void sift_scope_fill_end(struct SiftScopeFill *f) { SIFT_RS_CALL(NULL, sift_rs_scope_fill_end(f, &_sift_eb)); }
int64 sift_scope_fill_member(struct SiftScopeFill *f, int scope, Oid type, Datum d) {
	CF_RET(NULL, int64, 0, sift_rs_scope_fill_member(f, scope, type, d,&_cf_o, &_sift_eb));
}
const int64 *sift_scope_fill_members(struct SiftScopeFill *f, int scope, const SiftColBatch *b) { CF_RET(NULL, const int64 *, NULL, sift_rs_scope_fill_members(f, scope, b,&_cf_o, &_sift_eb)); }
uint32 sift_scope_fill_expand(struct SiftScopeFill *f, int scope, const int64 *fk, const uint64 *nulls, uint32 nrows, uint32 **row, int64 **key, uint32 *cap) {
	CF_RET(NULL, uint32, 0, sift_rs_scope_fill_expand(f, scope, fk, nulls, nrows, row, key, cap,&_cf_o, &_sift_eb));
}
void sift_scope_floor_lower(Relation index, const SiftScopeStamps *mine) { SIFT_RS_CALL(index, sift_rs_scope_floor_lower(index, mine, &_sift_eb)); }
void sift_scope_floor_after_build(Relation index) { SIFT_RS_CALL(index, sift_rs_scope_floor_after_build(index, &_sift_eb)); }
void sift_scope_precheck(Relation heap, Relation index) { SIFT_RS_CALL(index, sift_rs_scope_precheck(heap, index, &_sift_eb)); }
struct SiftConnProbe {
	Oid parent, index, keytype;
	SiftKeyMap *km;
	AttrNumber pos, reads[SIFT_IXSCAN_ATTS];
	int nreads;
	Snapshot snap;
	MemoryContext cx;
	void *seen;
};
typedef struct FillConn {
	int found, fk_leaf;
	SiftConnStamp stamp;
	SiftConnKeySet *keys;
	SiftConnProbe *probe;
	bool *one;
	uint32 one_cap;
	bool orphans;
} FillConn;
typedef struct SiftConnFill {
	SiftColFill hook;
	MemoryContext cx;
	int nconn;
	Snapshot snap;
	FillConn c[SIFT_CONN_MAX_CONNECTIONS];
} SiftConnFill;
struct SiftConnStale {
	int n;
	Snapshot snap;
	Relation heap[SIFT_CONN_MAX_CONNECTIONS], index[SIFT_CONN_MAX_CONNECTIONS];
	uint64 lineage[SIFT_CONN_MAX_CONNECTIONS];
	uint32 horizon[SIFT_CONN_MAX_CONNECTIONS];
	bool vouches[SIFT_CONN_MAX_CONNECTIONS];
	double rows[SIFT_CONN_MAX_CONNECTIONS];
};
#ifdef SIFT_TESTING
extern bool sift_test_conn_no_horizon;
#endif
bool sift_conn_slot_code(TupleTableSlot *slot, AttrNumber att, SiftKeyMap *km, int64 *k) {
	bool isnull;
	Datum d = slot_getattr(slot, att, &isnull);
	Oid typid = TupleDescAttr(slot->tts_tupleDescriptor, att - 1)->atttypid;
	return !isnull && (km != NULL ? sift_keymap_code(km, d, k) : sift_col_int_datum(typid, d, k));
}
bool sift_conn_slot_word(TupleTableSlot *slot, AttrNumber att, int64 *w) {
	bool isnull;
	Datum d = slot_getattr(slot, att, &isnull);
	Oid typid = TupleDescAttr(slot->tts_tupleDescriptor, att - 1)->atttypid;
	if (isnull)
		return false;
	if (sift_keymap_type(typid)) {
		*w = (int64)sift_member_hash(typid, d);
		return true;
	}
	return sift_col_int_datum(typid, d, w);
}
static void emit_slot_pair(TupleTableSlot *slot, AttrNumber key, SiftKeyMap *km1, AttrNumber key2, SiftKeyMap *km2, SiftConnKeyFn f, void *arg) {
	int64 k, k2 = 0;
	if (sift_conn_slot_code(slot, key, km1, &k) && (key2 == InvalidAttrNumber || sift_conn_slot_code(slot, key2, km2, &k2)))
		f(arg, k, k2);
	CHECK_FOR_INTERRUPTS();
}
void sift_conn_scan_pairs(Relation rel, Oid pred_index, AttrNumber key, SiftKeyMap *km1, AttrNumber key2, SiftKeyMap *km2, Snapshot snap, SiftConnKeyFn f, void *arg) {
	if (km1 != NULL)
		sift_keymap_hold(km1);
	if (km2 != NULL)
		sift_keymap_hold(km2);
	if (OidIsValid(pred_index)) {
		Relation idx = index_open(pred_index, AccessShareLock);
		const AttrNumber atts[] = {key, key2};
		SiftIxScan s;
		sift_ixscan_init(&s, rel, idx, snap, 0, atts, key2 == InvalidAttrNumber ? 1 : 2);
		sift_ixscan_rescan(&s, NULL);
		for (TupleTableSlot *slot; (slot = sift_ixscan_next_slot(&s)) != NULL;)
			emit_slot_pair(slot, key, km1, key2, km2, f, arg);
		sift_ixscan_end(&s);
		index_close(idx, NoLock);
	} else {
		TableScanDesc scan = sift_table_beginscan(rel, snap, 0, NULL);
		TupleTableSlot *slot = table_slot_create(rel, NULL);
		while (table_scan_getnextslot(scan, ForwardScanDirection, slot))
			emit_slot_pair(slot, key, km1, key2, km2, f, arg);
		ExecDropSingleTupleTableSlot(slot);
		table_endscan(scan);
	}
	if (km1 != NULL)
		sift_keymap_release(km1);
	if (km2 != NULL)
		sift_keymap_release(km2);
}
SiftConnProbe *sift_conn_probe_begin(MemoryContext cx, Relation parent, AttrNumber key, Snapshot snap) {
	return sift_conn_probe_begin_on(cx, parent, sift_col_row_key_unique(parent, key), key, snap);
}
SiftConnProbe *sift_conn_probe_begin_on(MemoryContext cx, Relation parent, Oid btree, AttrNumber key, Snapshot snap) {
	SiftConnProbe *p = MemoryContextAllocZero(cx, sizeof(SiftConnProbe));
	Relation idx = index_open(btree, AccessShareLock);
	Assert(CheckRelationLockedByMe(parent, AccessShareLock, true));
	p->parent = RelationGetRelid(parent);
	p->index = btree;
	for (int j = 0; j < idx->rd_index->indnkeyatts; j++)
		if (idx->rd_index->indkey.values[j] == key)
			p->pos = j + 1;
	Assert(p->pos > 0);
	index_close(idx, NoLock);
	p->keytype = TupleDescAttr(RelationGetDescr(parent), key - 1)->atttypid;
	p->snap = snap;
	p->cx = cx;
	SIFT_RS_CALL(NULL, sift_rs_probe_seen_new(cx, &p->seen, &_sift_eb));
	p->nreads = SIFT_IXSCAN_ROW;
	return p;
}
void sift_conn_probe_reads(SiftConnProbe *p, AttrNumber a, AttrNumber b) {
	p->reads[0] = a != InvalidAttrNumber ? a : b;
	p->reads[1] = b;
	p->nreads = (a != InvalidAttrNumber) + (b != InvalidAttrNumber);
}
void sift_conn_probe_codec(SiftConnProbe *p, SiftKeyMap *km) {
	p->km = km;
	p->keytype = sift_keymap_typid(km) == UUIDOID ? UUIDOID : TEXTOID;
}
void sift_conn_probe_open(SiftConnProbe *p, SiftConnProbeScan *s) {
	s->heap = table_open(p->parent, AccessShareLock);
	s->idx = index_open(p->index, AccessShareLock);
	sift_ixscan_init(&s->ix, s->heap, s->idx, p->snap, 1, p->reads, p->nreads);
}
void sift_conn_probe_key(SiftConnProbe *p, SiftConnProbeScan *s, int64 key, SiftConnProbeFn each, void *arg) {
	ScanKeyData skey;
	Datum d;
	RegProcedure eq;
	if (p->km != NULL) {
		d = sift_keymap_datum(p->km, key);
		eq = p->keytype == UUIDOID ? F_UUID_EQ : F_TEXTEQ;
	} else if (p->keytype == INT2OID) {
		if (key < PG_INT16_MIN || key > PG_INT16_MAX)
			return;
		d = Int16GetDatum((int16)key);
		eq = F_INT2EQ;
	} else if (p->keytype == INT4OID) {
		if (key < PG_INT32_MIN || key > PG_INT32_MAX)
			return;
		d = Int32GetDatum((int32)key);
		eq = F_INT4EQ;
	} else {
		d = Int64GetDatum(key);
		eq = F_INT8EQ;
	}
	ScanKeyEntryInitialize(&skey, 0, p->pos, BTEqualStrategyNumber, InvalidOid, p->km != NULL ? sift_keymap_collation(p->km) : InvalidOid, eq, d);
	sift_ixscan_rescan(&s->ix, &skey);
	for (TupleTableSlot *slot; (slot = sift_ixscan_next_slot(&s->ix)) != NULL && each(arg, slot);)
		;
	CHECK_FOR_INTERRUPTS();
}
void sift_conn_probe_close(SiftConnProbeScan *s) {
	sift_ixscan_end(&s->ix);
	index_close(s->idx, NoLock);
	table_close(s->heap, NoLock);
}
static bool r3_seen_one_cb(void *arg, TupleTableSlot *slot) {
	(void)slot;
	*(bool *)arg = true;
	return false;
}
SiftStatus sift_r3_conn_probe_seen_one(SiftConnProbe *probe, SiftConnProbeScan *scan, int64 key, bool *found_out, SiftErrBuf *err) {
	CF_TRY(err,
		*found_out = false;
		sift_conn_probe_key(probe, scan, key, r3_seen_one_cb, found_out);
	);
}
void sift_conn_probe_batch(SiftConnProbe *p, const int64 *keys, const uint64 *nulls, uint32 nrows, bool *one) {
	SiftConnProbeScan s;
	sift_conn_probe_reads(p, InvalidAttrNumber, InvalidAttrNumber);
	sift_conn_probe_open(p, &s);
	SIFT_RS_CALL(NULL, sift_rs_conn_probe_batch_loop(p, &s, p->seen, keys, nulls, nrows, one, &_sift_eb));
	sift_conn_probe_close(&s);
}
double sift_conn_rows_of(Relation rel) {
	BlockNumber pages;
	double tuples, allvisfrac;
	table_relation_estimate_size(rel, NULL, &pages, &tuples, &allvisfrac);
	return tuples;
}
static void r3_fill_batch(SiftColFill *hook, SiftColBatch *view) {
	SiftConnFill *f = (SiftConnFill *)hook;
	for (int i = 0; i < f->nconn; i++) {
		FillConn *fc = &f->c[i];
		const SiftCVals *kv = &view->col[fc->fk_leaf];
		if (fc->probe == NULL)
			continue;
		if (view->nrows > fc->one_cap) {
			fc->one = fc->one == NULL ? MemoryContextAlloc(f->cx, view->nrows) : repalloc(fc->one, view->nrows);
			fc->one_cap = view->nrows;
		}
		sift_conn_probe_batch(fc->probe, kv->key, kv->nulls, view->nrows, fc->one);
	}
	for (uint32 row = 0; row < view->nrows; row++)
		for (int i = 0; i < f->nconn; i++) {
			FillConn *fc = &f->c[i];
			const SiftCVals *kv = &view->col[fc->fk_leaf];
			bool one = false;
			SiftColValue v;
			if ((fc->keys != NULL || fc->probe != NULL) && !sift_col_bit_test(kv->nulls, row)) {
				one = fc->keys != NULL ? sift_conn_keyset_has_one(fc->keys, kv->key[row]) : fc->one[row];
				fc->orphans |= !one;
			}
			v = (SiftColValue){.isnull = !one, .tag = SIFT_COLTAG_UNKNOWN, .v.i = 1};
			sift_cfound_put(view, fc->found, &v);
		}
}
static SiftConnStamp r3_fill_stamp(const SiftColFill *hook, int i) {
	const FillConn *fc = &((const SiftConnFill *)hook)->c[i];
	return sift_rs_conn_fill_stamp_finalize(fc->stamp, fc->orphans);
}
static void r3_fill_end(SiftColFill *hook) {
	SiftConnFill *f = (SiftConnFill *)hook;
	if (f->snap != NULL)
		UnregisterSnapshot(f->snap);
	f->snap = NULL;
}
SiftColFill *sift_conn_fill_begin(Relation index, MemoryContext mcxt, uint64 rows) {
	const SiftColRel *r;
	SiftConnFill *f;
	SiftConnSpecs *specs;
	Relation heap;
	Snapshot snap;
	bool probing = false;
	if (!sift_col_is_index(index) || sift_col_rel(index)->f1->nconn == 0)
		return NULL;
	r = sift_col_rel_private(index, mcxt);
	specs = sift_conn_specs(index);
	heap = table_open(index->rd_index->indrelid, AccessShareLock);
	f = MemoryContextAllocZero(mcxt, sizeof(SiftConnFill));
	f->hook = (SiftColFill){.batch = r3_fill_batch, .stamp = r3_fill_stamp, .end = r3_fill_end};
	f->cx = mcxt;
	f->nconn = r->f1->nconn;
	snap = IsInParallelMode() ? GetActiveSnapshot() : RegisterSnapshot(GetTransactionSnapshot());
	for (int i = 0; i < r->f1->nconn; i++) {
		FillConn *fc = &f->c[i];
		const SiftConnSpec *s = specs->c[i];
		Relation parent;
		int a = sift_conn_index_column(index, get_attnum(RelationGetRelid(heap), s->fk));
		Oid pidx;
		fc->found = r->f1->conn_found[i];
		fc->fk_leaf = r->first[a];
		pidx = sift_conn_route_serving(heap, index, s, &parent);
		if (OidIsValid(pidx)) {
			Relation pindex = index_open(pidx, AccessShareLock);
			AttrNumber key = get_attnum(RelationGetRelid(parent), s->parent_key);
			bool want_probe = false;
			bool no_hz = false;
#ifdef SIFT_TESTING
			sift_col_test_inval(index);
			no_hz = sift_test_conn_no_horizon;
#endif
			CF_CALL(pindex, sift_rs_conn_fill_one(index, mcxt, rows, parent, pindex, snap, key, sift_conn_rows_of(parent), no_hz, &fc->stamp, (void **)&fc->keys, &want_probe, &_sift_eb));
			if (want_probe) {
				fc->probe = sift_conn_probe_begin(mcxt, parent, key, snap);
				probing = true;
			}
			index_close(pindex, NoLock);
		}
		table_close(parent, NoLock);
	}
	if (IsInParallelMode())
		f->snap = NULL;
	else if (probing)
		f->snap = snap;
	else
		UnregisterSnapshot(snap);
	table_close(heap, NoLock);
	return &f->hook;
}
void sift_conn_fill_end(SiftColFill *fill) {
	if (fill != NULL && fill->end != NULL)
		fill->end(fill);
}
SiftConnStale *sift_conn_stale_begin(Relation index, MemoryContext mcxt) {
	const SiftColRel *r;
	SiftConnStale *s;
	SiftConnSpecs *specs;
	Relation heap;
	if (!sift_col_is_index(index) || sift_col_rel(index)->f1->nconn == 0)
		return NULL;
	r = sift_col_rel_private(index, mcxt);
	specs = sift_conn_specs(index);
	heap = table_open(index->rd_index->indrelid, AccessShareLock);
	s = MemoryContextAllocZero(mcxt, sizeof(SiftConnStale));
	s->n = r->f1->nconn;
	s->snap = IsInParallelMode() ? GetActiveSnapshot() : GetTransactionSnapshot();
	for (int i = 0; i < s->n; i++) {
		Oid pidx = sift_conn_route_serving(heap, index, specs->c[i], &s->heap[i]);
		SiftConnStamp now = {0};
		if (!OidIsValid(pidx))
			continue;
		s->index[i] = index_open(pidx, AccessShareLock);
#ifdef SIFT_TESTING
		sift_col_test_inval(index);
#endif
		s->vouches[i] = sift_conn_take(s->heap[i], s->index[i], s->snap, &now, NULL) == SIFT_CONN_OK;
		s->lineage[i] = now.lineage;
		s->horizon[i] = s->vouches[i] ? sift_conn_horizon(s->index[i]) : 0;
		s->rows[i] = Max(s->index[i]->rd_rel->reltuples, 1);
	}
	table_close(heap, NoLock);
	return s;
}
bool sift_conn_stale(SiftConnStale *s, const SiftColSegment *seg) {
	CF_RET(NULL, bool, false, sift_rs_conn_stale_check(s->n, (void *const *)s->heap, (void *const *)s->index, s->snap, s->vouches, s->lineage, s->horizon, s->rows, seg->nconn, seg->conn, &_cf_o, &_sift_eb));
}
void sift_conn_stale_end(SiftConnStale *s) {
	for (int i = 0; i < s->n; i++) {
		if (s->index[i] != NULL)
			index_close(s->index[i], NoLock);
		table_close(s->heap[i], NoLock);
	}
}
void sift_conn_pred_begin(SiftConnPred *pr, Oid btree) {
	*pr = (SiftConnPred){0};
	if (!OidIsValid(btree))
		return;
	{
		Relation idx = index_open(btree, AccessShareLock);
		IndexInfo *ii = BuildIndexInfo(idx);
		if (ii->ii_Predicate != NIL) {
			pr->estate = CreateExecutorState();
			pr->qual = ExecPrepareQual(ii->ii_Predicate, pr->estate);
		}
		index_close(idx, NoLock);
	}
}
bool sift_conn_pred_test(const SiftConnPred *pr, TupleTableSlot *slot) {
	if (pr->qual == NULL)
		return true;
	{
		ExprContext *ec = GetPerTupleExprContext(pr->estate);
		ec->ecxt_scantuple = slot;
		return ExecQual(pr->qual, ec);
	}
}
void sift_conn_pred_end(SiftConnPred *pr) {
	if (pr->estate != NULL)
		FreeExecutorState(pr->estate);
	*pr = (SiftConnPred){0};
}
static bool conn_probe_key_datum(const SiftConnProbe *p, int64 k, Datum *d, RegProcedure *eq) {
	if (p->km != NULL) {
		*d = sift_keymap_datum(p->km, k);
		*eq = p->keytype == UUIDOID ? F_UUID_EQ : F_TEXTEQ;
		return true;
	}
	if (p->keytype == INT2OID) {
		*d = Int16GetDatum((int16) k);
		*eq = F_INT2EQ;
		return k >= PG_INT16_MIN && k <= PG_INT16_MAX;
	}
	if (p->keytype == INT4OID) {
		*d = Int32GetDatum((int32) k);
		*eq = F_INT4EQ;
		return k >= PG_INT32_MIN && k <= PG_INT32_MAX;
	}
	*d = Int64GetDatum(k);
	*eq = F_INT8EQ;
	return true;
}
void sift_conn_probe_keys(SiftConnProbe *p, SiftConnProbeScan *s, const int64 *keys, uint32 n, SiftConnProbeFn each, void *arg) {
	Datum *vals = palloc(Max(n, 1) * sizeof(Datum));
	RegProcedure eq = F_INT8EQ;
	uint32 nv = 0;
	for (uint32 i = 0; i < n; i++)
		nv += conn_probe_key_datum(p, keys[i], &vals[nv], &eq);
	if (nv > 0) {
		int16 len;
		bool byval;
		char align;
		ScanKeyData skey;
		get_typlenbyvalalign(p->keytype, &len, &byval, &align);
		ScanKeyEntryInitialize(&skey, SK_SEARCHARRAY, p->pos, BTEqualStrategyNumber, p->keytype, p->km != NULL ? sift_keymap_collation(p->km) : InvalidOid, eq, PointerGetDatum(construct_array(vals, nv, p->keytype, len, byval, align)));
		sift_ixscan_rescan(&s->ix, &skey);
		for (TupleTableSlot *slot; (slot = sift_ixscan_next_slot(&s->ix)) != NULL && each(arg, slot);)
			CHECK_FOR_INTERRUPTS();
	}
	pfree(vals);
}
