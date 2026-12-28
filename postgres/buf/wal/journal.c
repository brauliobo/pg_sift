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

#define sift_f2s3_jrnl_xact_cb_rs ((void (*)(int event)) sift_vtbl_f2_storage_host_pg[204])
#define sift_f2s3_jrnl_subxact_cb_rs ((void (*)(int event, SubTransactionId mysubid, SubTransactionId parentsubid)) sift_vtbl_f2_storage_host_pg[202])
#define sift_f2s3_jrnl_shm_init_rs ((void (*)(void *ptr)) sift_vtbl_f2_storage_host_pg[201])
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

typedef struct JrnlSnapInfo {
	uint32 xmin;
	bool   is_mvcc;
	bool   baseline_in_snap;
} JrnlSnapInfo;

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

SiftStatus sift_f2s3_jrnl_xid_status_try(TransactionId xid, bool *aborted_out, bool *committed_out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		bool committed = TransactionIdDidCommit(xid);

		if (aborted_out)
			*aborted_out = !TransactionIdIsCurrentTransactionId(xid) &&
						   !TransactionIdIsInProgress(xid) && !committed;
		if (committed_out)
			*committed_out = committed;
	); }

SiftStatus sift_f2s3_jrnl_snap_info_try(Snapshot snap, TransactionId baseline_xid, JrnlSnapInfo *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		out->xmin = snap->xmin;
		out->is_mvcc = snap->snapshot_type == SNAPSHOT_MVCC;
		out->baseline_in_snap =
			TransactionIdIsNormal(baseline_xid) &&
			(TransactionIdIsCurrentTransactionId(baseline_xid) || XidInMVCCSnapshot(baseline_xid, snap));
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

SiftStatus sift_jrnl_index_open(Oid oid, Relation *out, SiftErrBuf *err) { SIFT_LEAF_TRY(*out = try_index_open(oid, RowExclusiveLock)); }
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
void sift_jrnl_unlock(Relation index) { UnlockRelation(index, ShareLock); }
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
void sift_jrnl_heap_close(Relation heap) { table_close(heap, NoLock); }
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

static inline void
sift_manifest_route_reset(SiftManifestRoute *route)
{
	route->entry.part_id = 0;
}


static bool bl_stage_cbs_reg, bl_layout_cbs_reg;
static BlockNumber
bl_next_blk(ReadStream *s pg_attribute_unused(), void *arg, void *pb pg_attribute_unused())
{
	return ((BlHrefCur *) arg)->bpos < ((BlHrefCur *) arg)->nblks
			   ? ((BlHrefCur *) arg)->blks[((BlHrefCur *) arg)->bpos++]
			   : InvalidBlockNumber;
}
static void
bl_stage_subxact_fn(SubXactEvent ev, SubTransactionId m, SubTransactionId p, void *a pg_attribute_unused())
{
	if (ev == SUBXACT_EVENT_ABORT_SUB || ev == SUBXACT_EVENT_COMMIT_SUB)
		SIFT_RS_CALL(NULL, sift_r3_stage_subxact_cb(ev == SUBXACT_EVENT_COMMIT_SUB, m, p, &_sift_eb));
}
static void bl_layout_xact_fn(XactEvent ev, void *a pg_attribute_unused()) { if (sift_xact_is_end(ev)) sift_r3_sf_layout_on_xact_end(); }
static void
bl_layout_subxact_fn(SubXactEvent ev, SubTransactionId m, SubTransactionId p, void *a pg_attribute_unused())
{
	if (ev == SUBXACT_EVENT_ABORT_SUB || ev == SUBXACT_EVENT_COMMIT_SUB)
		sift_r3_sf_layout_on_subxact(ev == SUBXACT_EVENT_COMMIT_SUB, m, p);
}
static void
bl_stage_xact_fn(XactEvent ev, void *a pg_attribute_unused()) {
	int			k = ev == XACT_EVENT_PRE_COMMIT || ev == XACT_EVENT_PRE_PREPARE ? 1 : (ev == XACT_EVENT_ABORT || ev == XACT_EVENT_PARALLEL_ABORT ? 2 : (ev == XACT_EVENT_COMMIT || ev == XACT_EVENT_PREPARE || ev == XACT_EVENT_PARALLEL_COMMIT ? 3 : 0));
	if (k > 0)
		SIFT_RS_CALL(NULL, sift_r3_stage_xact_cb(k, &_sift_eb));
}
static void
bl_op_l0_stage(uint32 op, StageRows *r) {
	int32		k = r->kind, s = r->mode;
	Relation	rel = (Relation) r->relation;
	if (op == 4) {
		if (k == 0) {
			if (s == 0) {
				Buffer		buf = (Buffer) r->result_code;
				Page		pg = BufferGetPage(buf);
				START_CRIT_SECTION();
				sift_rs_l0_apply_page(pg, r->rows, BL_C(char, r->page));
				MarkBufferDirty(buf);
				if (RelationNeedsWAL(rel)) {
					XLogBeginInsert();
					XLogRegisterData(BL_M(char, r->rows), (uint32) r->oid);
					XLogRegisterBuffer(0, buf, r->count ? REGBUF_WILL_INIT : REGBUF_STANDARD);
					XLogRegisterBufData(0, BL_M(char, r->page), r->block);
					PageSetLSN(pg, XLogInsert(BL_RMGR_ID, BL_XLOG_L0_APPEND));
				}
				END_CRIT_SECTION();
			}
			else if (s == 2) {
				XLogReaderState *xr = BL_M(XLogReaderState, r->relation);
				Buffer		buf = InvalidBuffer;
				Size		bl = 0;
				r->count = (r->result_code ? XLogReadBufferForRedoExtended(xr, 0, RBM_ZERO_AND_LOCK, false, &buf) : XLogReadBufferForRedo(xr, 0, &buf)) == BLK_NEEDS_REDO;
				r->detail = (int) buf;
				r->rows = BufferIsValid(buf) ? BufferGetPage(buf) : NULL;
				r->page = r->count && !r->ordinal ? XLogRecGetBlockData(xr, 0, &bl) : NULL;
				r->value = bl;
			}
			else
				s == 1
					? (void) (*r = (StageRows){.value = BL_M(XLogReaderState, r->relation)->EndRecPtr,
												 .relation = r->relation, .rows = XLogRecGetData(BL_M(XLogReaderState, r->relation)),
												 .oid = XLogRecGetDataLen(BL_M(XLogReaderState, r->relation)),
												 .kind = k, .mode = s, .result_code = XLogRecHasBlockRef(BL_M(XLogReaderState, r->relation), 0)})
				: s == 3 ? (PageSetLSN(BufferGetPage((Buffer) r->result_code), r->value),
							MarkBufferDirty((Buffer) r->result_code))
						 : appendStringInfoString(BL_M(StringInfoData, r->relation), BL_C(char, r->rows));
		}
		else if (k == 1) {
			if (s == 6) {
				ResourceOwner sv = CurrentResourceOwner;
				PG_TRY();
				{
					CurrentResourceOwner = TopTransactionResourceOwner;
					sift_spool_write(BL_M(SiftSpool, r->relation), r->rows, (Size) r->value);
				}
				PG_FINALLY();
				{
					CurrentResourceOwner = sv;
				}
				PG_END_TRY();
			}
			else
				s == 0	 ? (void) (r->result_code = rel->rd_rel->relkind != RELKIND_INDEX ||
														get_rel_relam(rel->rd_index->indrelid) != HEAP_TABLE_AM_OID
													? SIFT_STAGE_VALUES
													: (!rel->rd_index->indisvalid ? SIFT_STAGE_HEAP_VALUES
																				  : SIFT_STAGE_HEAP_REFS))
				: s == 1 ? (void) (r->page = (void *) sift_manifest_route(rel, r->rows, BL_C(uint8, r->page)))
				: s == 2 ? (void) (r->result_code = sift_manifest_route_check(rel, r->value, BL_C(uint8, r->rows),
																		  BL_C(uint8, r->page),
																		  BL_M(SiftPartitionEntry, r->buffer)))
				: s == 3 ? sift_cdi_restore_updates(rel, BL_M(SiftTxnStage, r->rows))
				: s == 4 ? (void) (r->rows = bms_add_member(BL_M(Bitmapset, r->relation), r->result_code))
				: s == 5 ? (void) (r->rows = sift_spool_pool(BL_M(SiftSpoolPool, r->relation)))
				: s == 7
					? sift_manifest_lock_part(rel, &r->value, (const uint8 **) &r->rows,
											  BL_M(SiftPartitionEntry, r->page))
					: sift_part_tail_widen_l0_bounds(rel, BL_C(SiftPartitionEntry, r->rows),
													 BL_M(SiftPartTailView, r->page), BL_C(SiftL0Bounds, r->buffer));
		}
		else if (k == 2) {
			if (s == 0) {
				SIFT_INVARIANT(!RecoveryInProgress(), "sift: a micro-slab is flushed on a primary, a standby reads it in memory (col/f2/f2_slab_view.h)");
				SIFT_F2_GATE(SIFT_F2_GATE_SLAB_FLUSH);
				sift_col_meta_maybe_upgrade_24(rel);
				r->size = sift_maint_step_bytes();
				r->count = sift_maint_step_active();
				r->result_code = sift_part_lock_mode_held(rel, r->value, SIFT_PART_CHANGE, ExclusiveLock) || sift_maint_step_spent(sift_f2_step_budget());
			}
			else if (s == 3) {
#ifdef SIFT_TESTING
				SiftCombQueue *q = &sift_part_stripes()[sift_part_shard_stripe(&rel->rd_locator, r->value, r->oid & SIFT_L0_GC_SHARD_MASK)];
				for (int i = 0; i < 5000; i++) {
					if (pg_atomic_read_u32(&q->test_gathering) != 0 && (!r->result_code || pg_atomic_read_u32(&q->wait_head) != SIFT_COMB_NONE))
						break;
					CHECK_FOR_INTERRUPTS();
					pg_usleep(1000);
				}
#endif
			}
			else if (s == 5)
				ereport(FATAL, (errcode(ERRCODE_ADMIN_SHUTDOWN), errmsg("sift: the backend exits holding the entry of partition %llu (test)", (unsigned long long) r->value)));
			else
				s == 1	 ? sift_f2_pace_pay()
				: s == 2 ? (sift_pend_del_request_ready(rel, BL_C(SiftPartitionEntry, r->rows)->part_id,
														BL_C(SiftPartitionEntry, r->rows)->key_lo),
							sift_f2_maint_note_flushes(rel, BL_C(SiftPartitionEntry, r->rows), 1))
				: s == 4 ? sift_derived_request_for_base_part(
							   rel,
							   r->result_code == 2 ? (SIFT_BASE_COMPRESSED | SIFT_BASE_REBUILT)
											   : (r->result_code > 0 ? SIFT_BASE_COMPRESSED : SIFT_BASE_L0_PUBLISHED),
							   0)
				: s == 6 ? sift_f2_maint_request_settle(rel, r->value, BL_C(uint8, r->rows))
						 : (void) (r->result_code == 0	 ? (SIFT_F2_GATE(SIFT_F2_GATE_HOT_FLUSH), 0)
								   : r->result_code == 1 ? (SIFT_F2_GATE(SIFT_F2_GATE_HOT_FLUSH_PREPARE), 0)
								   : r->result_code == 2 ? (SIFT_F2_GATE(SIFT_F2_GATE_L0_SHARD), 0)
													 : (SIFT_F2_GATE(SIFT_F2_GATE_HOT_SEAL), 0));
		}
		else if (k == 4) {
			const SiftL0PageIO *io = BL_C(SiftL0PageIO, r->relation);
			const SiftL0ScanVisitor *v = BL_C(SiftL0ScanVisitor, r->relation);
			if (s <= 5)
				s == 1 ? (void) (r->result_code = (int) BL_C(SiftHrefVis, r->relation)
													->xid_status(BL_C(SiftHrefVis, r->relation)->ctx, r->oid))
				: s == 2 ? (void) (r->result_code = BL_C(SiftHrefVis, r->relation)
													->pend_deleted(BL_C(SiftHrefVis, r->relation)->ctx,
																   BL_C(SiftL0HeapRef, r->rows)))
				: s == 3
					? (void) (r->result_code = BL_C(SiftHrefHeap, r->relation)
											   ->fetch(BL_C(SiftHrefHeap, r->relation)->ctx,
													   BL_C(SiftL0HeapRef, r->rows), BL_M(SiftHrefTuple, r->page)))
				: s == 4 ? BL_C(SiftHrefHeap, r->relation)
							   ->hit(BL_C(SiftHrefHeap, r->relation)->ctx, BL_C(SiftL0HeapRef, r->rows), r->oid,
									 r->block)
						 : ((SiftL0AnchorFn) r->relation)(r->rows, r->oid,
													  (SiftL0Totals){.pages = r->block, .rows = r->value});
			else if (s <= 12)
				s == 6	  ? (void) (r->oid = io->alloc(io->ctx))
				: s == 7  ? (void) (r->count = io->alloc_pooled(io->ctx, BL_M(BlockNumber, r->rows), r->result_code))
				: s == 8  ? io->record_begin(io->ctx)
				: s == 9  ? (void) (r->rows = io->record_page(io->ctx, r->oid, (SiftPageType) r->block,
															  r->result_code != 0))
				: s == 10 ? io->record_done(io->ctx)
				: s == 11
					? io->record_abort(io->ctx)
					: (void) (r->rows = (void *) io->read_lock(io->ctx, r->oid, (SiftPageType) r->block));
			else if (s <= 19)
				s == 13	  ? v->page(v->ctx, r->oid, BL_C(char, r->rows))
				: s == 14 ? v->after_page(v->ctx, r->oid)
				: s == 15 ? v->slab(v->ctx, r->oid)
				: s == 16 ? v->refs(v->ctx, BL_C(SiftL0HeapRef, r->rows), r->oid)
				: s == 17 ? v->batch(v->ctx, BL_C(SiftL0BatchHeader, r->rows))
				: s == 18 ? v->dels(v->ctx, BL_C(SiftPendDelRec, r->rows), (uint16) r->oid)
						  : (void) (r->result_code = v->stop(v->ctx));
			else
				BL_M(SiftTxnStage, r->rows)->host_event(rel, BL_M(SiftTxnStage, r->rows), (SiftStageEvent) r->result_code, r->oid, r->block);
		}
		return;
	}
	if (k == 0) {
		if (s == 0) {
			BlHrefCur  *c = palloc0(sizeof(*c));
			Snapshot	sn = (Snapshot) r->rows;
			*c = (BlHrefCur){.heap = table_open(rel->rd_index->indrelid, AccessShareLock),
							 .iinfo = BuildIndexInfo(rel),
							 .estate = CreateExecutorState(),
							 .values = palloc(rel->rd_index->indnatts * sizeof(Datum)),
							 .isnull = palloc(rel->rd_index->indnatts * sizeof(bool)),
							 .held = InvalidBuffer,
							 .pruned = r->count != 0};
			c->snap = r->result_code ? SnapshotAny : (sn ? sn : (InitNonVacuumableSnapshot(c->nonvac, GlobalVisTestFor(c->heap)), &c->nonvac));
			c->slot = table_slot_create(c->heap, NULL);
			c->is_heap = c->heap->rd_rel->relam == HEAP_TABLE_AM_OID;
			if (r->page)
				memcpy(c->want_att, r->page, sizeof(c->want_att));
			if (r->buffer)
				c->is_heap
					? (c->blks = BL_M(BlockNumber, r->buffer), c->nblks = r->oid,
					   (void) (c->stream = c->nblks >= 4
											   ? read_stream_begin_relation(READ_STREAM_DEFAULT, NULL, c->heap,
																			MAIN_FORKNUM, bl_next_blk, c, 0)
											   : NULL))
					: (void) (c->fetch = sift_table_index_fetch_begin(c->heap));
			r->source = c;
			r->target = c->values;
			r->entry = c->isnull;
		}
		else if (s == 1) {
			BlHrefCur  *c = BL_M(BlHrefCur, r->relation);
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
		else if (s == 2) {
			BlHrefCur  *c = BL_M(BlHrefCur, r->relation);
			ItemPointerData tid = *BL_C(ItemPointerData, r->rows);
			bool		ag = false, ad = false, sf;
			if (r->result_code) {
				r->count = 0;
				if (table_tuple_fetch_row_version(c->heap, &tid, SnapshotAny, c->slot)) {
					HeapTuple	t = ExecFetchSlotHeapTuple(c->slot, false, &sf);
					r->count = !HeapTupleHeaderXminInvalid(t->t_data) && TransactionIdIsCurrentTransactionId(HeapTupleHeaderGetRawXmin(t->t_data));
					if (sf)
						heap_freetuple(t);
				}
			}
			else if (c->is_heap) {
				bool		found;
				TransactionId xmin = InvalidTransactionId;
				if (!BufferIsValid(c->held) || BufferGetBlockNumber(c->held) != ItemPointerGetBlockNumber(&tid)) {
					if (c->stream)
						while (!BufferIsValid(c->held) || BufferGetBlockNumber(c->held) != ItemPointerGetBlockNumber(&tid)) {
							if (BufferIsValid(c->held))
								ReleaseBuffer(c->held);
							c->held = read_stream_next_buffer(c->stream, NULL);
							SIFT_INVARIANT(BufferIsValid(c->held), "the read stream of the heap blocks ended before the references did");
						}
					else
						c->held = ReleaseAndReadBuffer(c->held, c->heap, ItemPointerGetBlockNumber(&tid));
				}
				LockBuffer(c->held, BUFFER_LOCK_SHARE);
				found = heap_hot_search_buffer(&tid, c->heap, c->held, c->snap, &c->htup, &ad, true);
				if (found) {
					r->detail = HeapTupleHeaderXminFrozen(c->htup.t_data);
					r->oid = TransactionIdIsCurrentTransactionId(HeapTupleHeaderGetRawXmin(c->htup.t_data)) ? HeapTupleHeaderGetCmin(c->htup.t_data) : 0;
					xmin = HeapTupleHeaderGetXmin(c->htup.t_data);
				}
				LockBuffer(c->held, BUFFER_LOCK_UNLOCK);
				if (found) {
					if (IsMVCCSnapshot(c->snap))
						PredicateLockTID(c->heap, &c->htup.t_self, c->snap, xmin);
					ExecStoreBufferHeapTuple(&c->htup, c->slot, c->held);
				}
				r->count = found;
			}
			else if ((r->count = table_index_fetch_tuple(c->fetch, &tid, c->snap, c->slot, &ag, &ad))) {
				HeapTuple	h = ExecFetchSlotHeapTuple(c->slot, false, &sf);
				r->detail = HeapTupleHeaderXminFrozen(h->t_data);
				r->oid = TransactionIdIsCurrentTransactionId(HeapTupleHeaderGetRawXmin(h->t_data)) ? HeapTupleHeaderGetCmin(h->t_data) : 0;
				if (sf)
					heap_freetuple(h);
			}
		}
		else if (s == 3) {
			BlHrefCur  *c = BL_M(BlHrefCur, r->relation);
			ExprContext *ec = GetPerTupleExprContext(c->estate);
			ec->ecxt_scantuple = c->slot;
			if (!c->pruned)
				FormIndexDatum(c->iinfo, c->slot, c->estate, c->values, c->isnull);
			else {
				IndexInfo  *ii = c->iinfo;
				ListCell   *lc;
				if (ii->ii_Expressions != NIL && ii->ii_ExpressionsState == NIL)
					ii->ii_ExpressionsState = ExecPrepareExprList(ii->ii_Expressions, c->estate);
				lc = list_head(ii->ii_ExpressionsState);
				for (int i = 0; i < ii->ii_NumIndexAttrs; i++) {
					int			kc = ii->ii_IndexAttrNumbers[i];
					if (kc == 0) {
						ExprState  *es = (ExprState *) lfirst(lc);
						lc = lnext(ii->ii_ExpressionsState, lc);
						c->values[i] = c->want_att[i] ? ExecEvalExpr(es, ec, &c->isnull[i]) : (c->isnull[i] = true, (Datum) 0);
					}
					else
						c->values[i] = c->want_att[i] ? slot_getattr(c->slot, kc, &c->isnull[i]) : (c->isnull[i] = true, (Datum) 0);
				}
			}
		}
		else
			s == 4	 ? ResetExprContext(GetPerTupleExprContext(BL_M(BlHrefCur, r->relation)->estate))
			: s == 5 ? (void) (r->result_code ? sift_f2_maint_wake : sift_f2_maint_request)(
						   rel, SIFT_MK_SLAB_FLUSH, r->value, BL_C(uint8, r->rows))
			: s == 6 ? sift_blk_cover(rel, BL_C(BlockNumber, r->rows), r->result_code)
			: s == 8 ? sift_fsm_release_unpublished_blocks(rel, BL_C(BlockNumber, r->rows), BL_M(int, r->page))
			: s == 9 ? ((void) sift_fsm_track_alloc(rel),
						(void) (r->count =
									sift_lease_page_take(&rel->rd_locator, BL_M(BlockNumber, r->rows), r->result_code)))
					 : (void) (r->count =
								   sift_blk_covered(rel, BL_C(BlockNumber, r->rows), r->result_code) &&
								   sift_lease_take_try(SIFT_LEASE_GEN, &rel->rd_locator, r->result_code, &r->value));
	}
	else if (k == 1) {
		if (s == 0) {
			FullTransactionId h = sift_horizon(rel);
			FullTransactionIdRetreat(&h);
			(void) sift_wal_snapshot_conflict(rel, InvalidBlockNumber, h);
		}
		else if (s == 2) {
			Buffer		b = r->result_code == 0 ? sift_blk_new(rel, r->oid) : sift_blk_read(rel, r->oid, r->result_code == 1 ? SIFT_BUF_LOCK_SHARE : SIFT_BUF_LOCK_EXCLUSIVE);
			if (r->count != 0)
				sift_page_expect(rel, BufferGetPage(b), r->oid, (SiftPageType) r->part_id, 0, r->block);
			r->detail = (int) b;
			r->rows = BufferGetPage(b);
		}
		else if (s == 3)
			r->result_code == 0	  ? (void) (*BL_M(SiftXlog, r->rows) = sift_xlog_start(rel))
			: r->result_code == 1 ? (void) (r->page = sift_xlog_register(BL_M(SiftXlog, r->rows), (Buffer) r->count,
																	 r->detail ? GENERIC_XLOG_FULL_IMAGE : 0))
			: r->result_code == 2 ? sift_xlog_done(BL_M(SiftXlog, r->rows))
			: r->result_code == 3 ? sift_xlog_finish(BL_M(SiftXlog, r->rows))
			: r->result_code == 4 ? sift_xlog_release(BL_M(SiftXlog, r->rows))
							  : sift_xlog_abort(BL_M(SiftXlog, r->rows));
		else
			s == 4	  ? sift_pacer_note_rel_write(RelationGetRelid(rel), r->value)
			: s == 9  ? (void) (r->oid = sift_pend_del_wait_reason(rel, false))
			: s == 10 ? sift_pend_del_request_ready(rel, r->value, BL_C(uint8, r->rows))
					  : sift_pend_del_request_ready_at(rel, BL_C(SiftPartitionEntry, r->rows),
													   BL_C(SiftPartTailView, r->page), r->count != 0);
	}
	else if (k == 2) {
		if (s == 4 || s == 5) {
			sift_xact_touch();
			if (s == 4 && !bl_stage_cbs_reg)
				(sift_xact_callback(bl_stage_xact_fn, NULL), sift_subxact_callback(bl_stage_subxact_fn, NULL), (void) (bl_stage_cbs_reg = true));
			else if (s == 5 && !bl_layout_cbs_reg)
				(sift_xact_callback(bl_layout_xact_fn, NULL), sift_subxact_callback(bl_layout_subxact_fn, NULL), (void) (bl_layout_cbs_reg = true));
			r->rows = (void *) &sift_route_stats;
		}
		else
			s == 0	 ? CheckForSerializableConflictIn(rel, NULL, r->oid)
			: s == 1 ? (void) (r->rows = relation_open(r->oid, RowExclusiveLock))
			: s == 2 ? PushActiveSnapshot(GetTransactionSnapshot())
			: s == 3 ? (void) (r->rows = try_relation_open(r->oid, RowExclusiveLock))
			: s == 6 ? (void) (r->oid = RelidByRelfilenumber(r->block, r->part_id))
			: s == 7 ? relation_close(rel, RowExclusiveLock)
					 : (void) (r->oid = GetTopTransactionId());
	}
	else if (k == 3) {
		if (s == 1) {
			const SiftF2Store *st = BL_C(SiftF2Store, r->page);
			const SiftF2HostOps *h = st->host;
			r->result_code == 0 ? (h->spill_wide_blobs ? h->spill_wide_blobs(rel, BL_M(SiftRowBuf, r->rows)) : (void) 0)
			: r->result_code == 1 ? (h->reset_shred_keys ? h->reset_shred_keys(rel, st) : (void) 0)
			: r->result_code == 2 ? (h->on_stage_written ? h->on_stage_written(rel) : (void) 0)
							  : (void) (r->count = h->host_kind);
		}
		else if (s == 2) {
			sift_phase_visit(sift_resource_id(col_derived_demand, flushed_rows_visits, count));
			for (int i = 0; i < r->count; i++)
				sift_derived_queue_change(rel, r->result_code ? SIFT_BASE_COMPRESSED : SIFT_BASE_L0_ROWS, BL_C(uint32, r->rows)[i], BL_C(int, r->page)[i], false);
		}
		else
			s == 0	 ? sift_manifest_route_reset(&BL_M(SiftTxnStage, r->relation)->routing)
			: s == 3 ? sift_f2_maint_note_flushes(rel, BL_C(SiftPartitionEntry, r->rows), r->result_code)
			: s == 4
				? (void) (*BL_M(SiftPartSpec, r->page) =
							  sift_part_spec_clone_options(BL_C(SiftPartSpec, r->rows), (MemoryContext) r->relation))
			: s == 6	 ? (void) (sift_route_stats.deletes += r->value)
			: r->result_code ? LockPage(rel, SIFT_F2_SPLIT_LOCK_BLKNO, ShareLock)
						 : UnlockPage(rel, SIFT_F2_SPLIT_LOCK_BLKNO, ShareLock);
	}
}


BL_OP_WRAP(sift_pg_f2_bl_op4, StageRows, bl_op_l0_stage(4, r))
BL_OP_WRAP(sift_pg_f2_bl_op5, StageRows, bl_op_l0_stage(5, r))
