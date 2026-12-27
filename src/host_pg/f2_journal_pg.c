#pragma GCC diagnostic ignored "-Wmissing-prototypes"
#include "postgres.h"
#include "host_pg/ffi_pg.h"
#include "access/heapam.h"
#include "utils/datum.h"
#include "agg/ffi.h"
#include "col/f2/col_delta/idx.h"
#include "col/f2/ffi.h"
#include "col/f2/derived/ffi.h"
#include "col/f2/journal.h"
#include "col/f2/lookup/deps.h"
#include "col/f2/vacuum/ffi.h"
#include "col/ffi.h"
#include "core/runtime.h"
#include "core/scan_types.h"
#include "core/ffi.h"
#include "core/maint/maint.h"
#include "core/shm/ffi.h"

static inline uint64
sift_journal_attr(AttrNumber att)
{
	return att > 0 && att <= 64 ? UINT64_C(1) << (att - 1) : UINT64_MAX;
}


#define SIFT_KJ_SHM_NAME "sift_kj_summary_1"

static SiftCatMemo track_memo_ring, map_spec_ring;

extern void sift_f2s3_jrnl_xact_cb_rs(int event);
extern void sift_f2s3_jrnl_subxact_cb_rs(int event, SubTransactionId mysubid,
										 SubTransactionId parentsubid);
extern void sift_f2s3_jrnl_shm_init_rs(void *ptr);

static void
jrnl_shm_init_cb(SIFT_DSM_INIT_ARGS)
{
	sift_f2s3_jrnl_shm_init_rs(ptr);
}

static void
jrnl_xact_cb(XactEvent e, void *arg pg_attribute_unused())
{
	sift_f2s3_jrnl_xact_cb_rs((int) e);
}

static void
jrnl_subxact_cb(SubXactEvent e, SubTransactionId my, SubTransactionId par,
				void *arg pg_attribute_unused())
{
	sift_f2s3_jrnl_subxact_cb_rs((int) e, my, par);
}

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

typedef struct JrnlXactInfo
{
	uint32 cur_xid;
	uint32 cur_subid;
	uint32 top_xid;
	uint32 next_xid;
	uint32 latest_xmin;
	bool   in_recovery;
	bool   is_serializable;
	bool   is_par_worker;
} JrnlXactInfo;

typedef struct JrnlSnapInfo
{
	uint32 xmin;
	bool   is_mvcc;
	bool   baseline_in_snap;
} JrnlSnapInfo;

typedef struct JrnlRelMeta
{
	uint32		   relid;
	RelFileLocator locator;
	uint32		   nblocks;
	bool		   quarantined;
	bool		   skip_write;
	bool		   track_on;
	bool		   after_trig_pending;
	uint16		   minor;
} JrnlRelMeta;

typedef struct JrnlColRelCache
{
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

SiftStatus
sift_jrnl_test_make(SiftErrBuf *err)
{
	SiftStatus st = SIFT_STATUS_OK;

	SIFT_HOST_TRY(err, st)
	{
		if (sift_test_dsm_fail != NULL && strcmp(sift_test_dsm_fail, "journal_make") == 0)
			ereport(ERROR,
					(errcode(ERRCODE_DISK_FULL),
					 errmsg("sift test: journal anchor was not published (journal_make)"))); /* check-errors: allow */
	}
	SIFT_HOST_CATCH();
	return st;
}
#endif

SiftStatus
sift_f2s3_jrnl_xid_info_try(bool need_cur, bool need_top, bool need_latest, JrnlXactInfo *out,
							SiftErrBuf *err)
{
	SiftStatus st = SIFT_STATUS_OK;

	SIFT_HOST_TRY(err, st)
	{
		out->cur_xid = need_cur ? GetCurrentTransactionId() : InvalidTransactionId;
		out->cur_subid = GetCurrentSubTransactionId();
		out->top_xid = need_top ? GetTopTransactionId() : GetTopTransactionIdIfAny();
		out->next_xid = ReadNextTransactionId();
		out->latest_xmin = need_latest ? GetLatestSnapshot()->xmin : InvalidTransactionId;
		out->in_recovery = RecoveryInProgress();
		out->is_serializable = IsolationIsSerializable();
		out->is_par_worker = IsParallelWorker();
	}
	SIFT_HOST_CATCH();
	return st;
}

SiftStatus
sift_f2s3_jrnl_xid_status_try(TransactionId xid, bool *aborted_out, bool *committed_out, SiftErrBuf *err)
{
	SiftStatus st = SIFT_STATUS_OK;

	SIFT_HOST_TRY(err, st)
	{
		bool committed = TransactionIdDidCommit(xid);

		if (aborted_out)
			*aborted_out = !TransactionIdIsCurrentTransactionId(xid) &&
						   !TransactionIdIsInProgress(xid) && !committed;
		if (committed_out)
			*committed_out = committed;
	}
	SIFT_HOST_CATCH();
	return st;
}

SiftStatus
sift_f2s3_jrnl_snap_info_try(Snapshot snap, TransactionId baseline_xid, JrnlSnapInfo *out,
							 SiftErrBuf *err)
{
	SiftStatus st = SIFT_STATUS_OK;

	SIFT_HOST_TRY(err, st)
	{
		out->xmin = snap->xmin;
		out->is_mvcc = snap->snapshot_type == SNAPSHOT_MVCC;
		out->baseline_in_snap =
			TransactionIdIsNormal(baseline_xid) &&
			(TransactionIdIsCurrentTransactionId(baseline_xid) || XidInMVCCSnapshot(baseline_xid, snap));
	}
	SIFT_HOST_CATCH();
	return st;
}

SiftStatus
sift_f2s3_jrnl_rel_meta_try(Relation heap, Relation index, bool need_minor, JrnlRelMeta *out,
							SiftErrBuf *err)
{
	SiftStatus st = SIFT_STATUS_OK;

	SIFT_HOST_TRY(err, st)
	{
		*out = (JrnlRelMeta){0};
		if (index)
		{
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
	}
	SIFT_HOST_CATCH();
	return st;
}

SiftStatus
sift_f2s3_jrnl_col_rel_get_try(Relation index, bool built_only, bool *has_out, JrnlColRelCache *out,
							   SiftErrBuf *err)
{
	SiftStatus st = SIFT_STATUS_OK;

	SIFT_HOST_TRY(err, st)
	{
		const SiftColRel *r = built_only ? sift_col_rel_built(index) : sift_col_rel(index);

		*has_out = r != NULL;
		*out = (JrnlColRelCache){0};
		if (r)
		{
			out->known = r->journal_known;
			out->lineage = r->journal_lineage;
			out->key_att = r->journal_key_att;
			out->hint_lineage = r->journal_hint_lineage;
			out->full_mask = r->journal_full_mask;
		}
	}
	SIFT_HOST_CATCH();
	return st;
}

SiftStatus
sift_jrnl_cache_key(Relation index, uint64 lineage, AttrNumber att, SiftErrBuf *err)
{
	SiftStatus st = SIFT_STATUS_OK;

	SIFT_HOST_TRY(err, st)
	{
		sift_col_rel(index)->journal_lineage = lineage;
		sift_col_rel(index)->journal_key_att = att;
		sift_col_rel(index)->journal_known = true;
	}
	SIFT_HOST_CATCH();
	return st;
}

SiftStatus
sift_jrnl_forget_key(Relation index, SiftErrBuf *err)
{
	SiftStatus st = SIFT_STATUS_OK;

	SIFT_HOST_TRY(err, st)
	{
		sift_col_rel(index)->journal_known = false;
	}
	SIFT_HOST_CATCH();
	return st;
}

SiftStatus
sift_jrnl_reset_hint(Relation index, uint64 lineage, SiftErrBuf *err)
{
	SiftStatus st = SIFT_STATUS_OK;

	SIFT_HOST_TRY(err, st)
	{
		sift_col_rel(index)->journal_hint_lineage = lineage;
		sift_col_rel(index)->journal_full_mask = 0;
	}
	SIFT_HOST_CATCH();
	return st;
}

SiftStatus
sift_jrnl_set_full_mask(Relation index, uint16 mask, SiftErrBuf *err)
{
	SiftStatus st = SIFT_STATUS_OK;

	SIFT_HOST_TRY(err, st)
	{
		sift_col_rel(index)->journal_full_mask = mask;
	}
	SIFT_HOST_CATCH();
	return st;
}

SiftStatus
sift_f2s3_jrnl_xact_hook_try(SiftErrBuf *err)
{
	SiftStatus st = SIFT_STATUS_OK;

	SIFT_HOST_TRY(err, st)
	{
		static bool hooked = false;

		sift_xact_touch();
		if (!hooked)
		{
			hooked = true;
			sift_xact_callback(jrnl_xact_cb, NULL);
			sift_subxact_callback(jrnl_subxact_cb, NULL);
		}
	}
	SIFT_HOST_CATCH();
	return st;
}

SiftStatus
sift_jrnl_index_open(Oid oid, Relation *out, SiftErrBuf *err)
{
	SiftStatus st = SIFT_STATUS_OK;

	SIFT_HOST_TRY(err, st)
	{
		*out = try_index_open(oid, RowExclusiveLock);
	}
	SIFT_HOST_CATCH();
	return st;
}

SiftStatus
sift_jrnl_index_close(Relation index, bool queue_derived, SiftErrBuf *err)
{
	SiftStatus st = SIFT_STATUS_OK;

	SIFT_HOST_TRY(err, st)
	{
		if (queue_derived)
			sift_derived_queue_change(index, SIFT_BASE_L0_ROWS, GetCurrentSubTransactionId(), 0, true);
		index_close(index, NoLock);
	}
	SIFT_HOST_CATCH();
	return st;
}

SiftStatus
sift_jrnl_lock(Relation index, bool *got, SiftErrBuf *err)
{
	SiftStatus st = SIFT_STATUS_OK;

	SIFT_HOST_TRY(err, st)
	{
		*got = ConditionalLockRelation(index, ShareLock);
	}
	SIFT_HOST_CATCH();
	return st;
}

void
sift_jrnl_unlock(Relation index)
{
	UnlockRelation(index, ShareLock);
}

SiftStatus
sift_jrnl_memo_begin(bool map_specs, uint64 *gen, SiftErrBuf *err)
{
	SiftStatus st = SIFT_STATUS_OK;

	SIFT_HOST_TRY(err, st)
	{
		*gen = sift_catmemo_begin(map_specs ? &map_spec_ring : &track_memo_ring);
	}
	SIFT_HOST_CATCH();
	return st;
}

bool
sift_jrnl_memo_valid(bool map_specs, uint64 gen)
{
	return sift_catmemo_valid(map_specs ? &map_spec_ring : &track_memo_ring, gen);
}

SiftStatus
sift_f2s3_jrnl_hear_check_try(Relation heap, Relation index, bool *deaf_out, bool *ok, uint32 *witness,
							  bool *swap_ok_out, SiftErrBuf *err)
{
	SiftStatus st = SIFT_STATUS_OK;

	SIFT_HOST_TRY(err, st)
	{
		if (deaf_out)
			*deaf_out = sift_col_track_deaf(heap) != NULL;
		if (ok && witness)
		{
			Hear heard[2];

			sift_col_hear_read(RelationGetRelid(heap), index, sift_col_hear_find(index, true), heard);
			for (int i = 0; i < 2; i++)
			{
				ok[i] = heard[i].ok;
				witness[i] = heard[i].witness;
			}
		}
		if (swap_ok_out)
			*swap_ok_out = sift_f2_track_swap_witness(heap, index, witness);
	}
	SIFT_HOST_CATCH();
	return st;
}

SiftStatus
sift_f2s3_jrnl_send_inval_try(Relation index, bool shared, SiftErrBuf *err)
{
	SiftStatus st = SIFT_STATUS_OK;

	SIFT_HOST_TRY(err, st)
	{
		if (shared)
		{
			SharedInvalidationMessage msg = {
				.rc = {SHAREDINVALRELCACHE_ID, MyDatabaseId, RelationGetRelid(index)}};

			SendSharedInvalidMessages(&msg, 1);
		}
		else
			CacheInvalidateRelcache(index);
	}
	SIFT_HOST_CATCH();
	return st;
}

SiftStatus
sift_f2s3_jrnl_changed_attrs_try(Relation heap, HeapTuple old, HeapTuple repl, uint64 *out,
								 SiftErrBuf *err)
{
	SiftStatus st = SIFT_STATUS_OK;

	SIFT_HOST_TRY(err, st)
	{
		TupleDesc desc = RelationGetDescr(heap);

		*out = 0;
		for (int i = 0; i < desc->natts; i++)
		{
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
	}
	SIFT_HOST_CATCH();
	return st;
}

SiftStatus
sift_f2s3_jrnl_strong_rand_u64_try(uint64 *out, SiftErrBuf *err)
{
	SiftStatus st = SIFT_STATUS_OK;

	SIFT_HOST_TRY(err, st)
	{
		do
		{
			SIFT_INVARIANT(pg_strong_random(out, sizeof(*out)), "sift: could not generate a journal id");
		} while (*out == 0);
	}
	SIFT_HOST_CATCH();
	return st;
}

void
sift_jrnl_attname(Relation rel, AttrNumber att, char *buf, Size cap)
{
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

static int
jrnl_key_status(Relation heap, AttrNumber att, bool require_notnull)
{
	TupleDesc desc = RelationGetDescr(heap);

	if (att <= 0 || att > desc->natts || TupleDescAttr(desc, att - 1)->attisdropped)
		return SIFT_JID_NONE;
	if (!sift_conn_integer_type(TupleDescAttr(desc, att - 1)->atttypid))
		return SIFT_JID_NOT_INTEGER;
	if (require_notnull && !sift_col_row_key_notnull(heap, att))
		return SIFT_JID_NONE;
	return SIFT_JID_OK;
}

SiftStatus
sift_jrnl_eligible(Relation heap, AttrNumber att, bool require_notnull, Oid *oid, int *status,
				   SiftErrBuf *err)
{
	SiftStatus st = SIFT_STATUS_OK;

	SIFT_HOST_TRY(err, st)
	{
		*status = jrnl_key_status(heap, att, require_notnull);
		*oid = InvalidOid;
		if (*status == SIFT_JID_OK)
		{
			*oid = sift_col_row_key_unique(heap, att);
			if (!OidIsValid(*oid))
				*status = SIFT_JID_NONE;
		}
	}
	SIFT_HOST_CATCH();
	return st;
}

SiftStatus
sift_jrnl_primary(Relation heap, Oid *oid, AttrNumber *att, SiftErrBuf *err)
{
	SiftStatus st = SIFT_STATUS_OK;

	SIFT_HOST_TRY(err, st)
	{
		*oid = sift_col_primary_key(heap, att);
	}
	SIFT_HOST_CATCH();
	return st;
}

SiftStatus
sift_jrnl_lock_key(Oid oid, SiftErrBuf *err)
{
	SiftStatus st = SIFT_STATUS_OK;

	SIFT_HOST_TRY(err, st)
	{
		LockRelationOid(oid, AccessShareLock);
	}
	SIFT_HOST_CATCH();
	return st;
}

bool
sift_jrnl_shm(Size bytes, void **out)
{
	if (sift_shm_is_exiting())
		return false;
	*out = sift_dsm_try(SIFT_KJ_SHM_NAME, bytes, jrnl_shm_init_cb);
	return true;
}

SiftStatus
sift_jrnl_edges(Oid objid, bool dependents, Oid consumer_heap, SiftDependEdge **out,
				Size *count, SiftErrBuf *err)
{
	SiftStatus st = SIFT_STATUS_OK;

	SIFT_HOST_TRY(err, st)
	{
		SiftDependScan scan;
		SiftDependEdge e, *arr = NULL;
		int			   n = 0, cap = 0;
		sift_depend_scan_begin(&scan, RelationRelationId, objid, dependents);
		while (sift_depend_scan_next(&scan, &e))
		{
			if (OidIsValid(consumer_heap) && !sift_conn_is_consumer_edge(&e, consumer_heap))
				continue;
			if (n == cap)
			{
				cap = Max(8, cap * 2);
				arr = arr ? repalloc_array(arr, SiftDependEdge, cap) : palloc_array(SiftDependEdge, cap);
			}
			arr[n++] = e;
		}
		sift_depend_scan_end(&scan);
		*out = arr;
		*count = n;
	}
	SIFT_HOST_CATCH();
	return st;
}

SiftStatus
sift_jrnl_has_consumer(Oid origin, Oid heap, bool *found, SiftErrBuf *err)
{
	SiftStatus st = SIFT_STATUS_OK;

	SIFT_HOST_TRY(err, st)
	{
		SiftDependScan scan;
		SiftDependEdge edge;

		*found = false;
		sift_depend_scan_begin(&scan, RelationRelationId, origin, true);
		while (sift_depend_scan_next(&scan, &edge))
		{
			if (sift_conn_is_consumer_edge(&edge, heap))
			{
				*found = true;
				break;
			}
		}
		sift_depend_scan_end(&scan);
	}
	SIFT_HOST_CATCH();
	return st;
}

SiftStatus
sift_jrnl_index_oids(Relation heap, Oid **out, Size *count, SiftErrBuf *err)
{
	SiftStatus st = SIFT_STATUS_OK;

	SIFT_HOST_TRY(err, st)
	{
		List *oids = RelationGetIndexList(heap);
		int	  n = list_length(oids), i = 0;
		Oid	 *arr = n > 0 ? palloc_array(Oid, n) : NULL;

		foreach_oid(oid, oids)
			arr[i++] = oid;
		list_free(oids);
		*out = arr;
		*count = n;
	}
	SIFT_HOST_CATCH();
	return st;
}

SiftStatus
sift_jrnl_unique_att(Relation heap, Oid index, AttrNumber *att, SiftErrBuf *err)
{
	SiftStatus st = SIFT_STATUS_OK;

	SIFT_HOST_TRY(err, st)
	{
		AttrNumber key = sift_col_unique_key_att(index, NULL);

		*att = jrnl_key_status(heap, key, true) == SIFT_JID_OK ? key : InvalidAttrNumber;
	}
	SIFT_HOST_CATCH();
	return st;
}

SiftStatus
sift_jrnl_consumer_att(Oid index, Oid heap, AttrNumber *att, SiftErrBuf *err)
{
	SiftStatus st = SIFT_STATUS_OK;

	SIFT_HOST_TRY(err, st)
	{
		*att = InvalidAttrNumber;
		if (get_rel_relkind(index) == RELKIND_INDEX && IndexGetRelation(index, true) == heap)
			*att = sift_col_unique_key_att(index, NULL);
	}
	SIFT_HOST_CATCH();
	return st;
}

SiftStatus
sift_jrnl_heap_open(Oid oid, Relation *out, SiftErrBuf *err)
{
	SiftStatus st = SIFT_STATUS_OK;

	SIFT_HOST_TRY(err, st)
	{
		*out = table_open(sift_rel_must_exist(oid), NoLock);
	}
	SIFT_HOST_CATCH();
	return st;
}

void
sift_jrnl_heap_close(Relation heap)
{
	table_close(heap, NoLock);
}

SiftStatus
sift_jrnl_key_att(Oid index, AttrNumber *att, SiftErrBuf *err)
{
	SiftStatus st = SIFT_STATUS_OK;

	SIFT_HOST_TRY(err, st)
	{
		*att = sift_col_unique_key_att(index, NULL);
	}
	SIFT_HOST_CATCH();
	return st;
}

SiftStatus
sift_jrnl_check_dependency(Relation heap, Oid oid, AttrNumber att, SiftErrBuf *err)
{
	SiftStatus st = SIFT_STATUS_OK;

	SIFT_HOST_TRY(err, st)
	{
		if ((sift_col_is_index_oid(oid) || sift_relid_relam(oid) == sift_catalog()->preagg_am ||
			 sift_relid_relam(oid) == sift_catalog()->scope_am) &&
			IndexGetRelation(oid, true) != RelationGetRelid(heap))
			ereport(ERROR, (errcode(ERRCODE_DEPENDENT_OBJECTS_STILL_EXIST),
							errmsg("cannot drop NOT NULL on column \"%s\" used as a journal key",
								   NameStr(TupleDescAttr(RelationGetDescr(heap), att - 1)->attname)),
							errdetail("Index \"%s\" depends on this journal key.", get_rel_name(oid))));
	}
	SIFT_HOST_CATCH();
	return st;
}

SiftStatus
sift_jrnl_lookup_spec(Relation heap, Oid oid, AttrNumber *lk, AttrNumber *k0, AttrNumber *k1,
					  bool *valid, bool *overflow, SiftErrBuf *err)
{
	SiftStatus st = SIFT_STATUS_OK;

	SIFT_HOST_TRY(err, st)
	{
		if (sift_col_is_index_oid(oid) || sift_derived_kind(sift_relid_relam(oid)) == SIFT_AM_PREAGG)
		{
			Relation dep = NULL;

			if (!sift_list_lookup_open_index(oid, false, &dep))
				*overflow = true;
			else if (dep)
			{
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
	}
	SIFT_HOST_CATCH();
	return st;
}

SiftStatus
sift_jrnl_tuple_text(Relation heap, Relation index, HeapTuple tup, const Datum *values,
					 const bool *isnull, AttrNumber att, const char **data, uint32 *len, text **owned,
					 bool *covered, SiftErrBuf *err)
{
	SiftStatus st = SIFT_STATUS_OK;

	SIFT_HOST_TRY(err, st)
	{
		TupleDesc desc = RelationGetDescr(heap);
		bool	  missing = true;
		Datum	  value = 0;

		if (att > 0 && att <= desc->natts && !TupleDescAttr(desc, att - 1)->attisdropped)
		{
			if (tup)
				value = heap_getattr(tup, att, desc, &missing);
			else
			{
				int pos = jrnl_find_indkey(index, att, false);

				if (pos >= 0)
				{
					missing = isnull[pos];
					value = values[pos];
				}
				else if (covered)
					*covered = false;
			}
		}
		if (!missing)
		{
			text *t = DatumGetTextPP(value);

			*data = VARDATA_ANY(t);
			*len = VARSIZE_ANY_EXHDR(t);
			if ((Pointer) t != DatumGetPointer(value))
				*owned = t;
		}
	}
	SIFT_HOST_CATCH();
	return st;
}

SiftStatus
sift_f2s3_jrnl_ended_keys_try(Relation heap, HeapTuple old, HeapTuple repl, AttrNumber att, uint64 attrs,
							  bool *old_null, bool *old_ok, int64 *old_k, bool *new_null, bool *new_ok,
							  int64 *new_k, uint64 *tid_out, SiftErrBuf *err)
{
	SiftStatus st = SIFT_STATUS_OK;

	SIFT_HOST_TRY(err, st)
	{
		TupleDesc desc = RelationGetDescr(heap);
		Oid		  typid = TupleDescAttr(desc, att - 1)->atttypid;
		Datum	  key = heap_getattr(old, att, desc, old_null);

		*tid_out = repl ? sift_f2_tid(&repl->t_self) : 0;
		*old_k = 0;
		*old_ok = !*old_null && sift_col_int_datum(typid, key, old_k);
		*new_null = false;
		*new_ok = false;
		*new_k = 0;
		if (repl && (attrs & sift_journal_attr(att)))
		{
			key = heap_getattr(repl, att, desc, new_null);
			*new_ok = !*new_null && sift_col_int_datum(typid, key, new_k);
		}
	}
	SIFT_HOST_CATCH();
	return st;
}

void
sift_f2s3_jrnl_added_extract(Relation heap, Relation index, const Datum *values, const bool *isnull,
							 ItemPointer heap_tid, AttrNumber key_att, bool *has_key, int64 *key_out,
							 uint64 *tid_out)
{
	int pos = AttributeNumberIsValid(key_att) ? jrnl_find_indkey(index, key_att, true) : -1;

	*tid_out = sift_f2_tid(heap_tid);
	*key_out = 0;
	*has_key = pos >= 0 && !isnull[pos] &&
			   sift_col_int_datum(TupleDescAttr(RelationGetDescr(heap), key_att - 1)->atttypid,
								  values[pos], key_out);
}

SiftStatus
sift_jrnl_fetch(Relation heap, ItemPointer tid, HeapTuple tup, Buffer *buf, bool *found, SiftErrBuf *err)
{
	SiftStatus st = SIFT_STATUS_OK;

	SIFT_HOST_TRY(err, st)
	{
		*tup = (HeapTupleData){.t_self = *tid};
		*buf = InvalidBuffer;
		*found = heap_fetch(heap, SnapshotAny, tup, buf, false);
	}
	SIFT_HOST_CATCH();
	return st;
}

void
sift_jrnl_release(Buffer buf)
{
	ReleaseBuffer(buf);
}
