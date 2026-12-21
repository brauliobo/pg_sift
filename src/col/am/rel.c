/*
 * col/am/rel.c - the relation of a column index as the executor sees it: its schema,
 * definitions and expressions read once into the relcache, the plan memo
 * and the hash a plan is keyed by
 */
#include "postgres.h"
#include "access/relation.h"
#include "access/xact.h"
#include "storage/sinval.h"
#include "utils/hsearch.h"
#include "utils/inval.h"
#include "utils/memutils.h"
#include "nodes/makefuncs.h"
#include "utils/lsyscache.h"
#include "core/meta_peek.h"
#include "core/sift.h"
#include "core/quarantine/quarantine.h"
#include "col/api/ident.h"
#include "col/am/int.h"
#include "core/memtrack.h"
#include "core/cachebudget.h"
#include "core/catalog.h"
#include "col/scope/scope.h"

Oid			sift_col_building = InvalidOid;

COL_OPT_STR_KO(sift_col_options_order_array_group, order_array_group, ko_group)

/* NULL while it is not set (the build chooses); '' is the user's none */
const char *
sift_col_options_order_array_columns(Relation index)
{
	const SiftColOptions *o = sift_col_options(index);

	return o->order_array_columns ? (const char *) o + o->order_array_columns : o->ko_last ? (const char *) o + o->ko_last : NULL;
}

COL_OPT_STR(sift_col_options_order_layout, order_layout, "")

COL_OPT_STR(sift_col_options_hll_columns, hll_columns, "")
COL_OPT_STR(sift_col_options_sketches, sketches, "")
COL_OPT_STR(sift_col_options_skip_index, skip_index, "")

COL_OPT_STR(sift_col_options_return_columns, return_columns, "")

COL_OPT_STR(sift_col_options_rollup_leaves, rollup_leaves, "")

COL_OPT_STR(sift_col_options_rollup_columns, rollup_columns, "")

COL_OPT_STR(sift_col_options_calendar_columns, calendar_columns, "")

/* A jsonb column with no leaf: its paths are declared, or a column of another type gives the index the leaf it is built on while Format 2.0 reads them from the documents */
static void
needs_paths(Form_pg_attribute att)
{
	ereport(ERROR,
			(errcode(ERRCODE_INVALID_PARAMETER_VALUE),
			 errmsg("the jsonb column \"%s\" of a sift_col index needs paths", NameStr(att->attname)),
			 errhint("Declare them with the paths option: WITH (paths = '%s.* float4'), or REINDEX to read them from the documents.", NameStr(att->attname))));
}

/* The cached state of the index, in mcxt (the relcache entry's own in rd_indexcxt, a copy of a caller's in its context) */
static SiftColRel *
build_rel_with(Relation index, MemoryContext mcxt, uint32 present)
{
	MemoryContext old = MemoryContextSwitchTo(mcxt);
	SiftColRel *r = palloc0(sizeof(SiftColRel));
	TupleDesc	desc = RelationGetDescr(index);
	int			natts = IndexRelationGetNumberOfAttributes(index);
	const SiftColFormatOps *ops = sift_col_ops_of_major(sift_meta_resolve_major(index));
	int			max_leaves = ops->max_leaves();
	SiftColDef *defs = palloc0(max_leaves * sizeof(SiftColDef));
	char	  **names;
	int			n = 0;

	r->hdr.ops = ops;
	r->natts = natts;
	r->nkeyatts = IndexRelationGetNumberOfKeyAttributes(index);
	r->attlen = palloc((natts + 1) * sizeof(int16));
	r->attbyval = palloc((natts + 1) * sizeof(bool));
	r->first = palloc((natts + 1) * sizeof(int));
	r->nleaves = palloc((natts + 1) * sizeof(int));
	r->json = palloc0((natts + 1) * sizeof(bool));
	r->name = palloc0((natts + 1) * sizeof(bool));
	r->shred = sift_col_shred_create(mcxt, index, present);
	for (int a = 1; a <= natts; a++)
	{
		Form_pg_attribute att = TupleDescAttr(desc, a - 1);
		bool		isjson = att->atttypid == JSONBOID;
		int			kshred = r->shred ? sift_col_shred_nleaves(r->shred, a) : 0,
					k0 = 0,
					k;
		SiftColDef	lanes[SIFT_COL_MAX_LANES];

		if (!isjson)
		{
			k0 = sift_col_att_leaves(att, lanes, sift_col_options(index)->array_lengths != SIFT_COL_ARRLEN_ON ? 0 :
									 kshred > 0 && !sift_col_shred_keeps_image(r->shred, a) ? SIFT_COL_ARR_NOIMAGE : SIFT_COL_ARR_LANES);
			if (kshred > 0)
				sift_col_shred_set_base(r->shred, a, k0);
		}
		k = k0 + kshred;
		if (isjson && k == 0 && ops->infer_paths && sift_col_paths_unresolved(index))
			r->paths_pending = true;
		else if (isjson && k == 0)
			needs_paths(att);
		if (n + k > max_leaves && r->shred && sift_col_shred_drop_present(r->shred, a))
			k--;
		if (n + k > max_leaves)
			ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
							errmsg("a sift_col index holds at most %d columns", max_leaves),
							errdetail("Column \"%s\" brings the index to %d columns and paths.", NameStr(att->attname), n + k),
							errhint("Leave out the columns the queries do not read, or create several indexes: the planner picks among them.")));
		r->first[a] = n;
		r->attlen[a] = att->attlen;
		r->attbyval[a] = att->attbyval;
		r->json[a] = isjson;
		r->name[a] = getBaseType(att->atttypid) == NAMEOID;
		r->nleaves[a] = k;
		for (int i = 0; i < k; i++)
		{
			SiftColDef *d = &defs[n + i];

			if (i >= k0)
				sift_col_shred_leaf(r->shred, a, i - k0, d);
			else
				*d = lanes[i];
			d->id = n + i;
			d->attno = a;
			d->name = NameStr(att->attname);
			d->parent = d->parent < 0 ? -1 : n + d->parent;
		}
		n += k;
	}
	r->derived_first = n;
	if (ops->derived_leaves != NULL)
		n = ops->derived_leaves(index, r, defs, n, max_leaves);
	r->scope_first = n;
	n = sift_scope_leaves(index, defs, n, max_leaves, r->scope_leaf, &r->nscope, r->scope_cols);
	r->ret = palloc0((natts + 1) * sizeof(bool));
	{
		const char *err = am_return_walk(sift_col_options_return_columns(index), r, desc);

		if (err)
			sift_col_option_error("return_columns", sift_col_options_return_columns(index), err);
		for (int a = 1; a <= natts; a++)
			if (r->ret[a] && index->rd_index->indkey.values[a - 1] == 0)
				sift_col_option_error("return_columns", sift_col_options_return_columns(index), psprintf("\"%s\" is an expression, not a column", NameStr(TupleDescAttr(desc, a - 1)->attname)));
	}
	if (n == 0)
		needs_paths(TupleDescAttr(desc, 0));
	r->schema = sift_cschema_create(mcxt, defs, n);
	names = palloc(n * sizeof(char *));
	for (int i = 0; i < n; i++)
		names[i] = pstrdup(defs[i].path[0] ? defs[i].path : NameStr(TupleDescAttr(desc, defs[i].attno - 1)->attname));
	ops->init_rel(index, r, defs, names);
	if (sift_col_row_key_on(index))
	{
		const char *rk = sift_col_options_row_key(index);
		int			id = -1;

		for (int i = 0; i < n && id < 0; i++)
			if (strcmp(names[i], rk) == 0)
				id = i;
		if (id < 0)
			sift_col_option_error("track_changes", rk, psprintf("\"%s\" is not a column of the index", rk));
		for (int a = 1; a <= natts; a++)
			if (r->first[a] == id)
				r->rowkey_attno = a;
		r->rowkey = true;
	}
	r->track = r->rowkey || sift_col_track_ctid(index);
	r->meta = (SiftColIndexMeta) {.indexoid = RelationGetRelid(index), .heapoid = index->rd_index->indrelid, .natts = natts,
	.ncols = n,.cols = r->schema->cols};
	/* mcxt is the context of the index in the relcache for as long as the entry lives: the leaf definitions and names the parsers read are theirs only here */
	for (int i = 0; i < n; i++)
		pfree(names[i]);
	for (int i = r->derived_first; i < n; i++)
		pfree((char *) defs[i].path);
	pfree(names);
	pfree(defs);
	MemoryContextSwitchTo(old);
	return r;
}

/*
 * The jsonb columns of an index with paths whose column of the table may be NULL have a presence leaf ("<column>#present"). CREATE INDEX and REINDEX write it for
 * those columns; an index that exists has the layout its metapage hash says, whatever the table says now: one built before the leaf has none, and ALTER TABLE ..
 * SET NOT NULL or DROP NOT NULL does not change it. So the layout is the first of the nullable columns, none and every jsonb column whose schema hash is the stored one
 * (a metapage that has none yet, the index being built, takes the first); no match is left to the check that refuses the index with the REINDEX hint.
 */
static SiftColRel *
build_rel(Relation index, MemoryContext mcxt)
{
	uint32		layout[3] = {sift_col_present_attrs(index, SIFT_COL_PRESENT_NULLABLE), 0, sift_col_present_attrs(index, SIFT_COL_PRESENT_ALL)};
	SiftColRel *r = build_rel_with(index, mcxt, layout[0]);
	uint32		hash,
				flags;
	bool		stored = RelationGetRelid(index) != sift_col_building && r->hdr.ops->stored_layout(index, &hash, &flags);

	if (stored && r->schema->hash != hash && (layout[0] != layout[1] || layout[0] != layout[2]))
		for (int i = 1; i < 3; i++)
		{
			SiftColRel *o;

			if (layout[i] == layout[0] || (i == 2 && layout[2] == layout[1]))
				continue;
			o = build_rel_with(index, mcxt, layout[i]);
			if (o->schema->hash == hash)
			{
				r = o;
				break;
			}
		}
	r->stale = stored && r->schema->hash != hash;
	r->out = stored && (flags & SIFT_META_QUARANTINED);
	return r;
}

/*
 * Do the schemas have the same leaves? The path of a leaf that is kept under the name of a column (a jsonb path, the lengths of an array, the flag of a connection) begins with the name
 * of the attribute of the leaf in desc (the index), and a column that is renamed keeps its leaves: the segments written before keep the name they had, so the path of old must end as the
 * path of cur does after that name (col/names.c).
 */
bool
sift_cschema_same_leaves(const SiftColSchema *old, const SiftColSchema *cur, TupleDesc desc)
{
	if (old->ncols != cur->ncols)
		return false;
	for (int i = 0; i < cur->ncols; i++)
	{
		const SiftColDef *a = &old->cols[i],
				   *b = &cur->cols[i];

		if (a->id != b->id || a->parent != b->parent || a->kind != b->kind || a->store != b->store || a->flags != b->flags || a->attno != b->attno || a->type != b->type ||
			a->scale != b->scale || a->lanes != b->lanes || a->lane != b->lane)
			return false;
		if (strcmp(a->path, b->path) != 0)
		{
			const char *name = b->attno > 0 ? NameStr(TupleDescAttr(desc, b->attno - 1)->attname) : "";
			size_t		nlen = strlen(name),
						tail = strlen(b->path) - nlen;

			if (strncmp(b->path, name, nlen) != 0 || strlen(a->path) <= tail || strcmp(a->path + strlen(a->path) - tail, b->path + nlen) != 0)
				return false;
		}
	}
	return true;
}

/* The schemas of the three layouts of presence leaves (sift_col_present_attrs) the index can have been written with, as its attributes and options name its columns now */
static void
layout_schemas(Relation index, MemoryContext cx, const SiftColSchema *schema[3])
{
	uint32		layout[3] = {sift_col_present_attrs(index, SIFT_COL_PRESENT_NULLABLE), 0, sift_col_present_attrs(index, SIFT_COL_PRESENT_ALL)};

	for (int i = 0; i < 3; i++)
		schema[i] = build_rel_with(index, cx, layout[i])->schema;
}

/*
 * The column at attno of the index was renamed from "from" to "to" and the options and attribute of the index say so (col/names.c). The leaves that are kept under the name of the column are
 * named after it in the schema the options give now, and the metapage has the hash of the schema the parts were written for. The leaves are the same: a Format 1 index takes the hash when
 * every segment has the leaves of the schema the options give, a Format 2.0 index when its hash is that of the layout it had under the old name; the parts keep the names they were written
 * with. True when the metapage names the leaves of the options now (it did, or it was written), false when the index was stale before: it stays as stale as it was, a read says so and asks for
 * the REINDEX.
 */
bool
sift_col_rekey(Relation index, int attno, const char *from, const char *to)
{
	MemoryContext cx = AllocSetContextCreate(CurrentMemoryContext, "sift col rekey", ALLOCSET_SMALL_SIZES);
	const SiftColFormatOps *ops = sift_col_ops_of_major(sift_meta_resolve_major(index));
	const SiftColSchema *schema[3];
	uint32		hash,
				flags;
	bool		rekeyed = true;

	if (ops->stored_layout(index, &hash, &flags))
	{
		layout_schemas(index, cx, schema);
		if (schema[0]->hash != hash && schema[1]->hash != hash && schema[2]->hash != hash)
		{
			MemoryContext old = MemoryContextSwitchTo(cx);

			rekeyed = false;
			for (int i = 0; i < 3 && !rekeyed; i++)
				rekeyed = ops->rekey_layout(index, schema[i], hash, attno, from, to);
			MemoryContextSwitchTo(old);
		}
	}
	MemoryContextDelete(cx);
	CacheInvalidateRelcache(index);
	return rekeyed;
}

/* Were the segments of the index written under another leaf list than its options give (ALTER INDEX of a scope or a connection): a scan refuses it until REINDEX */
bool
sift_col_index_stale(Oid indexoid)
{
	Relation	index = index_open(indexoid, AccessShareLock);
	bool		stale = sift_col_is_index(index) && sift_col_rel(index)->stale;

	index_close(index, AccessShareLock);
	return stale;
}

/* The index with another file (the one REINDEX replaced): the relation entry over that file, with a state of its own; closed with sift_col_rel_file_view_close */
Relation
sift_col_rel_file_view(Relation index, const RelFileLocator *loc)
{
	Size		optsz = index->rd_options != NULL ? VARSIZE(index->rd_options) : 0;
	Relation	view = palloc(MAXALIGN(sizeof(RelationData)) + optsz);

	memcpy(view, index, sizeof(RelationData));
	if (optsz > 0)
	{
		view->rd_options = (bytea *) ((char *) view + MAXALIGN(sizeof(RelationData)));
		memcpy(view->rd_options, index->rd_options, optsz);
	}
	view->rd_locator = *loc;
	view->rd_refcnt = 0;
	view->rd_smgr = NULL;
	view->rd_amcache = NULL;
	view->pgstat_enabled = false;
	view->pgstat_info = NULL;
	view->rd_indexcxt = AllocSetContextCreate(CurrentMemoryContext, "sift_col replaced file", ALLOCSET_SMALL_SIZES);
	return view;
}

void
sift_col_rel_file_view_close(Relation view)
{
	RelationCloseSmgr(view);
	MemoryContextDelete(view->rd_indexcxt);
	pfree(view);
}

SiftColRel *
sift_col_rel(Relation index)
{
	if (index->rd_amcache == NULL)
		index->rd_amcache = build_rel(index, index->rd_indexcxt);
	return index->rd_amcache;
}

const SiftColRel *
sift_col_rel_built(Relation index)
{
	return index->rd_amcache;
}

/* The table of the format of the relation: that of its relcache state, read from block 0 until the state is made */
const SiftColFormatOps *
sift_col_ops(Relation index)
{
	if (index->rd_amcache != NULL)
		return ((SiftColRelHeader *) index->rd_amcache)->ops;
	return sift_col_ops_of_major(sift_meta_resolve_major(index));
}

uint16
sift_col_format_major(Relation index)
{
	return sift_col_ops(index)->major;
}

static uint16
oid_format(Oid indexoid, bool serving)
{
	Relation	index;
	uint16		major = 0;

	if (sift_relid_relam(indexoid) != sift_col_am_oid())
	{
		SIFT_NOTE_FOREIGN_PROBE();
		return 0;
	}
	index = try_relation_open(indexoid, AccessShareLock);
	if (index == NULL)
		return 0;
	if (!(serving && (index->rd_rel->relkind == RELKIND_PARTITIONED_INDEX || !index->rd_index->indisvalid || sift_index_quarantined(index))))
		major = sift_col_format_major(index);
	relation_close(index, AccessShareLock);
	return major;
}

uint16
sift_col_index_oid_format(Oid indexoid)
{
	return oid_format(indexoid, false);
}

uint16
sift_col_index_oid_engine(Oid indexoid)
{
	return oid_format(indexoid, true);
}

/* The memory of one inserted row, in the context that holds the state: a backend that only reads an index never pays its first block */
MemoryContext
sift_col_rel_rowcxt(SiftColRel *r)
{
	if (r->rowcxt == NULL)
		r->rowcxt = AllocSetContextCreate(GetMemoryChunkContext(r), "sift cache col insert", ALLOCSET_SMALL_SIZES);
	return r->rowcxt;
}

SiftColRel *
sift_col_rel_private(Relation index, MemoryContext mcxt)
{
	SiftColRel *r = build_rel(index, mcxt);

#ifdef SIFT_TESTING
	sift_col_test_inval(index);	/* building the state looks up the catalogs: what the caller took from the options before it is then freed */
#endif
	return r;
}

/*
 * A sibling index of the table, read for what its options and catalog rows declare: the rules of a build ask whether another index shares a column, an order or a key. A REINDEX of the
 * sibling holds AccessExclusiveLock on it from its start to its end, so a lock on it made two REINDEX of two indexes of one table wait for each other (each holds its own and asks for the
 * other's). The caller holds a lock on the table, which keeps every DDL that drops or alters an index out, and the rows are the committed ones whatever the REINDEX does.
 */
Relation
sift_col_peer_open(Oid indexoid)
{
	Relation	peer = RelationIdGetRelation(indexoid);

	SIFT_INVARIANT(RelationIsValid(peer), "sift: index %u of a locked table does not exist", indexoid);
	return peer;
}

void
sift_col_peer_close(Relation peer)
{
	RelationClose(peer);
}

#ifdef SIFT_TESTING
void
sift_col_test_inval(Relation index)
{
	if (!sift_test_col_rel_inval || index->rd_refcnt == 0)
		return;
	/* the reload of the entry that a lock taken during the scan may cause frees the cached state and the options: first overwrite what they hold */
	sift_col_rel_poison(sift_col_rel(index));
	if (index->rd_options)
	{
		Size		sz = VARSIZE(index->rd_options);

		pfree(index->rd_options);
		index->rd_options = NULL;
		/* takes the chunk just freed, so the options the reload parses cannot reuse it under the string a caller kept */
		memset(MemoryContextAlloc(CacheMemoryContext, sz), 0x7f, sz);
	}
	RelationCacheInvalidateEntry(RelationGetRelid(index));
}
#endif

const SiftColIndexMeta *
sift_col_index_defs(Relation index)
{
	/* check-memory: allow hands out &r->meta at once; the callers copy it before any lock (sift_col_index_meta, col_layout) */
	SiftColRel *r = sift_col_rel(index);

	r->meta.valid = index->rd_index->indisvalid && index->rd_index->indisready && index->rd_index->indislive;
	r->meta.partial = !heap_attisnull(index->rd_indextuple, Anum_pg_index_indpred, NULL);
	return &r->meta;
}

/* The name of a leaf: its path (a jsonb path, a lane), else the column it comes from; leaves are not index attributes, there are more of them than columns */
const char *
sift_col_leaf_name(Relation index, const SiftColDef *def)
{
	return def->path[0] ? def->path : NameStr(TupleDescAttr(RelationGetDescr(index), def->attno - 1)->attname);
}

Node *
sift_col_att_expr(Relation index, int attno)
{
	AttrNumber	heapatt = index->rd_index->indkey.values[attno - 1];

#ifdef SIFT_TESTING
	sift_col_test_inval(index);	/* reading the index expressions can take a lock that reloads the entry (and frees its cached state) */
#endif

	if (heapatt != 0)
	{
		Oid			typid = TupleDescAttr(RelationGetDescr(index), attno - 1)->atttypid;
		int32		typmod = TupleDescAttr(RelationGetDescr(index), attno - 1)->atttypmod;

		return (Node *) makeVar(1, heapatt, typid, typmod, TupleDescAttr(RelationGetDescr(index), attno - 1)->attcollation, 0);
	}
	{
		List	   *exprs = RelationGetIndexExpressions(index);
		int			k = 0;

		for (int i = 0; i < attno - 1; i++)
			if (index->rd_index->indkey.values[i] == 0)
				k++;
		return (Node *) copyObject(list_nth(exprs, k));
	}
}

static uint64 leaf_plan_seq;

static MemoryContext plan_memo;

static void
plan_memo_reset(void *arg pg_attribute_unused())
{
	plan_memo = NULL;
	am_leaf_plan = 0;
}

static MemoryContextCallback plan_memo_cb = {.func = plan_memo_reset};

bool
sift_col_plan_begin(void)
{
	if (am_leaf_plan != 0)
		return false;
	am_leaf_plan = ++leaf_plan_seq;
	return true;
}

void
sift_col_plan_end(bool started)
{
	if (!started)
		return;
	am_leaf_plan = 0;
	if (plan_memo != NULL)
		MemoryContextDelete(plan_memo);
}

/* memory that lives as long as the planning that is open (NULL outside one; deleted when it ends, a context that stays is a leak at backend exit), and the number of that planning: what a caller keeps in it is stale when the number changes */
MemoryContext
sift_col_plan_memo(uint64 *plan)
{
	if (am_leaf_plan == 0)
		return NULL;
	if (plan_memo == NULL)
	{
		plan_memo = sift_mem_allocset_create(TopTransactionContext, "sift planning memo");
		MemoryContextRegisterResetCallback(plan_memo, &plan_memo_cb);
	}
	*plan = am_leaf_plan;
	return plan_memo;
}

/*
 * Backend-lifetime memo shared across planning cycles for read-only lookups
 * invalidated on invalidation messages, CommandId, or active snapshot changes.
 * Named "sift cache ..." so the leak gate treats it as a bounded cache.
 */
MemoryContext
sift_col_plan_cache_memo(uint64 *epoch)
{
	static MemoryContext cx;
	static uint64 seq;
	static uint64 last_inval;
	static CommandId last_cid;
	static TransactionId last_xmin;
	static TransactionId last_xmax;
	static uint32 last_xcnt;
	const uint64 inval = SharedInvalidMessageCounter;
	const CommandId cid = GetCurrentCommandId(false);
	const Snapshot snap = ActiveSnapshotSet() ? GetActiveSnapshot() : NULL;
	const TransactionId xmin = snap != NULL ? snap->xmin : InvalidTransactionId;
	const TransactionId xmax = snap != NULL ? snap->xmax : InvalidTransactionId;
	const uint32 xcnt = snap != NULL ? snap->xcnt : 0;

	if (cx == NULL)
		cx = sift_cache_create_context("sift cache plan memo");
	else if (last_inval != inval || last_cid != cid ||
			 last_xmin != xmin || last_xmax != xmax || last_xcnt != xcnt)
	{
		MemoryContextReset(cx);
		seq++;
	}
	if (seq == 0)
		seq = 1;
	last_inval = inval;
	last_cid = cid;
	last_xmin = xmin;
	last_xmax = xmax;
	last_xcnt = xcnt;
	*epoch = seq;
	return cx;
}

typedef struct PlanRel
{
	Oid			relid;
	uint64			inval;
	CommandId	cid;
	const SiftColRel *rel;
} PlanRel;

const SiftColRel *
sift_col_plan_rel(Relation index)
{
	static HTAB *rels;
	static uint64 epoch;
	uint64		plan;
	MemoryContext cx = sift_col_plan_memo(&plan);
	const Oid	oid = RelationGetRelid(index);
	const uint64	inval = SharedInvalidMessageCounter;
	const CommandId cid = GetCurrentCommandId(false);
	const SiftColRel *rel;
	PlanRel    *entry;

	if (cx == NULL)
		return sift_col_rel_private(index, CurrentMemoryContext);
	if (epoch != plan)
	{
		HASHCTL		ctl = {.keysize = sizeof(Oid), .entrysize = sizeof(PlanRel), .hcxt = cx};

		rels = hash_create("sift planning index layouts", 16, &ctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
		epoch = plan;
	}
	entry = hash_search(rels, &oid, HASH_FIND, NULL);
	if (entry != NULL && entry->inval == inval && entry->cid == cid)
		return entry->rel;
	rel = sift_col_rel_private(index, cx);
	entry = hash_search(rels, &oid, HASH_ENTER, NULL);
	*entry = (PlanRel) {.relid = oid, .inval = inval, .cid = cid, .rel = rel};
	return rel;
}

bool
sift_col_is_index(Relation index)
{
	return index->rd_rel->relam == sift_col_am_oid();
}

/*
 * sift.merge, promote and verify of a sift_col index run the sift.col_* function of the same name. The relation cache answers, as the open that follows does: a
 * catalog lookup of its own costs a BM25 index buffer hits it did not have, and a BM25 index asks nothing about the sift_col access method (its first lookup reads pg_am)
 */
bool
sift_col_is_index_oid(Oid indexoid)
{
	Relation	rel = RelationIdGetRelation(indexoid);
	bool		col;

	if (!RelationIsValid(rel))
		return false;
	col = rel->rd_rel->relam != sift_catalog()->am && sift_col_is_index(rel);
	RelationClose(rel);
	return col;
}

Oid
sift_col_am_oid(void)
{
	return sift_catalog()->col_am;
}
