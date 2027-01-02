#include "postgres.h"
#include "postgres/ffi.h"
#include "access/heapam.h"
#include "utils/datum.h"
#include "agg/ffi.h"
#include "col/granule/filter.h"
#include "col/f2/ffi.h"
#include "col/f2/preagg/ffi.h"
#include "col/f2/journal.h"
#include "col/ffi.h"
#include "core/runtime.h"
#include "core/scan_types.h"
#include "core/ffi.h"
#include "core/pg.h"
#include "core/store/ops.h"
#include "postgres/pg_storage.h"
#include "postgres/callbacks/buf.h"

static inline uint64 sift_journal_attr(AttrNumber att) { return att > 0 && att <= 64 ? UINT64_C(1) << (att - 1) : UINT64_MAX; }

#define SIFT_KJ_SHM_NAME "sift_kj_summary_1"

static SiftCatMemo track_memo_ring, map_spec_ring;

#define sift_f2s3_jrnl_xact_cb_rs ((void (*)(int event)) sift_vtbl_f2_storage_host_pg[146])
#define sift_f2s3_jrnl_subxact_cb_rs ((void (*)(int event, SubTransactionId mysubid, SubTransactionId parentsubid)) sift_vtbl_f2_storage_host_pg[144])
#define sift_f2s3_jrnl_shm_init_rs ((void (*)(void *ptr)) sift_vtbl_f2_storage_host_pg[143])
static void jrnl_shm_init_cb(SIFT_DSM_INIT_ARGS) { sift_f2s3_jrnl_shm_init_rs(ptr); }
static void jrnl_xact_cb(XactEvent e, void *arg pg_attribute_unused()) { sift_f2s3_jrnl_xact_cb_rs((int) e); }
static void jrnl_subxact_cb(SubXactEvent e, SubTransactionId my, SubTransactionId par, void *arg pg_attribute_unused()) { sift_f2s3_jrnl_subxact_cb_rs((int) e, my, par); }

static int
jrnl_find_indkey(Relation idx, AttrNumber att, bool key_only)
{
	int n =
		key_only ? IndexRelationGetNumberOfKeyAttributes(idx) : IndexRelationGetNumberOfAttributes(idx);

	for (int j = 0; j < n; j++)
		if (idx->rd_index->indkey.values[j] == att)
			return j;
	return -1;
}
typedef struct JrnlXactInfo {
	uint32 cur_xid;
	uint32 cur_subid;
	uint32 top_xid;
	uint32 next_xid;
	uint32 latest_xmin;
	bool   in_recovery;
	bool   is_serializable;
	bool   is_par_worker;
} JrnlXactInfo;

typedef struct JrnlRelMeta {
	uint32		   relid;
	RelFileLocator locator;
	uint32		   nblocks;
	bool		   quarantined;
	bool		   skip_write;
	bool		   track_on;
	bool		   after_trig_pending;
	uint16		   minor;
} JrnlRelMeta;

typedef struct JrnlColRelCache {
	bool   known;
	uint64 lineage;
	int16  key_att;
	uint64 hint_lineage;
	uint16 full_mask;
} JrnlColRelCache;

void
sift_f2s3_jrnl_visit(int tag, uint32 count)
{
#ifdef SIFT_TESTING
	static const SiftResourceId ids[] = {
		sift_resource_id(col_journal_update, write_into_slot_visits, count),
		sift_resource_id(col_journal_update, changed_attrs_visits, count),
		sift_resource_id(col_journal_update, f2_journal_unaffected_visits, count),
		sift_resource_id(col_journal_lookup_mvcc, f2_unchanged_visits, count),
		sift_resource_id(col_journal_update, journal_subxact_visits, count),
		sift_resource_id(col_journal_update, hold_visits, count),
		sift_resource_id(col_journal_update, resolve_changes_visits, count),
		sift_resource_id(col_journal_update, already_changed_visits, count),
		sift_resource_id(col_journal_update, trim_slot_visits, count),
		sift_resource_id(col_journal_lookup_mvcc, restore_empty_header_visits, count),
		sift_resource_id(col_journal_connect, peek_bound_att_visits, count),
		sift_resource_id(col_journal_connect, explicit_key_att_visits, count),
		sift_resource_id(col_journal_connect, journal_consumer_key_visits, count),
		sift_resource_id(col_journal_connect, journal_check_drop_notnull_visits, count),
		sift_resource_id(col_lookup_deps, add_spec_visits, count),
		sift_resource_id(col_lookup_deps, discover_specs_visits, count),
		sift_resource_id(col_lookup_deps, map_specs_visits, count),
		sift_resource_id(col_lookup_deps, tuple_map_hash_visits, count),
		sift_resource_id(col_lookup_deps, journal_capture_maps_visits, count),
		sift_resource_id(col_lookup_deps, journal_added_visits, count),
		sift_resource_id(col_lookup_deps, i64_vec_push_visits, count),
		sift_resource_id(col_lookup_deps, i64_vec_unique_visits, count),
		sift_resource_id(col_lookup_deps, all_xids_covered_visits, count),
		sift_resource_id(col_journal_update, jrnl_shm_init_visits, count),
		sift_resource_id(col_journal_update, jrnl_shm_invalidate_visits, count),
		sift_resource_id(col_journal_connect, keep_parent_key_visits, count),
	};

	if (tag >= 1 && tag <= lengthof(ids))
		for (uint32 i = 0; i < count; i++)
			sift_phase_visit(ids[tag - 1]);
#endif
}

#ifdef SIFT_TESTING

SiftStatus sift_jrnl_test_make(SiftErrBuf *err) { SIFT_LEAF_TRY(
		if (sift_test_dsm_fail != NULL && strcmp(sift_test_dsm_fail, "journal_make") == 0)
			ereport(ERROR,
					(errcode(ERRCODE_DISK_FULL),
					 errmsg("sift test: journal anchor was not published (journal_make)"))); /* check-errors: allow */
	); }
#endif

SiftStatus sift_f2s3_jrnl_xid_info_try(bool need_cur, bool need_top, bool need_latest, JrnlXactInfo *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		out->cur_xid = need_cur ? GetCurrentTransactionId() : InvalidTransactionId;
		out->cur_subid = GetCurrentSubTransactionId();
		out->top_xid = need_top ? GetTopTransactionId() : GetTopTransactionIdIfAny();
		out->next_xid = ReadNextTransactionId();
		out->latest_xmin = need_latest ? GetLatestSnapshot()->xmin : InvalidTransactionId;
		out->in_recovery = RecoveryInProgress();
		out->is_serializable = IsolationIsSerializable();
		out->is_par_worker = IsParallelWorker();
	); }

SiftStatus sift_f2s3_jrnl_rel_meta_try(Relation heap, Relation index, bool need_minor, JrnlRelMeta *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		*out = (JrnlRelMeta){0};
		if (index) {
			out->quarantined = sift_index_quarantined(index);
			out->skip_write = sift_quarantine_skips(index, SIFT_SKIP_WRITE);
			out->track_on = sift_col_track_on(index);
			out->relid = RelationGetRelid(index);
			out->locator = index->rd_locator;
			out->nblocks = RelationGetNumberOfBlocks(index);
			if (need_minor)
				out->minor = sift_meta_resolve_minor(index);
		}
		else if (heap)
			out->relid = RelationGetRelid(heap);
		out->after_trig_pending = heap && AfterTriggerPendingOnRel(RelationGetRelid(heap));
	); }

SiftStatus sift_f2s3_jrnl_col_rel_get_try(Relation index, bool built_only, bool *has_out, JrnlColRelCache *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const SiftColRel *r = built_only ? sift_col_rel_built(index) : sift_col_rel(index);

		*has_out = r != NULL;
		*out = (JrnlColRelCache){0};
		if (r) {
			out->known = r->journal_known;
			out->lineage = r->journal_lineage;
			out->key_att = r->journal_key_att;
			out->hint_lineage = r->journal_hint_lineage;
			out->full_mask = r->journal_full_mask;
		}
	); }

SiftStatus sift_jrnl_cache_key(Relation index, uint64 lineage, AttrNumber att, SiftErrBuf *err) { SIFT_LEAF_TRY(
		sift_col_rel(index)->journal_lineage = lineage;
		sift_col_rel(index)->journal_key_att = att;
		sift_col_rel(index)->journal_known = true;
	); }

SiftStatus sift_jrnl_forget_key(Relation index, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_col_rel(index)->journal_known = false); }
SiftStatus sift_jrnl_reset_hint(Relation index, uint64 lineage, SiftErrBuf *err) { SIFT_LEAF_TRY(
		sift_col_rel(index)->journal_hint_lineage = lineage;
		sift_col_rel(index)->journal_full_mask = 0;
	); }

SiftStatus sift_jrnl_set_full_mask(Relation index, uint16 mask, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_col_rel(index)->journal_full_mask = mask); }
SiftStatus sift_f2s3_jrnl_xact_hook_try(SiftErrBuf *err) { SIFT_LEAF_TRY(
		static bool hooked = false;

		sift_xact_touch();
		if (!hooked) {
			hooked = true;
			sift_xact_callback(jrnl_xact_cb, NULL);
			sift_subxact_callback(jrnl_subxact_cb, NULL);
		}
	); }

SiftStatus sift_jrnl_index_close(Relation index, bool queue_derived, SiftErrBuf *err) { SIFT_LEAF_TRY(
		if (queue_derived)
			sift_derived_queue_change(index, SIFT_BASE_L0_ROWS, GetCurrentSubTransactionId(), 0, true);
		index_close(index, NoLock);
	); }

SiftStatus
sift_jrnl_lock(Relation index, bool *got, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(*got = ConditionalLockRelation(index, ShareLock));
}
SiftStatus sift_jrnl_memo_begin(bool map_specs, uint64 *gen, SiftErrBuf *err) { SIFT_LEAF_TRY(*gen = sift_catmemo_begin(map_specs ? &map_spec_ring : &track_memo_ring)); }
bool sift_jrnl_memo_valid(bool map_specs, uint64 gen) { return sift_catmemo_valid(map_specs ? &map_spec_ring : &track_memo_ring, gen); }

SiftStatus
sift_f2s3_jrnl_hear_check_try(Relation heap, Relation index, bool *deaf_out, bool *ok, uint32 *witness,
							  bool *swap_ok_out, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		if (deaf_out)
			*deaf_out = sift_col_track_deaf(heap) != NULL;
		if (ok && witness) {
			Hear heard[2];

			sift_col_hear_read(RelationGetRelid(heap), index, sift_col_hear_find(index, true), heard);
			for (int i = 0; i < 2; i++) {
				ok[i] = heard[i].ok;
				witness[i] = heard[i].witness;
			}
		}
		if (swap_ok_out)
			*swap_ok_out = sift_f2_track_swap_witness(heap, index, witness);
	); }

SiftStatus sift_f2s3_jrnl_send_inval_try(Relation index, bool shared, SiftErrBuf *err) { SIFT_LEAF_TRY(
		if (shared) {
			SharedInvalidationMessage msg = {
				.rc = {SHAREDINVALRELCACHE_ID, MyDatabaseId, RelationGetRelid(index)}};

			SendSharedInvalidMessages(&msg, 1);
		}
		else
			CacheInvalidateRelcache(index);
	); }

SiftStatus
sift_f2s3_jrnl_changed_attrs_try(Relation heap, HeapTuple old, HeapTuple repl, uint64 *out,
								 SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		TupleDesc desc = RelationGetDescr(heap);

		*out = 0;
		for (int i = 0; i < desc->natts; i++) {
			Form_pg_attribute a = TupleDescAttr(desc, i);
			bool			  n1, n2;
			Datum			  v1, v2;

			if (a->attisdropped)
				continue;
			v1 = heap_getattr(old, i + 1, desc, &n1);
			v2 = heap_getattr(repl, i + 1, desc, &n2);
			if (n1 != n2 || (!n1 && !datumIsEqual(v1, v2, a->attbyval, a->attlen)))
				*out |= sift_journal_attr(i + 1);
		}
	); }

SiftStatus
sift_f2s3_jrnl_strong_rand_u64_try(uint64 *out, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		do {
			SIFT_INVARIANT(pg_strong_random(out, sizeof(*out)), "sift: could not generate a journal id");
		} while (*out == 0);
	); }

void sift_jrnl_attname(Relation rel, AttrNumber att, char *buf, Size cap) {
	const char *name = att == 0 ? RelationGetRelationName(rel)
								: NameStr(TupleDescAttr(RelationGetDescr(rel), att - 1)->attname);

	strlcpy(buf, name, cap);
}

AttrNumber
sift_jrnl_explicit(Relation index)
{
	const char *key;

	if (!sift_col_row_key_on(index))
		return InvalidAttrNumber;
	key = sift_col_options_row_key(index);
	for (int i = 0; i < IndexRelationGetNumberOfKeyAttributes(index); i++)
		if (strcmp(NameStr(TupleDescAttr(RelationGetDescr(index), i)->attname), key) == 0)
			return index->rd_index->indkey.values[i];
	return InvalidAttrNumber;
}
static int jrnl_key_status(Relation heap, AttrNumber att, bool require_notnull) {
	TupleDesc desc = RelationGetDescr(heap);

	if (att <= 0 || att > desc->natts || TupleDescAttr(desc, att - 1)->attisdropped)
		return SIFT_JID_NONE;
	if (!sift_conn_integer_type(TupleDescAttr(desc, att - 1)->atttypid))
		return SIFT_JID_NOT_INTEGER;
	if (require_notnull && !sift_col_row_key_notnull(heap, att))
		return SIFT_JID_NONE;
	return SIFT_JID_OK;
}
SiftStatus sift_jrnl_eligible(Relation heap, AttrNumber att, bool require_notnull, Oid *oid, int *status, SiftErrBuf *err) { SIFT_LEAF_TRY(
		*status = jrnl_key_status(heap, att, require_notnull);
		*oid = InvalidOid;
		if (*status == SIFT_JID_OK) {
			*oid = sift_col_row_key_unique(heap, att);
			if (!OidIsValid(*oid))
				*status = SIFT_JID_NONE;
		}
	); }

SiftStatus sift_jrnl_primary(Relation heap, Oid *oid, AttrNumber *att, SiftErrBuf *err) { SIFT_LEAF_TRY(*oid = sift_col_primary_key(heap, att)); }

SiftStatus
sift_jrnl_lock_key(Oid oid, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(LockRelationOid(oid, AccessShareLock));
}
bool sift_jrnl_shm(Size bytes, void **out) {
	if (sift_shm_is_exiting())
		return false;
	*out = sift_dsm_try(SIFT_KJ_SHM_NAME, bytes, jrnl_shm_init_cb);
	return true;
}

SiftStatus
sift_jrnl_edges(Oid objid, bool dependents, Oid consumer_heap, SiftDependEdge **out,
				Size *count, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		SiftDependScan scan;
		SiftDependEdge e, *arr = NULL;
		int			   n = 0, cap = 0;
		sift_depend_scan_begin(&scan, RelationRelationId, objid, dependents);
		while (sift_depend_scan_next(&scan, &e)) {
			if (OidIsValid(consumer_heap) && !sift_conn_is_consumer_edge(&e, consumer_heap))
				continue;
			if (n == cap) {
				cap = Max(8, cap * 2);
				arr = arr ? repalloc_array(arr, SiftDependEdge, cap) : palloc_array(SiftDependEdge, cap);
			}
			arr[n++] = e;
		}
		sift_depend_scan_end(&scan);
		*out = arr;
		*count = n;
	); }

SiftStatus
sift_jrnl_has_consumer(Oid origin, Oid heap, bool *found, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		SiftDependScan scan;
		SiftDependEdge edge;

		*found = false;
		sift_depend_scan_begin(&scan, RelationRelationId, origin, true);
		while (sift_depend_scan_next(&scan, &edge)) {
			if (sift_conn_is_consumer_edge(&edge, heap)) {
				*found = true;
				break;
			}
		}
		sift_depend_scan_end(&scan);
	); }

SiftStatus
sift_jrnl_index_oids(Relation heap, Oid **out, Size *count, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		List *oids = RelationGetIndexList(heap);
		int	  n = list_length(oids), i = 0;
		Oid	 *arr = n > 0 ? palloc_array(Oid, n) : NULL;

		foreach_oid(oid, oids)
			arr[i++] = oid;
		list_free(oids);
		*out = arr;
		*count = n;
	); }

SiftStatus sift_jrnl_unique_att(Relation heap, Oid index, AttrNumber *att, SiftErrBuf *err) { SIFT_LEAF_TRY(
		AttrNumber key = sift_col_unique_key_att(index, NULL);

		*att = jrnl_key_status(heap, key, true) == SIFT_JID_OK ? key : InvalidAttrNumber;
	); }

SiftStatus sift_jrnl_consumer_att(Oid index, Oid heap, AttrNumber *att, SiftErrBuf *err) { SIFT_LEAF_TRY(
		*att = InvalidAttrNumber;
		if (get_rel_relkind(index) == RELKIND_INDEX && IndexGetRelation(index, true) == heap)
			*att = sift_col_unique_key_att(index, NULL);
	); }

SiftStatus sift_jrnl_heap_open(Oid oid, Relation *out, SiftErrBuf *err) { SIFT_LEAF_TRY(*out = table_open(sift_rel_must_exist(oid), NoLock)); }
SiftStatus sift_jrnl_key_att(Oid index, AttrNumber *att, SiftErrBuf *err) { SIFT_LEAF_TRY(*att = sift_col_unique_key_att(index, NULL)); }
SiftStatus sift_jrnl_check_dependency(Relation heap, Oid oid, AttrNumber att, SiftErrBuf *err) { SIFT_LEAF_TRY(
		if ((sift_col_is_index_oid(oid) || sift_relid_relam(oid) == sift_catalog()->preagg_am ||
			 sift_relid_relam(oid) == sift_catalog()->scope_am) &&
			IndexGetRelation(oid, true) != RelationGetRelid(heap))
			ereport(ERROR, (errcode(ERRCODE_DEPENDENT_OBJECTS_STILL_EXIST),
							errmsg("cannot drop NOT NULL on column \"%s\" used as a journal key",
								   NameStr(TupleDescAttr(RelationGetDescr(heap), att - 1)->attname)),
							errdetail("Index \"%s\" depends on this journal key.", get_rel_name(oid))));
	); }

SiftStatus sift_jrnl_lookup_spec(Relation heap, Oid oid, AttrNumber *lk, AttrNumber *k0, AttrNumber *k1, bool *valid, bool *overflow, SiftErrBuf *err) { SIFT_LEAF_TRY(
		if (sift_col_is_index_oid(oid) || sift_derived_kind(sift_relid_relam(oid)) == SIFT_AM_PREAGG) {
			Relation dep = NULL;

			if (!sift_list_lookup_open_index(oid, false, &dep))
				*overflow = true;
			else if (dep) {
				Oid			hoid = RelationGetRelid(heap);
				const char *list;

				if (dep->rd_index && dep->rd_index->indrelid != hoid &&
					(list = sift_list_lookup_option(dep)))
				{
					SiftListLookupDecl *d = sift_list_lookup_parse(list, "");

					if (sift_conn_relation_oid(dep->rd_index->indrelid, d->schema[1], d->relation[1],
											   NoLock, true) == hoid)
					{
						*lk = get_attnum(hoid, d->lk_attr);
						*k0 = get_attnum(hoid, d->key[0]);
						*k1 = d->key[1] ? get_attnum(hoid, d->key[1]) : InvalidAttrNumber;
						*valid = AttributeNumberIsValid(*lk) && AttributeNumberIsValid(*k0) &&
								 (!d->key[1] || AttributeNumberIsValid(*k1));
					}
				}
				index_close(dep, AccessShareLock);
			}
		}
	); }

SiftStatus sift_jrnl_tuple_text(Relation heap, Relation index, HeapTuple tup, const Datum *values, const bool *isnull, AttrNumber att, const char **data, uint32 *len, text **owned, bool *covered, SiftErrBuf *err) { SIFT_LEAF_TRY(
		TupleDesc desc = RelationGetDescr(heap);
		bool	  missing = true;
		Datum	  value = 0;

		if (att > 0 && att <= desc->natts && !TupleDescAttr(desc, att - 1)->attisdropped) {
			if (tup)
				value = heap_getattr(tup, att, desc, &missing);
			else {
				int pos = jrnl_find_indkey(index, att, false);

				if (pos >= 0) {
					missing = isnull[pos];
					value = values[pos];
				}
				else if (covered)
					*covered = false;
			}
		}
		if (!missing) {
			text *t = DatumGetTextPP(value);

			*data = VARDATA_ANY(t);
			*len = VARSIZE_ANY_EXHDR(t);
			if ((Pointer) t != DatumGetPointer(value))
				*owned = t;
		}
	); }

SiftStatus
sift_f2s3_jrnl_ended_keys_try(Relation heap, HeapTuple old, HeapTuple repl, AttrNumber att, uint64 attrs,
							  bool *old_null, bool *old_ok, int64 *old_k, bool *new_null, bool *new_ok,
							  int64 *new_k, uint64 *tid_out, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		TupleDesc desc = RelationGetDescr(heap);
		Oid		  typid = TupleDescAttr(desc, att - 1)->atttypid;
		Datum	  key = heap_getattr(old, att, desc, old_null);

		*tid_out = repl ? sift_f2_tid(&repl->t_self) : 0;
		*old_k = 0;
		*old_ok = !*old_null && sift_col_int_datum(typid, key, old_k);
		*new_null = false;
		*new_ok = false;
		*new_k = 0;
		if (repl && (attrs & sift_journal_attr(att))) {
			key = heap_getattr(repl, att, desc, new_null);
			*new_ok = !*new_null && sift_col_int_datum(typid, key, new_k);
		}
	); }

void sift_f2s3_jrnl_added_extract(Relation heap, Relation index, const Datum *values, const bool *isnull, ItemPointer heap_tid, AttrNumber key_att, bool *has_key, int64 *key_out, uint64 *tid_out) {
	int pos = AttributeNumberIsValid(key_att) ? jrnl_find_indkey(index, key_att, true) : -1;

	*tid_out = sift_f2_tid(heap_tid);
	*key_out = 0;
	*has_key = pos >= 0 && !isnull[pos] &&
			   sift_col_int_datum(TupleDescAttr(RelationGetDescr(heap), key_att - 1)->atttypid,
								  values[pos], key_out);
}
SiftStatus sift_jrnl_fetch(Relation heap, ItemPointer tid, HeapTuple tup, Buffer *buf, bool *found, SiftErrBuf *err) { SIFT_LEAF_TRY(
		*tup = (HeapTupleData){.t_self = *tid};
		*buf = InvalidBuffer;
		*found = heap_fetch(heap, SnapshotAny, tup, buf, false);
	); }

static BlockNumber
bl_next_blk(ReadStream *s pg_attribute_unused(), void *arg, void *pb pg_attribute_unused())
{
	return ((BlHrefCur *) arg)->bpos < ((BlHrefCur *) arg)->nblks
			   ? ((BlHrefCur *) arg)->blks[((BlHrefCur *) arg)->bpos++]
			   : InvalidBlockNumber;
}
/* Adds `batch` to the slab in `buf` and logs that. The buffer is locked, and both were checked against its page. */
static void
bl_log_l0_append(Relation rel, Buffer buf, void *rec, uint32 rec_len, bool is_new, char *batch, uint32 batch_len)
{
	Page		page = BufferGetPage(buf);

	START_CRIT_SECTION();
	sift_rs_l0_apply_page(page, rec, batch);
	MarkBufferDirty(buf);
	if (RelationNeedsWAL(rel)) {
		XLogBeginInsert();
		XLogRegisterData(rec, rec_len);
		XLogRegisterBuffer(0, buf, is_new ? REGBUF_WILL_INIT : REGBUF_STANDARD);
		XLogRegisterBufData(0, batch, batch_len);
		PageSetLSN(page, XLogInsert(BL_RMGR_ID, BL_XLOG_L0_APPEND));
	}
	END_CRIT_SECTION();
}
SiftStatus sift_l0_log_append(Relation rel, Buffer buf, void *rec, uint32 rec_len, bool is_new, char *batch, uint32 batch_len, SiftErrBuf *err) { SIFT_LEAF_TRY(bl_log_l0_append(rel, buf, rec, rec_len, is_new, batch, batch_len)); }
/* Opens a cursor over the rows of the heap of `index`; its blocks, when given, are read in their order. With `any` it finds
 * the rows of the running transaction, else those that `snap` sees, or without one those that a vacuum keeps. */
static BlHrefCur *
href_open(Relation index, Snapshot snap, bool any, const bool *want_att, BlockNumber *blks, uint32 nblks,
			   Datum **values, bool **isnull)
{
	BlHrefCur  *c = palloc0_object(BlHrefCur);
	int			natts = index->rd_index->indnatts;

	c->heap = table_open(index->rd_index->indrelid, AccessShareLock);
	c->iinfo = BuildIndexInfo(index);
	c->estate = CreateExecutorState();
	*values = c->values = palloc_array(Datum, natts);
	*isnull = c->isnull = palloc_array(bool, natts);
	c->held = InvalidBuffer;
	c->pruned = want_att != NULL;
	if (c->pruned)
		memcpy(c->want_att, want_att, sizeof(c->want_att));
	if (!any && !snap)
		InitNonVacuumableSnapshot(c->nonvac, GlobalVisTestFor(c->heap));
	c->snap = any ? SnapshotAny : snap ? snap : &c->nonvac;
	c->slot = table_slot_create(c->heap, NULL);
	c->is_heap = c->heap->rd_rel->relam == HEAP_TABLE_AM_OID;
	if (blks && c->is_heap) {
		c->blks = blks;
		c->nblks = nblks;
		if (nblks >= 4)
			c->stream = read_stream_begin_relation(READ_STREAM_DEFAULT, NULL, c->heap, MAIN_FORKNUM, bl_next_blk, c, 0);
	}
	else if (blks)
		c->fetch = sift_table_index_fetch_begin(c->heap);
	return c;
}
SiftStatus
sift_href_open(Relation index, Snapshot snap, bool any, const bool *want_att, BlockNumber *blks, uint32 nblks,
			   Datum **values, bool **isnull, BlHrefCur **out, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(*out = href_open(index, snap, any, want_att, blks, nblks, values, isnull));
}

static void
href_close(BlHrefCur *c)
{
	ExecDropSingleTupleTableSlot(c->slot);
	if (BufferIsValid(c->held))
		ReleaseBuffer(c->held);
	if (c->stream)
		read_stream_end(c->stream);
	if (c->fetch)
		table_index_fetch_end(c->fetch);
	FreeExecutorState(c->estate);
	table_close(c->heap, AccessShareLock);
	pfree(c);
}
SiftStatus sift_href_close(BlHrefCur *c, SiftErrBuf *err) { SIFT_LEAF_TRY(href_close(c)); }

/* Goes to the row at `ctid`, and says whether the running transaction wrote it. */
static bool
href_fetch_own(BlHrefCur *c, const ItemPointerData *ctid)
{
	ItemPointerData tid = *ctid;
	HeapTuple	t;
	bool		own, should_free;

	if (!table_tuple_fetch_row_version(c->heap, &tid, SnapshotAny, c->slot))
		return false;
	t = ExecFetchSlotHeapTuple(c->slot, false, &should_free);
	own = !HeapTupleHeaderXminInvalid(t->t_data) &&
		TransactionIdIsCurrentTransactionId(HeapTupleHeaderGetRawXmin(t->t_data));
	if (should_free)
		heap_freetuple(t);
	return own;
}
SiftStatus sift_href_fetch_own(BlHrefCur *c, const ItemPointerData *ctid, bool *out, SiftErrBuf *err) { SIFT_LEAF_TRY(*out = href_fetch_own(c, ctid)); }

static void
href_row_info(HeapTupleHeader row, bool *frozen, CommandId *cmin)
{
	*frozen = HeapTupleHeaderXminFrozen(row);
	*cmin = TransactionIdIsCurrentTransactionId(HeapTupleHeaderGetRawXmin(row)) ? HeapTupleHeaderGetCmin(row) : 0;
}

/* Pins the block of the heap that has `tid`, the next one of the stream when there is one. */
static void
href_hold_block(BlHrefCur *c, BlockNumber blk)
{
	if (BufferIsValid(c->held) && BufferGetBlockNumber(c->held) == blk)
		return;
	if (!c->stream) {
		c->held = ReleaseAndReadBuffer(c->held, c->heap, blk);
		return;
	}
	while (!BufferIsValid(c->held) || BufferGetBlockNumber(c->held) != blk) {
		if (BufferIsValid(c->held))
			ReleaseBuffer(c->held);
		c->held = read_stream_next_buffer(c->stream, NULL);
		SIFT_INVARIANT(BufferIsValid(c->held), "the read stream of the heap blocks ended before the references did");
	}
}

/* Goes to the row at `ctid`, and says whether the snapshot of the cursor sees it. `cmin` is 0 for rows of others. */
static bool
href_fetch(BlHrefCur *c, const ItemPointerData *ctid, bool *frozen, CommandId *cmin)
{
	ItemPointerData tid = *ctid;
	bool		found, again = false, all_dead = false;
	TransactionId xmin = InvalidTransactionId;
	uint32		holdoff;

	if (!c->is_heap) {
		HeapTuple	t;
		bool		should_free;

		if (!table_index_fetch_tuple(c->fetch, &tid, c->snap, c->slot, &again, &all_dead))
			return false;
		t = ExecFetchSlotHeapTuple(c->slot, false, &should_free);
		href_row_info(t->t_data, frozen, cmin);
		if (should_free)
			heap_freetuple(t);
		return true;
	}
	href_hold_block(c, ItemPointerGetBlockNumber(&tid));
	LockBuffer(c->held, BUFFER_LOCK_SHARE);
	/* The search raises serialization failures, and the cursor gives up the buffer before the abort frees the lock. */
	holdoff = InterruptHoldoffCount;
	PG_TRY();
	{
		found = heap_hot_search_buffer(&tid, c->heap, c->held, c->snap, &c->htup, &all_dead, true);
		if (found) {
			href_row_info(c->htup.t_data, frozen, cmin);
			xmin = HeapTupleHeaderGetXmin(c->htup.t_data);
		}
	}
	PG_CATCH();
	{
		/* the error zeroed the count, which holds one for the lock unless the buffer is a local one */
		InterruptHoldoffCount = holdoff;
		LockBuffer(c->held, BUFFER_LOCK_UNLOCK);
		PG_RE_THROW();
	}
	PG_END_TRY();
	LockBuffer(c->held, BUFFER_LOCK_UNLOCK);
	if (!found)
		return false;
	if (IsMVCCSnapshot(c->snap))
		PredicateLockTID(c->heap, &c->htup.t_self, c->snap, xmin);
	ExecStoreBufferHeapTuple(&c->htup, c->slot, c->held);
	return true;
}
SiftStatus sift_href_fetch(BlHrefCur *c, const ItemPointerData *ctid, bool *frozen, CommandId *cmin, bool *out, SiftErrBuf *err) { SIFT_LEAF_TRY(*out = href_fetch(c, ctid, frozen, cmin)); }

/* Computes the columns of the index for the row that was fetched last. */
static void
href_project(BlHrefCur *c)
{
	ExprContext *ec = GetPerTupleExprContext(c->estate);
	IndexInfo  *ii = c->iinfo;
	ListCell   *lc;

	ec->ecxt_scantuple = c->slot;
	if (!c->pruned) {
		FormIndexDatum(ii, c->slot, c->estate, c->values, c->isnull);
		return;
	}
	if (ii->ii_Expressions != NIL && ii->ii_ExpressionsState == NIL)
		ii->ii_ExpressionsState = ExecPrepareExprList(ii->ii_Expressions, c->estate);
	lc = list_head(ii->ii_ExpressionsState);
	for (int i = 0; i < ii->ii_NumIndexAttrs; i++) {
		int			attno = ii->ii_IndexAttrNumbers[i];
		ExprState  *es = NULL;

		if (attno == 0) {
			es = (ExprState *) lfirst(lc);
			lc = lnext(ii->ii_ExpressionsState, lc);
		}
		c->isnull[i] = true;
		c->values[i] = (Datum) 0;
		if (c->want_att[i])
			c->values[i] = es ? ExecEvalExpr(es, ec, &c->isnull[i]) : slot_getattr(c->slot, attno, &c->isnull[i]);
	}
}
SiftStatus sift_href_project(BlHrefCur *c, SiftErrBuf *err) { SIFT_LEAF_TRY(href_project(c)); }

static void
href_reset(BlHrefCur *c)
{
	ResetExprContext(GetPerTupleExprContext(c->estate));
}
SiftStatus sift_href_reset(BlHrefCur *c, SiftErrBuf *err) { SIFT_LEAF_TRY(href_reset(c)); }

#ifdef SIFT_TESTING
/* Waits until a backend collects what writers of the shard queue, and with `second` until one of them has. */
static void
sift_test_wait_gathering(Relation rel, uint64 part_id, uint32 shard, bool second)
{
	SiftCombQueue *q = &sift_part_stripes()[sift_part_shard_stripe(&rel->rd_locator, part_id, shard & SIFT_L0_GC_SHARD_MASK)];

	for (int i = 0; i < 5000; i++) {
		if (pg_atomic_read_u32(&q->test_gathering) != 0 && (!second || pg_atomic_read_u32(&q->wait_head) != SIFT_COMB_NONE))
			break;
		CHECK_FOR_INTERRUPTS();
		pg_usleep(1000);
	}
}
SiftStatus sift_test_shard_wait(Relation rel, uint64 part_id, uint32 shard, bool second, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_test_wait_gathering(rel, part_id, shard, second)); }

static void
bl_hot_exit(uint64 part_id)
{
	ereport(FATAL, (errcode(ERRCODE_ADMIN_SHUTDOWN),
					errmsg("sift: the backend exits holding the entry of partition %llu (test)", (unsigned long long) part_id)));
}
SiftStatus sift_test_hot_exit(uint64 part_id, SiftErrBuf *err) { SIFT_LEAF_TRY(bl_hot_exit(part_id)); }
#endif
