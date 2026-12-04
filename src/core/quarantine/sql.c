/*
 * core/quarantine/sql.c - the SQL functions over the registry of core/quarantine/quarantine.c: the rows of sift.quarantine, the metapage flag of an index and the names of the indexes out of service.
 */
#include "postgres.h"

#include "access/htup_details.h"
#include "access/relation.h"
#include "access/xact.h"
#include "catalog/pg_class.h"
#include "funcapi.h"
#include "miscadmin.h"
#include "storage/lmgr.h"
#include "utils/rel.h"
#include "utils/syscache.h"
#include "utils/tuplestore.h"

#include "core/inspect.h"
#include "core/meta_peek.h"
#include "core/quarantine/quarantine.h"
#include "core/quarantine/int.h"
#include "core/sift.h"
#include "core/sql/sql.h"

PG_FUNCTION_INFO_V1(sift_quarantine_rows);
PG_FUNCTION_INFO_V1(sift_meta_quarantined);

/* Whether the index of the entry still has the file the entry names: a REINDEX gives it another, a DROP takes it */
static bool
file_current(const QuarEntry *e)
{
	HeapTuple	tup = SearchSysCache1(RELOID, ObjectIdGetDatum(e->indexoid));
	bool		current = false;

	if (HeapTupleIsValid(tup))
	{
		Form_pg_class c = (Form_pg_class) GETSTRUCT(tup);

		current = c->relfilenode == e->file.rel && (OidIsValid(c->reltablespace) ? c->reltablespace : MyDatabaseTableSpace) == e->file.spc;
		ReleaseSysCache(tup);
	}
	return current;
}

/*
 * The entries of copy whose index still has their file, first, and how many; those of the files gone leave the registry. A transaction with an id may have dropped or rebuilt the index
 * itself and not committed: the catalog it reads is not the one every other backend reads, so it reaps nothing (a ROLLBACK would leave the damaged index out of the registry)
 */
static int
reap_gone(QuarShm *q, QuarEntry *copy, int n)
{
	QuarEntry  *gone = palloc(sizeof(QuarEntry) * Max(n, 1));
	int			live = 0,
				ngone = 0;

	for (int i = 0; i < n; i++)
		if (file_current(&copy[i]))
			copy[live++] = copy[i];
		else
			gone[ngone++] = copy[i];
	if (ngone > 0 && !TransactionIdIsValid(GetTopTransactionIdIfAny()))
		sift_quar_reap(q, gone, ngone);
	pfree(gone);
	return live;
}

/* sift._quarantine(): the files of this database the registry knows that are still their index's, one row each (the view sift.quarantine joins them to their indexes); the others leave it */
Datum
sift_quarantine_rows(PG_FUNCTION_ARGS)
{
	ReturnSetInfo *rsi = (ReturnSetInfo *) fcinfo->resultinfo;
	QuarEntry  *copy = palloc(sizeof(QuarEntry) * QUAR_ENTRIES);
	QuarShm    *q;
	int			n = 0;

	InitMaterializedSRF(fcinfo, 0);
	sift_quar_publish(sift_quar_table());
	if ((q = sift_quar_table()) != NULL)
	{
		LWLockAcquire(&q->lock, LW_SHARED);
		for (int i = 0; i < Min(q->nused, sift_quar_entries()); i++)
			if (q->entry[i].used && q->entry[i].file.db == MyDatabaseId)
				copy[n++] = q->entry[i];
		LWLockRelease(&q->lock);
	}
	else
		for (int i = 0; i < QUAR_LOCAL; i++)
			if (sift_quar_local[i].used && sift_quar_local[i].file.db == MyDatabaseId)
				copy[n++] = sift_quar_local[i];
	n = reap_gone(q, copy, n);
	for (int i = 0; i < n; i++)
	{
		Datum		v[11];
		bool		nulls[11] = {false};

		if (!sift_may_inspect_rel(copy[i].indexoid))
			continue;
		v[0] = ObjectIdGetDatum(copy[i].indexoid);
		v[1] = ObjectIdGetDatum(copy[i].file.rel);
		v[2] = TimestampTzGetDatum(copy[i].detected_at);
		v[3] = BoolGetDatum(copy[i].confirmed);
		v[4] = BoolGetDatum(copy[i].persisted);
		v[5] = CStringGetTextDatum(unpack_sql_state(copy[i].sqlerrcode));
		v[6] = CStringGetTextDatum(copy[i].reason);
		v[7] = Int64GetDatum(copy[i].detections);
		v[8] = Int64GetDatum((int64) copy[i].skipped_writes);
		v[9] = Int64GetDatum((int64) copy[i].skipped_vacuums);
		v[10] = Int64GetDatum((int64) copy[i].refused_scans);
		tuplestore_putvalues(rsi->setResult, rsi->setDesc, v, nulls);
	}
	return (Datum) 0;
}

/* Whether the metapage of the index flags it out of service, whatever the registry says (the rows of sift.quarantine that no backend has met since the server started); false while a REINDEX holds the index, as the inspectors answer NULL then */
Datum
sift_meta_quarantined(PG_FUNCTION_ARGS)
{
	Oid			indexoid = PG_GETARG_OID(0);
	Relation	rel;
	bool		flagged = false;

	if (!sift_may_inspect_rel(indexoid) || !ConditionalLockRelationOid(indexoid, AccessShareLock))
		PG_RETURN_BOOL(false);
	rel = try_relation_open(indexoid, NoLock);
	if (rel != NULL && sift_quar_is_sift_index(rel))
		flagged = (sift_meta_peek_format(rel).flags & SIFT_META_QUARANTINED) != 0;
	if (rel != NULL)
		relation_close(rel, NoLock);
	UnlockRelationOid(indexoid, AccessShareLock);
	PG_RETURN_BOOL(flagged);
}


#ifdef SIFT_TESTING
PG_FUNCTION_INFO_V1(sift_test_quarantine_active);

/* sift._test_quarantine_active(): the entries in force for the indexes of this database, and whether the count of the registry is the number of all those in force */
Datum
sift_test_quarantine_active(PG_FUNCTION_ARGS)
{
	QuarShm    *q = sift_quar_table();
	TupleDesc	desc;
	Datum		v[2];
	bool		nulls[2] = {false};
	int			here = 0,
				all = 0;

	SIFT_INVARIANT(get_call_result_type(fcinfo, NULL, &desc) == TYPEFUNC_COMPOSITE, "return type must be a row type");
	if (q != NULL)
	{
		LWLockAcquire(&q->lock, LW_SHARED);
		for (int i = 0; i < Min(q->nused, sift_quar_entries()); i++)
			if (q->entry[i].used && q->entry[i].confirmed)
			{
				all++;
				here += q->entry[i].file.db == MyDatabaseId;
			}
		v[1] = BoolGetDatum(pg_atomic_read_u32(&q->active_count) == (uint32) all);
		LWLockRelease(&q->lock);
	}
	else
		v[1] = BoolGetDatum(true);
	v[0] = Int32GetDatum(here);
	PG_RETURN_DATUM(HeapTupleGetDatum(heap_form_tuple(BlessTupleDesc(desc), v, nulls)));
}
#endif
