#include "postgres/pg_storage.h"

#ifdef SIFT_TESTING
#define F2R_NO_TRK sift_test_no_track
#define F2R_NO_ROOT sift_test_no_chain_root
#define F2R_MUTED(e) ((e)->muted)
#define F2R_MUTE(e) (((SiftColTrackEntry *) (e))->muted = true)
#else
#define F2R_NO_TRK false
#define F2R_NO_ROOT false
#define F2R_MUTED(e) false
#define F2R_MUTE(e) ((void) 0)
#endif
static SiftCatMemo trk_memo_ring;
static void (*trk_xact_cb_fn)(void);
static void (*trk_subxact_cb_fn)(SubTransactionId);
static void trk_xact_hook(XactEvent e pg_attribute_unused(), void *a pg_attribute_unused()) {
	if (trk_xact_cb_fn)
		trk_xact_cb_fn();
}
static void trk_subxact_hook(SubXactEvent e, SubTransactionId s, SubTransactionId p pg_attribute_unused(), void *a pg_attribute_unused()) {
	if (e == SUBXACT_EVENT_ABORT_SUB && trk_subxact_cb_fn)
		trk_subxact_cb_fn(s);
}

typedef void (*TrackXact)(void);
typedef void (*TrackSubxact)(SubTransactionId);
typedef void (*ReleaseState)(void *);

SiftStatus f2r_register_track(TrackXact xact, TrackSubxact subxact, SiftErrBuf *err) { SIFT_LEAF_TRY(
		trk_xact_cb_fn = xact;
		trk_subxact_cb_fn = subxact;
		sift_xact_callback(trk_xact_hook, NULL);
		sift_subxact_callback(trk_subxact_hook, NULL);
	); }

typedef struct RootNoteTid {
	uint32			 spc_oid;
	uint32			 db_oid;
	uint32			 rel_number;
	uint64			 tid;
	SubTransactionId subid;
	CommandId		 cid;
	int				 work_mem_kb;
	bool			 tracking;
} RootNoteTid;

SiftStatus f2r_note_tid(Relation rel, ItemPointer tid, RootNoteTid *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		out->tracking = sift_col_track_on(rel);
		if (out->tracking) {
			sift_xact_touch();
			out->spc_oid = rel->rd_locator.spcOid;
			out->db_oid = rel->rd_locator.dbOid;
			out->rel_number = rel->rd_locator.relNumber;
			out->tid = sift_f2_tid(tid);
			out->subid = GetCurrentSubTransactionId();
			out->cid = GetCurrentCommandId(false);
			out->work_mem_kb = work_mem;
		}
	); }

typedef struct RootTakeTid {
	uint32	  spc_oid;
	uint32	  db_oid;
	uint32	  rel_number;
	uint64	  tid;
	CommandId cid;
} RootTakeTid;

void f2r_take_tid(Relation rel, ItemPointer tid, RootTakeTid *out) {
	out->spc_oid = rel->rd_locator.spcOid;
	out->db_oid = rel->rd_locator.dbOid;
	out->rel_number = rel->rd_locator.relNumber;
	out->tid = sift_f2_tid(tid);
	out->cid = GetCurrentCommandId(false);
}
typedef struct RootBeginMemo {
	Oid	   heap_oid;
	Oid	   index_oid;
	uint64 generation;
} RootBeginMemo;

void f2r_begin_memo(Relation rel, Relation idx, RootBeginMemo *out) {
	out->heap_oid = RelationGetRelid(rel);
	out->index_oid = RelationGetRelid(idx);
	out->generation = sift_catmemo_begin(&trk_memo_ring);
}
bool f2r_memo_valid(uint64 generation) { return sift_catmemo_valid(&trk_memo_ring, generation); }
typedef struct RootTrigger {
	TriggerData		  *td;
	SiftColTrackEntry *entry;
	Relation		   tg_rel;
	HeapTuple		   trig_tup;
	HeapTuple		   new_tup;
	MemoryContext	   entry_cx;
	void			  *old_state;
	bool			   is_row;
	bool			   is_update;
	bool			   test_no_track;
	bool			   muted;
	Oid				   index_oid;
	uint64			   generation;
	CommandId		   cid;
	uint64			   epoch;
	Oid				   tgoid;
} RootTrigger;

SiftStatus f2r_trigger(FunctionCallInfo fcinfo, RootTrigger *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		TriggerData *td = (TriggerData *) fcinfo->context;
		out->is_row = TRIGGER_FIRED_FOR_ROW(td->tg_event);
		if (out->is_row) {
			SiftColTrackEntry *e = sift_col_track_entry(td->tg_trigger->tgoid);
			out->td = td;
			out->entry = e;
			out->tg_rel = td->tg_relation;
			out->trig_tup = td->tg_trigtuple;
			out->new_tup = td->tg_newtuple;
			out->entry_cx = e->cx;
			out->old_state = e->state;
			out->index_oid = e->index;
			out->generation = e->generation;
			out->cid = GetCurrentCommandId(false);
			out->epoch = sift_stage_epoch();
			out->tgoid = td->tg_trigger->tgoid;
			out->is_update = TRIGGER_FIRED_BY_UPDATE(td->tg_event);
			out->test_no_track = F2R_NO_TRK;
			out->muted = F2R_MUTED(e);
		}
	); }

typedef struct RootTrackTarget {
	Oid					index_oid;
	const SiftPartSpec *spec;
	SiftCell		   *cells;
	bool				direct;
	bool				plain;
	AttrNumber			journal_att;
} RootTrackTarget;

SiftStatus
f2r_track_target(MemoryContext cx, Relation idx, Relation heap, AttrNumber *ia, AttrNumber *ha,
				 RootTrackTarget *out, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		const SiftF2Rel *f = sift_f2_rel(idx);
		/* check-memory: allow no lock or catalog read before last use */
		const SiftColRel *r = sift_col_rel(idx);
		bool			  direct = RelationGetIndexPredicate(idx) == NIL;
		out->index_oid = RelationGetRelid(idx);
		out->spec = &f->spec;
		out->cells = MemoryContextAllocZero(cx, f->ncols * sizeof(SiftCell));
		if (sift_f2_journal_on(idx))
			(void) sift_f2_journal_key(heap, idx, &out->journal_att);
		for (int k = 0; k < f->nkey; k++) {
			ia[k] = r->schema->cols[f->key_cols[k]].attno;
			ha[k] = idx->rd_index->indkey.values[ia[k] - 1];
			direct &= ha[k] != InvalidAttrNumber;
		}
		out->direct = direct;
		out->plain = direct && RelationGetIndexExpressions(idx) == NIL;
	); }

typedef struct RootPrepareTrack {
	IndexInfo	   *info;
	EState		   *estate;
	TupleTableSlot *slot;
	ExprState	   *pred;
} RootPrepareTrack;

SiftStatus f2r_prepare_track(MemoryContext cx, Relation idx, Relation heap, RootPrepareTrack *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		MemoryContext old = MemoryContextSwitchTo(cx);
		out->info = BuildIndexInfo(idx);
		out->estate = CreateExecutorState();
		out->slot = MakeSingleTupleTableSlot(CreateTupleDescCopy(RelationGetDescr(heap)),
											 &TTSOpsHeapTuple);
		if (out->info->ii_Predicate != NIL)
			out->pred = ExecPrepareQual(out->info->ii_Predicate, out->estate);
		MemoryContextSwitchTo(old);
	); }

typedef struct RootExtractKey {
	bool held;
	bool has_bounds;
} RootExtractKey;

SiftStatus
f2r_extract_key(TriggerData *td, const ItemPointerData *tid, Relation idx, SiftCell *cells,
				uint8 *key, IndexInfo *info, EState *estate, TupleTableSlot *slot,
				ExprState *pred, const AttrNumber *iatt, const AttrNumber *hatt,
				SiftL0Bounds *bounds, bool direct, bool is_new, RootExtractKey *out,
				SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		HeapTuple		 tup = is_new ? td->tg_newtuple : td->tg_trigtuple;
		Relation		 heap = td->tg_relation;
		const SiftF2Rel *f = sift_f2_rel(idx);
		Datum			 values[INDEX_MAX_KEYS];
		bool			 isnull[INDEX_MAX_KEYS];
		if (direct) {
			for (int k = 0; k < f->nkey; k++)
				values[iatt[k] - 1] =
					heap_getattr(tup, hatt[k], RelationGetDescr(heap), &isnull[iatt[k] - 1]);
			sift_f2_key_of(sift_col_rel(idx), f, cells, tid, values, isnull, key);
			if (bounds)
				sift_f2_href_tuple_bounds(idx, heap, tup, key, bounds);
			out->held = true;
		}
		else {
			ExprContext *ec = GetPerTupleExprContext(estate);
			ec->ecxt_scantuple = ExecStoreHeapTuple(tup, slot, false);
			out->held = !pred || ExecQual(pred, ec);
			if (out->held) {
				FormIndexDatum(info, slot, estate, values, isnull);
				sift_f2_key_of(sift_col_rel(idx), f, cells, tid, values, isnull, key);
				if (bounds)
					sift_f2_href_row_bounds(idx, values, isnull, key, bounds);
			}
			ExecClearTuple(slot);
			ResetExprContext(ec);
		}
		out->has_bounds = bounds && bounds->flags != 0;
	); }

SiftStatus f2r_free_track(TupleTableSlot *slot, EState *estate, SiftErrBuf *err) { SIFT_LEAF_TRY(
		if (slot)
			ExecDropSingleTupleTableSlot(slot);
		if (estate)
			FreeExecutorState(estate);
	); }

void f2r_delete_recursive(MemoryContext old, MemoryContext cx) {
	MemoryContextSwitchTo(old);
	MemoryContextDelete(cx);
}
SiftStatus f2r_open_track(Oid oid, Relation *out, SiftErrBuf *err) { SIFT_LEAF_TRY(*out = index_open(oid, RowExclusiveLock)); }
void f2r_mute_track(Relation rel, SiftColTrackEntry *entry) {
	index_close(rel, NoLock);
	F2R_MUTE(entry);
}
typedef struct RootRecursiveTrack {
	MemoryContext	old;
	MemoryContext	cx;
	SiftChainRoots *hot;
} RootRecursiveTrack;

SiftStatus
f2r_recursive_track(RootRecursiveTrack *out, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		out->old = CurrentMemoryContext;
		out->cx = AllocSetContextCreate(CurrentMemoryContext, "sift_col track recursive",
										ALLOCSET_SMALL_SIZES);
		out->hot = MemoryContextAllocZero(out->cx, sizeof(SiftChainRoots));
	); }

SiftStatus
f2r_reset_track(SiftColTrackEntry *entry, SiftChainRoots **out, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		entry->state = NULL;
		entry->release = NULL;
		MemoryContextReset(entry->cx);
		*out = MemoryContextAllocZero(entry->cx, sizeof(SiftChainRoots));
	); }

void f2r_publish_track(SiftColTrackEntry *entry, void *state, ReleaseState release) {
	entry->state = state;
	entry->release = release;
}
typedef struct RootLiveTarget {
	bool	 live;
	Relation idx;
	bool	 ready;
} RootLiveTarget;

SiftStatus f2r_live_target(Oid oid, RootLiveTarget *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		if (!OidIsValid(oid))
			sift_col_track_orphan_fired();
		else if (sift_col_track_index_live(oid)) {
			Relation idx = index_open(oid, RowExclusiveLock);
			out->live = true;
			out->idx = idx;
			out->ready = idx->rd_index->indisready &&
						 !sift_quarantine_skips(idx, SIFT_SKIP_WRITE) &&
						 sift_col_ops(idx)->tracks_addresses;
		}
	); }

typedef struct RootCopyTarget {
	Relation idx;
	bool	 copy;
	bool	 skip;
} RootCopyTarget;

SiftStatus f2r_copy_target(Oid oid, RootCopyTarget *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		if (!get_index_isvalid(oid) && get_rel_relam(oid) == sift_catalog()->col_am &&
			sift_col_track_index_live(oid))
		{
			Relation cr = try_relation_open(oid, RowExclusiveLock);
			if (cr) {
				out->idx = cr;
				out->copy = cr->rd_index->indislive && cr->rd_index->indisready &&
							!cr->rd_index->indisvalid;
				out->skip = sift_quarantine_skips(cr, SIFT_SKIP_WRITE);
			}
		}
	); }

void f2r_close_copy(Relation rel, bool keep_lock) { relation_close(rel, keep_lock ? NoLock : RowExclusiveLock); }
SiftStatus f2r_diff_context(MemoryContext cx, Relation idx, bool live, MemoryContext *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		if (live)
			*out = sift_mem_allocset_create(cx, "sift_col track diff");
		index_close(idx, NoLock);
	); }

typedef struct RootChainTid {
	bool   heap_only;
	uint16 hi;
	uint16 offset;
	uint16 lo;
} RootChainTid;

SiftStatus f2r_chain_tid(TriggerData *td, SiftChainRoots *roots, RootChainTid *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		out->heap_only = TRIGGER_FIRED_BY_UPDATE(td->tg_event) &&
						 HeapTupleHeaderIsHeapOnly(td->tg_newtuple->t_data);
		if (!out->heap_only) {
			ItemPointerData tid = td->tg_trigtuple->t_self;
			if (HeapTupleHeaderIsHeapOnly(td->tg_trigtuple->t_data) && !F2R_NO_ROOT)
				ItemPointerSetOffsetNumber(&tid, sift_chain_root(roots, td->tg_relation, &tid));
			out->hi = tid.ip_blkid.bi_hi;
			out->lo = tid.ip_blkid.bi_lo;
			out->offset = tid.ip_posid;
		}
	); }

typedef struct RootStageOpen {
	Relation	  idx;
	SiftPartSpec *spec;
	ItemPointer	  next_tid;
	uint64		  tid;
	uint64		  next_id;
	CommandId	  cmax;
} RootStageOpen;

SiftStatus f2r_stage_open(TriggerData *td, SiftErrCtx *ctx, ItemPointer tid, Oid oid, RootStageOpen *out, SiftErrBuf *err) {
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		out->idx = index_open(oid, NoLock);
		out->spec = &sift_f2_rel(out->idx)->spec;
		out->tid = sift_f2_tid(tid);
		if (td->tg_newtuple) {
			out->next_tid = &td->tg_newtuple->t_self;
			out->next_id = sift_f2_tid(out->next_tid);
		}
		out->cmax = HeapTupleHeaderGetCmax(td->tg_trigtuple->t_data);
	}
	SIFT_HOST_CATCH();
	if (status == SIFT_STATUS_OK)
		sift_errctx_push(ctx, oid);
	return status;
}
void f2r_stage_close(Relation rel, SiftErrCtx *ctx) {
	index_close(rel, NoLock);
	sift_errctx_pop(ctx);
}
typedef struct RootFlushDelete {
	TransactionId	 xid;
	SubTransactionId subid;
} RootFlushDelete;

SiftStatus f2r_flush_delete(Relation rel, SiftTxnStage *stage, uint64 tid, RootFlushDelete *out, SiftErrBuf *err) {
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		sift_cdi_flush_remapped_delete(rel, stage, tid);
		out->xid = GetCurrentTransactionId();
		out->subid = GetCurrentSubTransactionId();
	}
	SIFT_HOST_CATCH();

	return status;
}

SiftStatus
f2r_stage_update(TriggerData *td, Relation idx, SiftTxnStage *stage, const SiftF2KeyRange *range,
				 MemoryContext cx, IndexInfo *info, EState *estate, TupleTableSlot *slot,
				 ExprState *pred, uint64 tid, bool queued, bool direct, bool kept, bool *out,
				 SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		SiftF2DiffEnv env = { .heap = td->tg_relation,
							  .index = idx,
							  .f = sift_f2_rel(idx),
							  .range = range,
							  .direct = direct,
							  .info = info,
							  .estate = estate,
							  .slot = slot,
							  .pred = pred,
							  .cx = cx };
		*out = sift_cdi_stage_update(queued, &env, stage, td->tg_trigtuple, td->tg_newtuple, tid,
									 kept);
	); }

void f2r_reset_diff(TupleTableSlot *slot, MemoryContext cx) {
	if (slot)
		ExecClearTuple(slot);
	MemoryContextReset(cx);
}

static inline void sift_aux_skip_caps(uint64 budget, uint64 off_max, uint64 *auto_cap, uint64 *exp_cap) {
	uint64		agg_cap = Min(off_max, SIFT_AUX_SKIP_AGG_CAP);

	*auto_cap = Min(budget, agg_cap);
	*exp_cap = Max(Min(Max(budget, SIFT_AUX_EXPLICIT_SKIP_CAP), agg_cap), *auto_cap);
}

typedef struct RsHandleWrap {
	void *rs;
	MemoryContextCallback cb;
} RsHandleWrap;

_Thread_local SiftCfCcStats sift_cf_cc_stats;
void __attribute__((noreturn)) f2e_granule_raise(SiftStatus st, const SiftErrBuf *eb) {
	if (sift_arena_scoped()) {
		const char *hint = NULL;
		int code = SIFT_ERR_CORRUPT;
		if (st == SIFT_STATUS_ERR_UNSUPPORTED)
			code = SIFT_ERR_UNSUPPORTED;
		else if (st == SIFT_STATUS_ERR_LIMIT)
			code = SIFT_ERR_LIMIT;
		else if (st == SIFT_STATUS_ERR_INVALID_PARAM)
			code = SIFT_ERR_INVALID_PARAM;
		if (code == SIFT_ERR_UNSUPPORTED || code == SIFT_ERR_LIMIT)
			hint = eb && eb->hint[0] ? eb->hint : "REINDEX the index.";
		sift_throw(code, hint, "%s", eb && eb->msg[0] ? eb->msg : "granule codec error");
	}
	sift_pg_raise_status(NULL, st, eb);
	pg_unreachable();
}
void f2e_filter_note(uint8 tag, bool handled) {
	if (!handled)
		sift_cf_cc_stats.declined++;
	else if (tag < lengthof(sift_cf_cc_stats.node))
		sift_cf_cc_stats.node[tag]++;
}

SiftStatus
f2e_wrap(void *rs, MemoryContextCallbackFunction drop_cb, RsHandleWrap **handle, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		RsHandleWrap *wrap = palloc0(sizeof(*wrap));
		wrap->rs = rs;
		wrap->cb.func = drop_cb;
		wrap->cb.arg = wrap;
		MemoryContextRegisterResetCallback(CurrentMemoryContext, &wrap->cb);
		*handle = wrap;
	); }

SiftStatus f2e_json_value(const JsonbValue *value, int *kind, int64 *integer, bool *boolean, const void **data, uint32 *length, double *number, SiftErrBuf *err) { SIFT_LEAF_TRY(
		switch (value->type) {
			case jbvNull:
				*kind = 1;
				break;
			case jbvBool:
				*kind = 2;
				*boolean = value->val.boolean;
				break;
			case jbvString:
				*kind = 3;
				*data = value->val.string.val;
				*length = value->val.string.len;
				break;
			case jbvNumeric:
			{
				bool failed = false;
				Datum numeric = NumericGetDatum(value->val.numeric);
				*integer = sift_numeric_int8(value->val.numeric, &failed);
				if (!failed && !DatumGetInt32(DirectFunctionCall1(numeric_scale, numeric)))
					*kind = 4;
				else {
					*kind = 5;
					*number =
						DatumGetFloat8(DirectFunctionCall1(numeric_float8_no_overflow, numeric));
				}
				break;
			}
			case jbvBinary:
				*kind = 6;
				*integer =
					JsonContainerIsArray(value->val.binary.data) ? SIFT_DYN_ARRAY : SIFT_DYN_OBJECT;
				*data = value->val.binary.data;
				*length = value->val.binary.len;
				break;
			default:
				*kind = 0;
				break;
		}
	); }

void f2e_json_bytes(const Jsonb *value, const void **data, Size *length) {
	if (value) {
		*data = VARDATA_ANY(value);
		*length = VARSIZE_ANY_EXHDR(value);
	}
}
SiftStatus f2e_append_chunk(StringInfo dst, const void *data, Size n, bool pad, SiftErrBuf *err) { SIFT_LEAF_TRY(
		if (n)
			sift_sb_append(dst, data, n);
		if (pad)
			sift_sb_pad8(dst);
	); }

SiftStatus f2e_append_string(StringInfo dst, const void *data, Size n, SiftErrBuf *err) { SIFT_LEAF_TRY(appendBinaryStringInfo(dst, data, n)); }
SiftStatus f2e_append_part(SiftPartBuf *dst, const void *data, Size n, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_part_buf_append(dst, data, n)); }

static void
scope_copy(const SiftScopeSection *section, void **data, uint64 *length)
{
	if (section && section->len) {
		*length = section->len;
		*data = palloc(*length);
		sift_scope_bytes_read(section, 0, *length, *data);
	}
}
SiftStatus f2e_scope_copy(const SiftScopeSection *section, void **data, uint64 *length, SiftErrBuf *err) { SIFT_LEAF_TRY(scope_copy(section, data, length)); }
SiftStatus f2e_scope_list(const SiftScopeMeta *meta, void **data, uint64 *length, SiftErrBuf *err) { SIFT_LEAF_TRY(
		if (meta)
			scope_copy(&meta->list_cube, data, length);
	); }

void f2e_skip_caps(const SiftAuxBudget *aux, uint64 *auto_cap, uint64 *explicit_cap, uint64 *off_max) {
	*off_max = sift_limit(skip_off_max, SIFT_SKIP_MAX_OFF);
	sift_aux_skip_caps(aux ? sift_aux_skip_budget(aux) : PG_UINT32_MAX, *off_max, auto_cap,
					   explicit_cap);
}
void f2e_scope_measures(SiftScopeMeta *meta, SiftScopeListMeasures **lists, SiftScopeMapMeasures **maps, SiftScopeBaseBins **bins) {
	*lists = &meta->list_meas;
	*maps = &meta->map_meas;
	*bins = &meta->base_bins;
}
SiftStatus f2e_scope_read(const SiftScopeSection *section, void *data, uint64 offset, uint64 length, uint64 *size, bool *valid, SiftErrBuf *err) { SIFT_LEAF_TRY(
		*size = section ? section->len : 0;
		*valid = section && offset <= *size && length <= *size - offset;
		if (*valid)
			sift_scope_bytes_read(section, offset, length, data);
	); }

void f2e_scope_length(const SiftScopeSection *section, uint64 *length) { *length = section ? section->len : 0; }
