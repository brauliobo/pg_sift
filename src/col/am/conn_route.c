/*
 * col/am/conn_route.c - the connections of a sift_col index by the format of the index (col/am/conn_route.h): the journal of a parent index in the format that keeps it, the parent index a
 * declaration names (an index of format major 2 that has not chosen its key yet is one: the connection gives it the key), and the rule that a child and its parents are of one format.
 */
#include "postgres.h"

#include "access/htup_details.h"
#include "access/relation.h"
#include "access/table.h"
#include "access/transam.h"
#include "funcapi.h"
#include "utils/builtins.h"
#include "utils/snapmgr.h"
#include "catalog/pg_am_d.h"
#include "utils/lsyscache.h"
#include "utils/memutils.h"

#include "col/am/int.h"
#include "col/am/conn_route.h"
#include "col/am/format_ops.h"
#include "col/scope/scope.h"
#include "col/track_hear.h"
#include "core/cmp.h"
#include "core/compat.h"
#include "core/errctx.h"
#include "core/meta_peek.h"
#include "core/quarantine/quarantine.h"
#include "core/sql/sql.h"

/* ---- the journal of a parent index ---- */

#define JOURNAL_OF(index)	(sift_col_ops(index)->journal)

bool
sift_jrnl_on(Relation index)
{
	return !sift_index_quarantined(index) && JOURNAL_OF(index)->on(index);
}

bool
sift_jrnl_covers_rows(Relation heap, Relation index)
{
	AttrNumber	key;

	if (!sift_index_ready(index) || !index->rd_index->indisvalid || !index->rd_index->indislive ||
		!sift_col_is_index(index) || RelationGetIndexPredicate(index) != NIL || !sift_jrnl_on(index))
		return false;
	/* Format 2 records changes to rows with a NULL key in its row counter. */
	if (sift_col_ops(index)->major == SIFT_FORMAT2_MAJOR || sift_col_track_ctid(index))
		return true;
	key = sift_col_row_key_attno(index, heap);
	return key > 0 && TupleDescAttr(RelationGetDescr(heap), key - 1)->attnotnull &&
		sift_att_notnull_validated(RelationGetRelid(heap), key);
}

SiftConnWhy
sift_jrnl_take(Relation heap, Relation index, Snapshot snap, SiftConnStamp *stamp)
{
	return JOURNAL_OF(index)->take(heap, index, snap, stamp);
}

SiftConnWhy
sift_jrnl_vouches(Relation heap, Relation index, const SiftConnStamp *stamp, Snapshot snap)
{
	return JOURNAL_OF(index)->vouches(heap, index, stamp, snap);
}

static SiftConnStamp
read_stamp(const SiftConnStamp *stamp, Snapshot snap)
{
	SiftConnStamp from = *stamp;

	if (TransactionIdPrecedes(snap->xmin, from.xmin))
		from.xmin = snap->xmin;
	return from;
}

/* Scope summaries with a row overlay can patch changes on either side of the summary's snapshot. */
SiftConnStamp
sift_scope_journal_read_stamp(Relation rel, const SiftConnStamp *stamp, Snapshot snap)
{
	if (rel->rd_rel->relkind != RELKIND_INDEX || sift_col_ops(rel)->major == SIFT_FORMAT2_MAJOR)
		return read_stamp(stamp, snap);
	return *stamp;
}

uint64
sift_jrnl_inserted_rows(Relation heap, Relation index, const SiftConnStamp *stamp, Snapshot snap)
{
	SiftConnStamp from = read_stamp(stamp, snap);

	return JOURNAL_OF(index)->inserted_rows(heap, index, &from);
}

SiftConnWhy
sift_jrnl_changed(Relation heap, Relation index, const SiftConnStamp *stamp, Snapshot snap, uint32 cap, bool heap_rows, SiftConnKeys *out)
{
	return JOURNAL_OF(index)->changed(heap, index, stamp, snap, cap, heap_rows, out);
}

bool
sift_jrnl_unchanged(Relation heap, Relation index, const SiftConnStamp *stamp, Snapshot snap)
{
	MemoryContext cx, old;
	SiftConnKeys keys = {0};
	bool		ok;

	if (stamp == NULL)
		return true;
	if (JOURNAL_OF(index)->unchanged != NULL)
		return JOURNAL_OF(index)->unchanged(heap, index, stamp, snap);
	cx = AllocSetContextCreate(CurrentMemoryContext, "sift dimension journal", ALLOCSET_SMALL_SIZES);
	old = MemoryContextSwitchTo(cx);
	ok = sift_jrnl_vouches(heap, index, stamp, snap) == SIFT_CONN_OK &&
		sift_jrnl_inserted_rows(heap, index, stamp, snap) == 0 &&
		sift_jrnl_changed(heap, index, stamp, snap, 0, true, &keys) == SIFT_CONN_OK;

	MemoryContextSwitchTo(old);
	MemoryContextDelete(cx);
	return ok;
}

/* ---- the parent index of a declaration ---- */

/* The format major the metapage of a sift_col index tells, 0 when it tells none: a peek, which neither raises nor quarantines for a damaged index */
static uint16
peek_major(Relation idx)
{
	SiftMetaPeek peek = sift_meta_peek_format(idx);

	return peek.status == SIFT_FMT_KNOWN ? peek.major : 0;
}

/* The format major of a sift_col index in service, 0 for one quarantined or whose metapage tells no format */
static uint16
in_service_major(Relation idx)
{
	SiftMetaPeek peek;

	if (!sift_col_is_index(idx) || sift_index_quarantined(idx))
		return 0;
	peek = sift_meta_peek_format(idx);
	return peek.status == SIFT_FMT_KNOWN && !(peek.flags & SIFT_META_QUARANTINED) ? peek.major : 0;
}

/* Does the track_changes of the index name the column of the index over the key: read from the catalog entry, not the segments */
static bool
tracks_key(Relation idx, AttrNumber key)
{
	const char *rk = sift_col_options_row_key(idx);

	for (int i = 0; i < IndexRelationGetNumberOfKeyAttributes(idx); i++)
		if (strcmp(NameStr(TupleDescAttr(RelationGetDescr(idx), i)->attname), rk) == 0)
			return idx->rd_index->indkey.values[i] == key;
	return false;
}

/*
 * The format major of a sift_col index of the parent in service that serves the key, 0 when it serves none: one that tracks it, or of format major 2 and without a tracked key (track_changes auto, ctid or off)
 * with the key the primary key of the table. The catalog decides first and a peek of block 0 last, so that a damaged sibling is passed over, not read
 */
static uint16
serving_major(Relation parent, Relation idx, AttrNumber key, bool *untracked)
{
	const char *rk;
	bool		automatic;
	uint16		major;

	if (!sift_col_is_index(idx) || !sift_index_ready(idx) || !idx->rd_index->indisvalid)
		return 0;
	rk = sift_col_options_row_key(idx);
	automatic = strcmp(rk, "auto") == 0 || strcmp(rk, "ctid") == 0;
	*untracked = strcmp(rk, "off") == 0;
	if (automatic || *untracked)
	{
		if (sift_col_track_deaf(parent) != NULL)
			return 0;
		if (*untracked && sift_conn_index_column(idx, key) == InvalidAttrNumber)
			return 0;
		if (sift_f2_journal_resolve(parent, idx, key, false).status != SIFT_JID_OK)
			return 0;
	}
	else if (!tracks_key(idx, key))
		return 0;
	if ((major = in_service_major(idx)) == 0)
		return 0;
	if (major == SIFT_FORMAT2_MAJOR && sift_f2_journal_resolve(parent, idx, key, true).status != SIFT_JID_OK)
		return 0;
	return !(automatic || *untracked) || sift_col_ops_of_major(major)->journal->accepts_auto_key ? major : 0;
}

Oid
sift_conn_serving_index(Relation parent, AttrNumber key, uint16 want_major)
{
	List	   *oids = RelationGetIndexList(parent);
	Oid			found = InvalidOid;
	uint16		found_major = 0;
	bool		found_untracked = false;

	foreach_oid(ioid, oids)
	{
		Relation	idx = index_open(ioid, AccessShareLock);
		bool		untracked = false;
		uint16		major = serving_major(parent, idx, key, &untracked);

		if (major != 0 && (want_major == 0 || major == want_major) &&
			(!OidIsValid(found) || (found_untracked != untracked ? found_untracked : major > found_major)))
		{
			found = ioid;
			found_major = major;
			found_untracked = untracked;
		}
		index_close(idx, AccessShareLock);
	}
	list_free(oids);
	return found;
}

static uint16
major_of(Oid indexoid)
{
	Relation	idx = index_open(indexoid, AccessShareLock);
	uint16		major = peek_major(idx);

	index_close(idx, AccessShareLock);
	return major;
}

/* The index of the parent table (open in *parent, its key column *key) that serves connection s in format major want_major (0: any), InvalidOid when it has none */
static Oid
serving_parent(Relation heap, Relation index, const SiftConnSpec *s, Relation *parent, AttrNumber *key, uint16 want_major)
{
	Oid			poid = sift_conn_relation_oid(RelationGetRelid(heap), s->parent_schema, s->parent_table, AccessShareLock, false);
	AttrNumber	fk = get_attnum(RelationGetRelid(heap), s->fk);

	if (fk == InvalidAttrNumber || sift_conn_index_column(index, fk) == InvalidAttrNumber)
		ereport(ERROR, (errcode(ERRCODE_UNDEFINED_COLUMN), errmsg("connect: \"%s\" is not a column of this index", s->fk),
						errhint("Name the column of the index that holds the key of the parent table.")));
	if (!sift_conn_integer_type(TupleDescAttr(RelationGetDescr(heap), fk - 1)->atttypid))
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("connect: column \"%s\" is not an integer", s->fk), errhint("The key of a connection is an int2, int4 or int8 column.")));
	if (poid == RelationGetRelid(heap))
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("connect: the parent table is the table of the index"), errhint("Name the table that this table joins.")));
	*parent = table_open(poid, AccessShareLock);
	if ((*parent)->rd_rel->relkind != RELKIND_RELATION || (*parent)->rd_rel->relam != HEAP_TABLE_AM_OID)
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("connect: \"%s\" is not a heap table", s->parent_table), errhint("The parent is a plain heap table.")));
	if ((*key = get_attnum(poid, s->parent_key)) == InvalidAttrNumber)
		ereport(ERROR, (errcode(ERRCODE_UNDEFINED_COLUMN), errmsg("connect: table \"%s\" has no column \"%s\"", s->parent_table, s->parent_key)));
	return sift_conn_serving_index(*parent, *key, want_major);
}

static Oid
route_parent(Relation heap, Relation index, const SiftConnSpec *s, Relation *parent, uint16 want_major)
{
	AttrNumber	key;
	Oid			pidx = serving_parent(heap, index, s, parent, &key, want_major);

	if (OidIsValid(pidx))
		return pidx;
	if (want_major != 0 && OidIsValid(pidx = sift_conn_serving_index(*parent, key, 0)))
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("connect: index \"%s\" is in format major %u, and the index that connects to it is built in format major %u", get_rel_name(pidx), major_of(pidx), want_major),
						errhint("REINDEX the parent index, then this one: a connection joins two indexes of one format.")));
	ereport(ERROR, (errcode(ERRCODE_UNDEFINED_OBJECT), errmsg("connect: table \"%s\" has no sift_col index that tracks \"%s\"", s->parent_table, s->parent_key),
					errhint("CREATE INDEX .. ON %s USING sift_col (%s, ...) with track_changes naming %s (the default for a primary key).", s->parent_table, s->parent_key, s->parent_key)));
	pg_unreachable();
}

static int
ref_cmp(const void *a, const void *b)
{
	const SiftConnParent *x = a,
			   *y = b;

	return x->table != y->table ? SIFT_CMP3(x->table, y->table) : SIFT_CMP3(x->index, y->index);
}

/* The parent indexes the option names, once each, in the order of their tables and indexes: every statement that connects locks them in that order */
int
sift_conn_parents(Relation heap, Relation index, const SiftConnSpecs *specs, SiftConnParent *out)
{
	int			n = 0;

	for (int c = 0; specs != NULL && c < specs->n; c++)
	{
		Relation	parent;
		Oid			pidx = route_parent(heap, index, specs->c[c], &parent, sift_col_format_major(index));
		bool		seen = false;

		for (int i = 0; i < n && !seen; i++)
			seen = out[i].index == pidx;
		if (!seen)
			out[n++] = (SiftConnParent) {RelationGetRelid(parent), pidx, specs->c[c]};
		table_close(parent, NoLock);
	}
	qsort(out, n, sizeof(SiftConnParent), ref_cmp);
	return n;
}

Oid
sift_conn_route_serving(Relation heap, Relation index, const SiftConnSpec *s, Relation *parent)
{
	AttrNumber	key;

	return serving_parent(heap, index, s, parent, &key, sift_col_format_major(index));
}

/* Calls fn(parent index oid) for the parent index of each connection the option of the index names */
static bool
any_parent(Relation heap, Relation index, uint16 want_major, bool (*fn) (Oid pidx))
{
	SiftConnSpecs *specs = sift_conn_specs(index);
	bool		hit = false;

	for (int c = 0; specs != NULL && !hit && c < specs->n; c++)
	{
		Relation	parent;
		Oid			pidx = route_parent(heap, index, specs->c[c], &parent, want_major);

		table_close(parent, NoLock);
		hit = fn(pidx);
	}
	if (specs != NULL)
		sift_conn_specs_free(specs);
	return hit;
}

static bool
is_format1(Oid pidx)
{
	return major_of(pidx) == SIFT_FORMAT_MAJOR;
}

/* pg_repack --only-indexes names the replacement index_<oid>. */
Oid
sift_col_repack_index_oid(const char *name)
{
	if (name != NULL && strncmp(name, "index_", 6) == 0)
	{
		char	   *end;
		unsigned long oid = strtoul(name + 6, &end, 10);

		if (*end == '\0' && oid != 0)
			return (Oid) oid;
	}
	return InvalidOid;
}

bool
sift_conn_route_format1(Relation heap, Relation index)
{
	Oid			origin;
	List	   *children;
	bool		format1 = false;

	if (sift_col_is_scope_journal(index))
		return true;

	children = sift_conn_build_children(heap, index, &origin);

	foreach_oid(child, children)
		if (sift_col_is_index_oid(child) && major_of(child) == SIFT_FORMAT_MAJOR)
		{
			format1 = true;
			break;
		}
	if (!format1 && children != NIL)
	{
		List	   *users = sift_scope_users(origin);

		format1 = users != NIL;
		list_free(users);
	}
	list_free(children);
	return format1 || any_parent(heap, index, 0, is_format1);
}

static bool
resolves(Oid pidx)
{
	return false;
}

void
sift_conn_route_check_parents(Relation heap, Relation index, uint16 major)
{
	(void) any_parent(heap, index, major, resolves);
}

void
sift_conn_route_alter(Relation heap, Relation index)
{
	const SiftColFormatOps *ops = sift_col_ops(index);

	sift_conn_route_check_parents(heap, index, ops->major);
	ops->journal->alter(heap, index);
}

/* ---- sift.col_connection_state, sift.col_connection_fill, sift.col_connection_list ---- */

PG_FUNCTION_INFO_V1(sift_col_conn_state);

/* sift.col_connection_state(parent index): the lineage of its key journal, the records appended so far, and what a stamp taken now says ('ok' or why not); NULL lineage and records without a journal */
Datum
sift_col_conn_state(PG_FUNCTION_ARGS)
{
	Relation	index = sift_col_open_inspect(PG_GETARG_OID(0), NULL);
	uint16		major = in_service_major(index);
	Relation	heap = table_open(index->rd_index->indrelid, AccessShareLock);
	SiftConnStamp st;
	SiftErrCtx	ctx;
	Datum		v[3];
	bool		nulls[3] = {true, true, false};
	uint64		lineage = 0,
				records = 0;

	v[2] = CStringGetTextDatum(sift_conn_why_name(SIFT_CONN_NO_JOURNAL));
	if (major != 0)
	{
		const SiftColJournalOps *j = sift_col_ops_of_major(major)->journal;

		sift_errctx_push_diagnostic(&ctx, RelationGetRelid(index));
		nulls[0] = nulls[1] = !j->state(index, &lineage, &records);
		v[2] = CStringGetTextDatum(sift_conn_why_name(j->take(heap, index, GetTransactionSnapshot(), &st)));
		sift_errctx_pop(&ctx);
	}
	v[0] = Int64GetDatum((int64) lineage);
	v[1] = Int64GetDatum((int64) records);
	table_close(heap, NoLock);
	index_close(index, NoLock);
	PG_RETURN_DATUM(sift_result_row(fcinfo, v, nulls));
}

/* The fill of an index that keeps no found flags (format major 2, or no journal in service): each connection has no segment filled */
Datum
sift_conn_fill_none(Relation index, FunctionCallInfo fcinfo)
{
	ReturnSetInfo *rsi = (ReturnSetInfo *) fcinfo->resultinfo;
	SiftConnSpecs *specs;

	InitMaterializedSRF(fcinfo, 0);
	specs = sift_conn_specs(index);
	for (int c = 0; specs != NULL && c < specs->n; c++)
	{
		Datum		v[3] = {Int32GetDatum(c + 1), Int64GetDatum(0), Int64GetDatum(0)};
		bool		nulls[3] = {false};

		tuplestore_putvalues(rsi->setResult, rsi->setDesc, v, nulls);
	}
	return (Datum) 0;
}

PG_FUNCTION_INFO_V1(sift_col_conn_fill);

/* sift.col_connection_fill(child index): format major 1 reads its segments for the found flags it keeps; format major 2 keeps none, so each connection has no segment filled */
Datum
sift_col_conn_fill(PG_FUNCTION_ARGS)
{
	Relation	index = sift_col_open_inspect(PG_GETARG_OID(0), NULL);
	uint16		major = in_service_major(index);
	SiftErrCtx	ctx;
	Datum		result;

	if (major == 0)
		result = sift_conn_fill_none(index, fcinfo);
	else
	{
		sift_errctx_push_diagnostic(&ctx, RelationGetRelid(index));
		result = sift_col_ops_of_major(major)->journal->fill(index, fcinfo);
		sift_errctx_pop(&ctx);
	}

	index_close(index, NoLock);
	return result;
}

/* The symbols of sift.col_connection_state and sift.col_connection_fill before 6.0, which an extension not updated yet calls */
PG_FUNCTION_INFO_V1(sift_col_connection_state);

Datum
sift_col_connection_state(PG_FUNCTION_ARGS)
{
	return sift_col_conn_state(fcinfo);
}

PG_FUNCTION_INFO_V1(sift_col_connection_fill);

Datum
sift_col_connection_fill(PG_FUNCTION_ARGS)
{
	return sift_col_conn_fill(fcinfo);
}

/* The parent index that serves a connection in the format of the child index, InvalidOid when the names do not resolve now or the child tells no format */
static Oid
listed_parent(Relation index, const SiftConnSpec *s)
{
	Oid			poid = sift_conn_relation_oid(index->rd_index->indrelid, s->parent_schema, s->parent_table, NoLock, true);
	Oid			pidx = InvalidOid;
	Relation	parent;
	AttrNumber	key;

	if (!OidIsValid(poid) || peek_major(index) == 0)
		return InvalidOid;
	if ((parent = try_relation_open(poid, AccessShareLock)) == NULL)
		return InvalidOid;
	if (parent->rd_rel->relkind == RELKIND_RELATION && parent->rd_rel->relam == HEAP_TABLE_AM_OID && (key = get_attnum(poid, s->parent_key)) != InvalidAttrNumber)
		pidx = sift_conn_serving_index(parent, key, peek_major(index));
	table_close(parent, NoLock);
	return pidx;
}

PG_FUNCTION_INFO_V1(sift_col_connection_list);

/*
 * sift.col_connection_list(child index): one row for each connection of the option: its place in the option, the column that holds the key, the text, the parent index that serves it
 * (NULL when the names do not resolve now: a listing of every index must not stop at one) and whether it was chosen from the foreign keys. Reads the catalogs, not the segments.
 */
Datum
sift_col_connection_list(PG_FUNCTION_ARGS)
{
	Relation	index = sift_col_open_inspect(PG_GETARG_OID(0), NULL);
	ReturnSetInfo *rsi = (ReturnSetInfo *) fcinfo->resultinfo;
	SiftConnSpecs *specs;

	InitMaterializedSRF(fcinfo, 0);
	specs = sift_conn_specs(index);
	for (int c = 0; specs != NULL && c < specs->n; c++)
	{
		Oid			pidx = listed_parent(index, specs->c[c]);
		Datum		v[5] = {Int32GetDatum(c + 1), CStringGetTextDatum(specs->c[c]->fk), CStringGetTextDatum(sift_conn_text(specs->c[c])), ObjectIdGetDatum(pidx), BoolGetDatum(specs->automatic)};
		bool		nulls[5] = {false, false, false, !OidIsValid(pidx), false};

		tuplestore_putvalues(rsi->setResult, rsi->setDesc, v, nulls);
	}
	index_close(index, NoLock);
	return (Datum) 0;
}
