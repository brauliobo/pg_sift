/*
 * core/quarantine/sql.c - the SQL functions over the registry of core/quarantine/quarantine.c: the rows of sift.quarantine, the metapage flag of an index and the names of the indexes out of service.
 */
#include "postgres.h"

#include "access/genam.h"
#include "access/htup_details.h"
#include "access/relation.h"
#include "access/skey.h"
#include "access/table.h"
#include "access/xact.h"
#include "catalog/pg_class.h"
#include "catalog/pg_database.h"
#include "funcapi.h"
#include "miscadmin.h"
#include "storage/lmgr.h"
#include "utils/fmgroids.h"
#include "utils/rel.h"
#include "utils/relfilenumbermap.h"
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

static bool
spill_live(const QuarKey *k)
{
	Oid			spc = k->spc == MyDatabaseTableSpace ? InvalidOid : k->spc;
	Relation	pg_class;
	ScanKeyData skey[2];
	SysScanDesc scan;
	bool		live;

	if (k->db != MyDatabaseId)
		return SearchSysCacheExists1(DATABASEOID, ObjectIdGetDatum(k->db));
	if (OidIsValid(RelidByRelfilenumber(spc, k->rel)))
		return true;
	/* RelidByRelfilenumber ignores RELPERSISTENCE_TEMP: check pg_class by (reltablespace, relfilenode) */
	pg_class = table_open(RelationRelationId, AccessShareLock);
	ScanKeyInit(&skey[0], Anum_pg_class_reltablespace, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum(spc));
	ScanKeyInit(&skey[1], Anum_pg_class_relfilenode, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum(k->rel));
	scan = systable_beginscan(pg_class, ClassTblspcRelfilenodeIndexId, true, NULL, 2, skey);
	live = HeapTupleIsValid(systable_getnext(scan));
	systable_endscan(scan);
	table_close(pg_class, AccessShareLock);
	return live;
}

/*
 * The entries of copy whose index still has their file, first, and how many; those of the files gone leave the registry. A transaction with an id may have dropped or rebuilt the index
 * itself and not committed: the catalog it reads is not the one every other backend reads, so it reaps nothing (a ROLLBACK would leave the damaged index out of the registry)
 */
static int
reap_gone(QuarShm *q, QuarEntry *copy, int n, int nforeign, const QuarEntry *foreign, int nspill, const QuarKey *spill, bool *reaped)
{
	QuarEntry  *gone = palloc(sizeof(QuarEntry) * Max(n + nforeign + nspill, 1));
	int			live = 0,
				ngone = 0;

	for (int i = 0; i < n; i++)
		if (file_current(&copy[i]))
			copy[live++] = copy[i];
		else
			gone[ngone++] = copy[i];
	for (int i = 0; i < nforeign; i++)
		if (!SearchSysCacheExists1(DATABASEOID, ObjectIdGetDatum(foreign[i].file.db)))
			gone[ngone++] = foreign[i];
	for (int i = 0; i < nspill; i++)
		if (!spill_live(&spill[i]))
			gone[ngone++] = (QuarEntry) {.file = spill[i],.indexoid = InvalidOid};
	if (ngone > 0 && !TransactionIdIsValid(GetTopTransactionIdIfAny()))
	{
		sift_quar_reap(q, gone, ngone);
		if (reaped != NULL)
			*reaped = true;
	}
	pfree(gone);
	return live;
}

static int
collect_rows(QuarShm *q, QuarEntry *copy, QuarEntry *foreign, int *nforeign, QuarKey *spill, int *nspill)
{
	int n = 0;

	*nforeign = 0;
	if (nspill != NULL)
		*nspill = 0;
	if (q != NULL)
	{
		LWLockAcquire(&q->lock, LW_SHARED);
		for (int i = 0; i < Min(q->nused, sift_quar_entries()); i++)
		{
			if (!q->entry[i].used)
				continue;
			if (q->entry[i].file.db == MyDatabaseId)
				copy[n++] = q->entry[i];
			else if (foreign != NULL)
				foreign[(*nforeign)++] = q->entry[i];
		}
		if (spill != NULL && nspill != NULL)
		{
			uint32		ns = Min(pg_atomic_read_u32(&q->nspill), QUAR_SPILL);

			for (uint32 i = 0; i < ns; i++)
				spill[(*nspill)++] = q->spill[i];
		}
		LWLockRelease(&q->lock);
	}
	else
		for (int i = 0; i < QUAR_LOCAL; i++)
			if (sift_quar_local[i].used && sift_quar_local[i].file.db == MyDatabaseId)
				copy[n++] = sift_quar_local[i];
	return n;
}

/* sift._quarantine(): the files of this database the registry knows that are still their index's, one row each (the view sift.quarantine joins them to their indexes); the others leave it */
Datum
sift_quarantine_rows(PG_FUNCTION_ARGS)
{
	ReturnSetInfo *rsi = (ReturnSetInfo *) fcinfo->resultinfo;
	QuarEntry  *copy = palloc(sizeof(QuarEntry) * QUAR_ENTRIES);
	QuarEntry  *foreign = palloc(sizeof(QuarEntry) * QUAR_ENTRIES);
	QuarKey		spill[QUAR_SPILL];
	QuarShm    *q;
	int			n,
				nforeign,
				nspill,
				live;
	bool		reaped = false;

	InitMaterializedSRF(fcinfo, 0);
	sift_quar_publish(sift_quar_table());
	q = sift_quar_table();
	n = collect_rows(q, copy, foreign, &nforeign, spill, &nspill);
	live = reap_gone(q, copy, n, nforeign, foreign, nspill, spill, &reaped);
	if (q != NULL && reaped && !TransactionIdIsValid(GetTopTransactionIdIfAny()) &&
		pg_atomic_read_u32(&q->overflowed) > 0)
	{
		sift_quar_publish(q);
		n = collect_rows(q, copy, foreign, &nforeign, spill, &nspill);
		live = reap_gone(q, copy, n, nforeign, foreign, nspill, spill, NULL);
	}
	pfree(foreign);
	n = live;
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
	bool		busy,
				flagged = false;

	if (!sift_may_inspect_rel(indexoid) || (rel = sift_try_open_listed(indexoid, AccessShareLock, &busy)) == NULL)
		PG_RETURN_BOOL(false);
	if (sift_quar_is_sift_index(rel))
		flagged = (sift_meta_peek_format(rel).flags & SIFT_META_QUARANTINED) != 0;
	relation_close(rel, AccessShareLock);
	PG_RETURN_BOOL(flagged);
}


void
sift_quar_spill_add(QuarShm *q, const QuarKey *key)
{
	uint32		n = Min(pg_atomic_read_u32(&q->nspill), QUAR_SPILL);

	for (uint32 i = 0; i < n; i++)
		if (q->spill[i].rel == key->rel && q->spill[i].db == key->db && q->spill[i].spc == key->spc)
			return;
	if (n < QUAR_SPILL)
	{
		q->spill[n] = *key;
		pg_write_barrier();
		pg_atomic_write_u32(&q->nspill, n + 1);
		pg_write_barrier();
		pg_atomic_fetch_add_u64(&q->gen, 1);
	}
}

bool
sift_quar_spill_del(QuarShm *q, const QuarKey *key)
{
	uint32		n = Min(pg_atomic_read_u32(&q->nspill), QUAR_SPILL);

	for (uint32 i = 0; i < n; i++)
		if (q->spill[i].rel == key->rel && q->spill[i].db == key->db && q->spill[i].spc == key->spc)
		{
			q->spill[i] = q->spill[--n];
			pg_write_barrier();
			pg_atomic_write_u32(&q->nspill, n);
			pg_write_barrier();
			pg_atomic_fetch_add_u64(&q->gen, 1);
			return true;
		}
	return false;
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
