/*
 * col/f2/kll/sql.c - sift.approx_percentile(rel, col, p, where_sql) and sift.approx_quantiles(rel, col, ps, where_sql): the quantile of a column from the SEC_KLL sketches of the parts of its
 * sift_col index (one sketch added per part, no row read), or exact (percentile_disc over the table) when the answer cannot be a sketch's: a filter, a row security policy, a part
 * without the sketch, or more than 1% of the rows dead, pending or not yet in a part. Both answer the least value whose share of the rows is at least p, so the two ways agree on the
 * meaning of the number.
 */
#include "postgres.h"

#include "access/genam.h"
#include "access/htup_details.h"
#include "access/relation.h"
#include "access/table.h"
#include "access/xact.h"
#include "catalog/index.h"
#include "catalog/pg_index.h"
#include "catalog/pg_class.h"
#include "catalog/pg_type_d.h"
#include "col/am.h"
#include "col/f2/agg/colstat.h"
#include "col/f2/f2.h"
#include "col/f2/col_delta/idx.h"
#include "core/f2/gate.h"
#include "core/f2/manifest/walk.h"
#include "core/xid_cache.h"
#include "col/f2/kll/kll.h"
#include "col/f2/preagg/am.h"
#include "col/f2/preagg/quantile.h"
#include "col/f2/l0/slab.h"
#include "col/f2/l0/stage.h"
#include "col/f2/part/vis.h"
#include "core/f2/col_delta_anchor.h"
#include "col/f2/del/pend.h"
#include "col/pg.h"
#include "core/catname.h"
#include "core/quarantine/quarantine.h"
#include "executor/spi.h"
#include "fmgr.h"
#include "miscadmin.h"
#include "nodes/pg_list.h"
#include "utils/acl.h"
#include "utils/array.h"
#include "utils/builtins.h"
#include "utils/lsyscache.h"
#include "utils/memutils.h"
#include "utils/rel.h"
#include "utils/rls.h"
#include "utils/snapmgr.h"
#include "core/memtrack.h"

PG_FUNCTION_INFO_V1(sift_approx_percentile);
PG_FUNCTION_INFO_V1(sift_approx_quantiles);

typedef struct KllTarget
{
	Oid			heap;
	Oid			index;			/* the sift_col index of format major 2 that has the column, or InvalidOid */
	char	   *colname;
	AttrNumber	heap_att;
	int			leaf;			/* the leaf of the column in the index */
	Oid			type;
} KllTarget;

/* The leaf of the index column that is the attribute of the table itself (an expression column is never it, whatever its name) */
static int
index_column(Relation index, AttrNumber heap_att)
{
	for (int i = 0; i < index->rd_index->indnatts; i++)
		if (index->rd_index->indkey.values[i] == heap_att)
			return sift_col_rel(index)->nleaves[i + 1] == 1 ? sift_col_rel(index)->first[i + 1] : -1;
	return -1;
}

/* The index holds every row a snapshot of this transaction sees, as the planner takes an index to (get_relation_info), with no predicate, and is in service */
static bool
index_whole(Relation idx)
{
	Form_pg_index ix = idx->rd_index;

	return ix->indisvalid && ix->indisready && ix->indislive && heap_attisnull(idx->rd_indextuple, Anum_pg_index_indpred, NULL) &&
		(!ix->indcheckxmin || TransactionIdPrecedes(HeapTupleHeaderGetXmin(idx->rd_indextuple->t_data), TransactionXmin)) && !sift_index_quarantined(idx);
}

static bool
f2_index_with_column(Oid indexoid, KllTarget *t)
{
	Relation	idx;
	bool		ok;

	if (!sift_col_is_index_oid(indexoid))
		return false;
	idx = index_open(indexoid, AccessShareLock);
	t->leaf = index_column(idx, t->heap_att);
	ok = index_whole(idx) && sift_col_format_major(idx) == SIFT_FORMAT2_MAJOR && t->leaf >= 0;
	if (ok)
		t->index = indexoid;
	index_close(idx, AccessShareLock);
	return ok;
}

/* The table, the column and the right to read it come from the catalogs before any lock: a user who may not read the table waits for no lock of it */
static KllTarget
resolve_target(Oid relid, const char *col)
{
	KllTarget	t = {.index = InvalidOid,.colname = pstrdup(col)};
	char		kind = get_rel_relkind(sift_rel_must_exist(relid));
	Relation	rel;

	if (kind != RELKIND_INDEX && kind != RELKIND_RELATION && kind != RELKIND_MATVIEW)
		ereport(ERROR, (errcode(ERRCODE_WRONG_OBJECT_TYPE), errmsg("\"%s\" is not a table or an index", get_rel_name(relid))));
	t.heap = kind == RELKIND_INDEX ? IndexGetRelation(relid, false) : relid;
	t.heap_att = get_attnum(t.heap, col);
	if (pg_class_aclcheck(t.heap, GetUserId(), ACL_SELECT) != ACLCHECK_OK &&
		(t.heap_att == InvalidAttrNumber || pg_attribute_aclcheck(t.heap, t.heap_att, GetUserId(), ACL_SELECT) != ACLCHECK_OK))
		aclcheck_error(ACLCHECK_NO_PRIV, get_relkind_objtype(get_rel_relkind(t.heap)), get_rel_name(t.heap));
	if (t.heap_att == InvalidAttrNumber)
		ereport(ERROR, (errcode(ERRCODE_UNDEFINED_COLUMN), errmsg("column \"%s\" does not exist", col)));
	t.type = get_atttype(t.heap, t.heap_att);
	if (!sift_f2_kll_type_ok(t.type))
		ereport(ERROR, (errcode(ERRCODE_DATATYPE_MISMATCH), errmsg("column \"%s\" has a type of no quantile sketch", col),
						errhint("Quantiles are of int2, int4, int8, float4, float8, numeric, date, timestamp and timestamptz columns.")));
	rel = relation_open(relid, AccessShareLock);
	if (kind == RELKIND_INDEX)
	{
		if (sift_derived_kind(rel->rd_rel->relam) == SIFT_AM_PREAGG)
			t.index = relid;
		else
			f2_index_with_column(relid, &t);
	}
	else
		foreach_oid(indexoid, RelationGetIndexList(rel))
		{
			if (f2_index_with_column(indexoid, &t))
				break;
		}
	relation_close(rel, AccessShareLock);
	return t;
}

/* ---------- the exact answer ---------- */

static const char *
value_expr(Oid type, const char *col, const char **finite_only)
{
	*finite_only = "";
	switch (type)
	{
		case DATEOID:
			*finite_only = psprintf(" AND pg_catalog.isfinite(%s)", col);
			return psprintf("(%s - DATE '2000-01-01')::float8", col);
		case TIMESTAMPOID:
			*finite_only = psprintf(" AND pg_catalog.isfinite(%s)", col);
			return psprintf("(extract(epoch FROM (%s - TIMESTAMP '2000-01-01')) * 1000000)::float8", col);
		case TIMESTAMPTZOID:
			*finite_only = psprintf(" AND pg_catalog.isfinite(%s)", col);
			return psprintf("(extract(epoch FROM (%s - TIMESTAMPTZ '2000-01-01 00:00:00+00')) * 1000000)::float8", col);
		default:
			return psprintf("(%s)::float8", col);
	}
}

/* percentile_disc of the table for the fractions of ps; false: NULL */
static bool
exact_answer(const KllTarget *t, const char *where, bool scalar, Datum ps, Datum *out)
{
	StringInfoData q;
	const char *col = quote_identifier(t->colname),
			   *finite;
	const char *expr = value_expr(t->type, col, &finite);
	Oid			argtype = scalar ? FLOAT8OID : FLOAT8ARRAYOID;
	bool		isnull;
	Datum		d;

	sift_rel_must_exist(t->heap);
	initStringInfo(&q);
	appendStringInfo(&q, "SELECT pg_catalog.percentile_disc($1) WITHIN GROUP (ORDER BY v) FROM (SELECT %s AS v FROM %s WHERE (%s)%s) s WHERE v < 'Infinity'::float8 AND v > '-Infinity'::float8", expr,
					 quote_qualified_identifier(get_namespace_name(get_rel_namespace(t->heap)), get_rel_name(t->heap)), where, finite);
	SPI_connect();
	if (SPI_execute_with_args(q.data, 1, &argtype, &ps, NULL, true, 1) != SPI_OK_SELECT || SPI_processed != 1)
		elog(ERROR, "sift: the exact quantile query failed");	/* check-errors: allow */
	d = SPI_getbinval(SPI_tuptable->vals[0], SPI_tuptable->tupdesc, 1, &isnull);
	if (!isnull)
		*out = SPI_datumTransfer(d, scalar, scalar ? (int) sizeof(float8) : -1);
	SPI_finish();
	return !isnull;
}

/* ---------- the sketch answer ---------- */

/* The rows of the slab and the pending deletes of a partition; their buffers stay in the partition context until the walk samples it */
static uint64
chain_rows(Relation idx, const SiftPartitionEntry *e, const SiftPartTailView *tv)
{
	uint64		n = 0;

	if (tv->l0_head != InvalidBlockNumber)
	{
		const SiftF2Rel *f = sift_f2_rel(idx);
/* check-memory: allow bounded to one micro-slab: SIFT_L0_SLAB_MAX_PAGES pages */
		SiftRowBuf *rb = sift_rowbuf_new(&f->spec);

		sift_l0_slab_read(idx, e->part_id, tv->l0_head, rb, &f->spec, GetActiveSnapshot(), NULL, NULL);
		n += rb->n;
	}
	if (tv->pd_head != InvalidBlockNumber)
	{
		int			ndel;

		(void) sift_pend_del_read(idx, e->part_id, tv->pd_head, &ndel, NULL, NULL);
		n += ndel;
	}
	return n;
}

/* What the heap says of the parts for the snapshot: its xmin when the index was told of every delete the snapshot sees, and the all-visible blocks of the table */
typedef struct KllSeen
{
	Relation	heap;
	Snapshot	snap;
	FullTransactionId heard_xmin;
	AggVisMap	vis;
} KllSeen;

/*
 * The snapshot sees every row of the part as its sketch counted it, and no column delta changed a value since: every heap block of the part is all-visible, or the index was told of every
 * delete and the rows were written by committed transactions the snapshot sees.
 */
static bool
part_sketch_seen(KllSeen *s, const SiftPartDesc *d)
{
	TransactionId xid = XidFromFullTransactionId(d->max_xid);

	if (!s->vis.guard.remapped && sift_agg_vis_range_all_visible(&s->vis, s->heap, d, d->tid_min, d->tid_max, MaxBlockNumber))
		return true;
	if (!FullTransactionIdIsValid(s->heard_xmin))
		return false;
	if (sift_vis_part_inserts_settled(d, s->heard_xmin))
		return true;
	return FullTransactionIdEquals(d->min_xid, d->max_xid) && !TransactionIdIsCurrentTransactionId(xid) && sift_vis_inserted(xid, FirstCommandId, s->snap);
}

typedef struct KllRead
{
	KllSeen seen;
	SiftXidCache xc;
	SiftKll *out;
	int leaf;
	uint64 rows;
	uint64 dirty;
	SiftMemTracker mem;
	MemoryContext read_cx;
	MemoryContext partition_cx;
	MemoryContext part_cx;
} KllRead;

static void
note_memory(void *arg)
{
	KllRead *k pg_attribute_unused() = arg;

	sift_memtrack_note(&k->mem, MemoryContextMemAllocated(k->mem.root_cx, false) +
					   MemoryContextMemAllocated(k->read_cx, false) +
					   MemoryContextMemAllocated(k->partition_cx, true) +
					   MemoryContextMemAllocated(k->part_cx, true));
}

static bool
column_patched(Relation idx, const SiftPartitionEntry *entry, const SiftPartTailView *tail, uint64 version, const SiftPart *part, KllRead *k)
{
#ifdef SIFT_TESTING
	const SiftColDeltaMapObserver memory = {.before_release = note_memory, .arg = k};
	const SiftColDeltaMapObserver *observer = &memory;
#else
	const SiftColDeltaMapObserver *observer = NULL;
#endif
	const SiftColDeltaPartMap *map = sift_cdi_snapshot_map((SiftDeltaPart) {idx, entry, tail, version, part, &k->xc, observer});

	if (map == NULL)
		return false;
	for (uint32 p = 0; p < map->npatches; p++)
		if (map->patch_pool[p].attnum == k->leaf + 1)
			return true;
	return false;
}

static bool
count_partition_rows(Relation idx, const SiftPartitionEntry *entry, const SiftPartTailView *tail, uint64 version pg_attribute_unused(), void *arg)
{
	KllRead *k = arg;
	MemoryContext old = MemoryContextSwitchTo(k->partition_cx);
	uint64 chain = chain_rows(idx, entry, tail);

	k->rows += entry->total_rows + chain;
	k->dirty += entry->total_dead + chain;
	note_memory(k);
	MemoryContextSwitchTo(old);
	MemoryContextReset(k->partition_cx);
	return false;
}

static bool
merge_part(Relation idx, const SiftPartitionEntry *entry, const SiftPartTailView *tail, uint64 version, const SiftPartDesc *d, KllRead *k)
{
	SiftF2KllSec sec;
	SiftPart *part;

	sift_vis_f2_part(&k->seen.vis.guard, entry, d);
	k->seen.vis.guard.remapped = tail->has_col_delta;
	return !BlockNumberIsValid(d->col_delta_blk) && part_sketch_seen(&k->seen, d) &&
		!column_patched(idx, entry, tail, version, (part = sift_part_open_desc(idx, d, (uint32) entry->part_id)), k) &&
		sift_f2_kll_load(idx, part, &sec) && sift_f2_kll_merge_col(&sec, (uint16) k->leaf, k->out);
}

static bool
merge_partition(Relation idx, const SiftPartitionEntry *entry, const SiftPartTailView *tail, uint64 version, void *arg)
{
	KllRead *k = arg;
	MemoryContext old = MemoryContextSwitchTo(k->partition_cx);
	int np;
	const SiftPartDesc *parts = sift_manifest_read_parts(idx, entry, &np);
	bool too_dirty = false;

	MemoryContextSwitchTo(k->part_cx);
	for (int i = 0; i < np && !too_dirty; i++)
	{
		if (!merge_part(idx, entry, tail, version, &parts[i], k))
			k->dirty += parts[i].nrows;
		too_dirty = !sift_kll_dirty_ok(k->rows, k->dirty, SIFT_F2_KLL_DIRTY_PPM);
		note_memory(k);
		MemoryContextReset(k->part_cx);
	}
	MemoryContextSwitchTo(old);
	MemoryContextReset(k->partition_cx);
	return too_dirty;
}

/*
 * Count dirty rows before opening sketches. Both passes use one directory root so a flush or compaction cannot separate a part list from the tail that goes with it.
 */
static bool
parts_sketch(Relation idx, Relation heap, int leaf, SiftKll *out)
{
	KllRead k = {.seen = {.heap = heap, .snap = GetActiveSnapshot()}, .leaf = leaf, .out = out};
	SiftStructRead read;
	MemoryContext old = CurrentMemoryContext;
	bool volatile ok;

	if (sift_stage_has_pending(idx))
		return false;
	k.seen.heard_xmin = sift_f2_deletes_heard(idx, heap, k.seen.snap) ? sift_vis_snap_xmin(k.seen.snap) : InvalidFullTransactionId;
	sift_mem_init(&k.mem, "kll sketch", old, false, SIFT_BUDGET_WORK_MEM, 1, 1);
	k.read_cx = sift_mem_allocset_create(old, "sift kll read");
	MemoryContextSwitchTo(k.read_cx);
	k.partition_cx = sift_mem_allocset_create(k.read_cx, "sift kll partition");
	k.part_cx = sift_mem_allocset_create(k.read_cx, "sift kll part");
	sift_agg_vis_init(&k.seen.vis, k.read_cx);
	sift_agg_vis_set_sparse(&k.seen.vis, true);
	sift_xid_cache_init(&k.xc, k.seen.snap);
	sift_struct_read_begin(idx, &read);
	PG_TRY();
	{
		SiftManifestWalk walk = sift_manifest_walk_open(&read);

		SIFT_F2_GATE(SIFT_F2_GATE_KLL_VIEW);
		sift_agg_vis_fence(&k.seen.vis, idx, k.seen.snap, walk.version);
		(void) sift_manifest_walk_partitions(&walk, count_partition_rows, &k);
		ok = sift_kll_dirty_ok(k.rows, k.dirty, SIFT_F2_KLL_DIRTY_PPM) &&
			!sift_manifest_walk_partitions(&walk, merge_partition, &k);
		sift_manifest_walk_close(&walk);
	}
	PG_FINALLY();
	{
		sift_struct_read_end(&read);
	}
	PG_END_TRY();
	sift_agg_vis_free(&k.seen.vis);
	MemoryContextSwitchTo(old);
	sift_mem_end(&k.mem);
	MemoryContextDelete(k.read_cx);
	return ok;
}

/*
 * The sketch of the index of the target. The table is locked before its index, as DDL on the table locks them, and the index is opened only if it is still the one of the table
 * resolve_target found: it may have been dropped, or replaced, while no lock was held.
 */
static bool
index_sketch(const KllTarget *t, SiftKll *out)
{
	Relation	heap = table_open(t->heap, AccessShareLock);
	Relation	idx = try_relation_open(t->index, AccessShareLock);
	bool		ok = false;

	if (idx != NULL)
	{
		bool		ours = idx->rd_rel->relkind == RELKIND_INDEX && idx->rd_index != NULL && idx->rd_index->indrelid == t->heap;

		if (ours && sift_derived_kind(idx->rd_rel->relam) == SIFT_AM_PREAGG)
		{
			relation_close(idx, AccessShareLock);
			idx = NULL;
			ok = sift_preagg_index_kll(heap, t->index, t->heap_att, GetActiveSnapshot(), out);
		}
		else if (ours && sift_col_is_index(idx) && sift_col_format_major(idx) == SIFT_FORMAT2_MAJOR && index_whole(idx))
		{
			int			leaf = index_column(idx, t->heap_att);

			ok = leaf >= 0 && parts_sketch(idx, heap, leaf, out);
		}
		if (idx != NULL)
			relation_close(idx, AccessShareLock);
	}
	table_close(heap, NoLock);
	return ok;
}

/*
 * The quantiles from the sketches; false when they cannot answer. A serializable transaction reads the heap: the rows a sketch counts or leaves out carry no writer for
 * CheckForSerializableConflictOut, and a writer whose rows are not in the index yet is in no part.
 */
static bool
sketch_answer(const KllTarget *t, const double *ps, uint32 np, double *out, bool *empty)
{
	SiftKll		sk;
	bool		ok;

	if (!OidIsValid(t->index) || IsolationIsSerializable() || check_enable_rls(t->heap, InvalidOid, true) == RLS_ENABLED)
		return false;
	ok = sift_kll_init(&sk, SIFT_KLL_K_DEFAULT, CurrentMemoryContext);
	SIFT_INVARIANT(ok, "sift: the default sketch parameter k is out of range");
	ok = index_sketch(t, &sk);
	*empty = ok && sk.n == 0;
	ok = ok && (*empty || sift_kll_quantiles(&sk, ps, np, out));
	sift_kll_free(&sk);
	return ok;
}

/* ---------- the functions ---------- */

static void
check_fraction(double p)
{
	if (!(p >= 0.0 && p <= 1.0))
		ereport(ERROR, (errcode(ERRCODE_NUMERIC_VALUE_OUT_OF_RANGE), errmsg("the fraction must be between 0 and 1: %g", p)));
}

static Datum
approx_quantile(FunctionCallInfo fcinfo, bool scalar)
{
	const char *fn = scalar ? "sift.approx_percentile" : "sift.approx_quantiles";
	KllTarget	t;
	double	   *ps,
			   *out;
	uint32		np;
	bool		empty = false;
	char	   *where = NULL;
	Datum		exact = (Datum) 0;

	SIFT_ARG_REQUIRED(0, fn, "rel");
	SIFT_ARG_REQUIRED(1, fn, "col");
	SIFT_ARG_REQUIRED(2, fn, scalar ? "p" : "ps");
	if (!PG_ARGISNULL(3))
		where = text_to_cstring(PG_GETARG_TEXT_PP(3));
	if (scalar)
	{
		ps = palloc(sizeof(double));
		ps[0] = PG_GETARG_FLOAT8(2);
		np = 1;
	}
	else
	{
		ArrayType  *a = PG_GETARG_ARRAYTYPE_P(2);
		Datum	   *elems;
		int			n;

		if (ARR_NDIM(a) > 1 || array_contains_nulls(a))
			ereport(ERROR, (errcode(ERRCODE_NULL_VALUE_NOT_ALLOWED), errmsg("%s: ps must be a one-dimensional array without NULL", fn)));
		sift_deconstruct_float8_array(a, &elems, &n);
		np = (uint32) n;
		ps = palloc(Max(np, 1) * sizeof(double));
		for (uint32 i = 0; i < np; i++)
			ps[i] = DatumGetFloat8(elems[i]);
	}
	for (uint32 i = 0; i < np; i++)
		check_fraction(ps[i]);
	t = resolve_target(PG_GETARG_OID(0), text_to_cstring(PG_GETARG_TEXT_PP(1)));
	if (np == 0)
		PG_RETURN_ARRAYTYPE_P(construct_empty_array(FLOAT8OID));
	out = palloc(np * sizeof(double));
	if (where == NULL && sketch_answer(&t, ps, np, out, &empty))
	{
		if (empty)
			PG_RETURN_NULL();
		if (scalar)
			PG_RETURN_FLOAT8(out[0]);
		{
			Datum	   *d = palloc(np * sizeof(Datum));

			for (uint32 i = 0; i < np; i++)
				d[i] = Float8GetDatum(out[i]);
			PG_RETURN_ARRAYTYPE_P(sift_construct_float8_array(d, (int) np));
		}
	}
	if (!exact_answer(&t, where ? where : "true", scalar, PG_GETARG_DATUM(2), &exact))
		PG_RETURN_NULL();
	PG_RETURN_DATUM(exact);
}

Datum
sift_approx_percentile(PG_FUNCTION_ARGS)
{
	return approx_quantile(fcinfo, true);
}

Datum
sift_approx_quantiles(PG_FUNCTION_ARGS)
{
	return approx_quantile(fcinfo, false);
}
