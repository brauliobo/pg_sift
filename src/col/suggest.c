/*
 * col/suggest.c - sift.suggest_paths(rel, column, sample): the paths option (docs/COL-SHRED.md) that a jsonb column asks for, read from its documents.
 * Advice only: it changes nothing and returns text. The documents are those of SAMPLE_CHUNKS stretches of heap blocks, evenly spaced over the table, so
 * the same table gives the same answer. A key becomes a typed path when it is a scalar of one type in most of the documents that have it (integers int4, or
 * int8 beyond 32 bits, with numbers that are not integers float8, text, bool, and astext for a mix), a map of more than WILD_KEYS keys of one scalar type a
 * wildcard, an array of objects a group; a key that is rare or has no single shape is left out.
 */
#include "postgres.h"

#include "access/heapam.h"
#include "access/table.h"
#include "access/tableam.h"
#include "catalog/objectaddress.h"
#include "catalog/pg_class.h"
#include "catalog/pg_type.h"
#include "executor/tuptable.h"
#include "miscadmin.h"
#include "utils/acl.h"
#include "utils/builtins.h"
#include "utils/jsonb.h"
#include "utils/lsyscache.h"
#include "utils/memutils.h"
#include "utils/numeric.h"
#include "utils/rel.h"
#include "utils/rls.h"
#include "utils/snapmgr.h"

#include "col/am.h"
#include "col/pg.h"
#include "col/shred/shred.h"
#include "core/memtrack.h"
#include "core/catname.h"

#define SAMPLE_CHUNKS	16		/* stretches of blocks read, evenly spaced */
#define CHUNK_BLOCKS	32		/* the most blocks of a stretch */
#define WILD_KEYS		4		/* a map with more keys of one scalar type is a wildcard: it serves jsonb_each and every named key */
#define TEXT_AVG		64		/* a text key whose values average more bytes is free text, not a filter or group key */
#define SHAPE_PCT		90		/* the share of a key's values that decides its shape */
#define RARE_PERMILLE	10		/* a key in fewer documents than this share is left out */
#define MAX_COLS		256		/* limits of the spec (docs/COL-SHRED.md) */
#define MAX_GROUPS		64
#define MAX_KEY_BYTES	SIFT_SHRED_MAX_KEY_BYTES	/* a key longer is never a path of a shredded column: it counts in the node that no path names */
#define MAX_PREFIX_KEYS	256
#define MAX_NODES		4096	/* the paths kept: the keys past it count in one node that no path names, so a document of endless keys cannot exhaust memory */

typedef struct SNode
{
	char	   *name;
	uint32		seen,			/* values at this path */
				nnull,
				nbool,
				nint,
				nfloat,
				ntext,
				nobj,
				narr;
	uint64		textbytes;		/* the bytes of the text values */
	bool		big;			/* an integer beyond 32 bits */
	struct SNode **kid;			/* object members */
	int			nkids,
				capkids;
	struct SNode *elem;			/* the elements of the arrays at this path, together */
} SNode;

typedef struct Ctx
{
	MemoryContext tree;
	SiftMemTracker mt;			/* the paths are kept within work_mem, whatever the keys are */
	int			ncols,
				ngroups;
	uint32		docs;
	int			nnodes;
	struct SNode *sink;
} Ctx;

/* No path is added: the nodes are at their limit, or the key is too long to name one, or the tree has used what work_mem gives it */
static bool
tree_full(Ctx *cx, int keylen)
{
	return cx->nnodes >= MAX_NODES || keylen > MAX_KEY_BYTES || sift_mem_pressure(&cx->mt, false) >= SIFT_MEM_SOFT;
}

static SNode *
node_new(Ctx *cx, const char *name)
{
	SNode	   *n = MemoryContextAllocZero(cx->tree, sizeof(SNode));

	cx->nnodes++;
	n->name = name ? MemoryContextStrdup(cx->tree, name) : NULL;
	return n;
}

/* the members of an object by (length, bytes), the order of the keys of a jsonb object: a map of many keys is found in log time, not by a scan of the others */
static int
kid_cmp(const SNode *k, const char *key, int len)
{
	size_t		klen = strlen(k->name);

	return klen != (size_t) len ? (klen < (size_t) len ? -1 : 1) : memcmp(k->name, key, len);
}

static SNode *
kid_find(Ctx *cx, SNode *n, const char *key, int len)
{
	int			lo = 0,
				hi = n->nkids;

	while (lo < hi)
	{
		int			mid = lo + (hi - lo) / 2,
					c = kid_cmp(n->kid[mid], key, len);

		if (c == 0)
			return n->kid[mid];
		if (c < 0)
			lo = mid + 1;
		else
			hi = mid;
	}
	if (n->nkids >= MAX_PREFIX_KEYS || tree_full(cx, len))
		return cx->sink;
	if (n->nkids == n->capkids)
	{
		n->capkids = n->capkids ? n->capkids * 2 : 8;
		SIFT_REGROW_IN(cx->tree, n->kid, n->capkids * sizeof(SNode *));
	}
	{
		char	   *name = pnstrdup(key, len);
		SNode	   *k = node_new(cx, name);

		pfree(name);
		memmove(n->kid + lo + 1, n->kid + lo, (n->nkids - lo) * sizeof(SNode *));
		n->nkids++;
		return n->kid[lo] = k;
	}
}

static void
skip_container(JsonbIterator **it)
{
	JsonbValue	v;
	JsonbIteratorToken tok;
	int			level = 1;

	while (level > 0 && (tok = JsonbIteratorNext(it, &v, true)) != WJB_DONE)
	{
		if (tok == WJB_BEGIN_OBJECT || tok == WJB_BEGIN_ARRAY)
			level++;
		else if (tok == WJB_END_OBJECT || tok == WJB_END_ARRAY)
			level--;
	}
}

static void value(Ctx *cx, SNode *n, JsonbIterator **it, JsonbIteratorToken tok, JsonbValue *v, int depth);

/* the members or elements of the container the iterator has just opened, up to its end */
static void
container(Ctx *cx, SNode *n, JsonbIterator **it, bool isobj, int depth)
{
	JsonbValue	v;
	JsonbIteratorToken tok;

	check_stack_depth();
	CHECK_FOR_INTERRUPTS();
	while ((tok = JsonbIteratorNext(it, &v, false)) != WJB_DONE)
	{
		if (tok == WJB_END_OBJECT || tok == WJB_END_ARRAY)
			return;
		if (isobj)
		{
			JsonbValue	val;
			SNode	   *k;

			if (tok != WJB_KEY)
				continue;
			if (v.val.string.len == 0)
			{
				tok = JsonbIteratorNext(it, &val, false);
				if (tok == WJB_BEGIN_OBJECT || tok == WJB_BEGIN_ARRAY)
					skip_container(it);
				continue;
			}
			k = kid_find(cx, n, v.val.string.val, v.val.string.len);
			tok = JsonbIteratorNext(it, &val, false);
			value(cx, k, it, tok, &val, depth + 1);
		}
		else
		{
			if (n->elem == NULL && !tree_full(cx, 0))
				n->elem = node_new(cx, NULL);
			value(cx, n->elem ? n->elem : cx->sink, it, tok, &v, depth + 1);
		}
	}
}

static void
value(Ctx *cx, SNode *n, JsonbIterator **it, JsonbIteratorToken tok, JsonbValue *v, int depth)
{
	n->seen++;
	if (tok == WJB_BEGIN_OBJECT)
	{
		n->nobj++;
		if (depth >= SIFT_SHRED_MAX_STEPS)
			skip_container(it);
		else
			container(cx, n, it, true, depth);
		return;
	}
	if (tok == WJB_BEGIN_ARRAY)
	{
		n->narr++;
		if (depth >= SIFT_SHRED_MAX_STEPS)
			skip_container(it);
		else
			container(cx, n, it, false, depth);
		return;
	}
	switch (v->type)
	{
		case jbvNull:
			n->nnull++;
			break;
		case jbvBool:
			n->nbool++;
			break;
		case jbvString:
			n->ntext++;
			n->textbytes += v->val.string.len;
			break;
		case jbvNumeric:
			{
				/* numeric_out keeps the scale of the text: 5.0 is not an integer, as for the shredder */
				char	   *s = DatumGetCString(DirectFunctionCall1(numeric_out, NumericGetDatum(v->val.numeric)));
				bool		integral = strpbrk(s, ".eE") == NULL;

				if (integral)
				{
					char	   *end;
					int64		x;

					errno = 0;
					x = strtoll(s, &end, 10);
					if (errno == ERANGE || *end != '\0')
						n->nfloat++;
					else
					{
						n->nint++;
						n->big |= x > PG_INT32_MAX || x < PG_INT32_MIN;
					}
				}
				else
					n->nfloat++;
				pfree(s);
			}
			break;
		default:
			break;
	}
}

typedef enum Shape
{
	SH_NONE,
	SH_SCALAR,
	SH_OBJECT,
	SH_ARRAY
} Shape;

static Shape
shape_of(const SNode *n)
{
	uint32		scalar = n->nbool + n->nint + n->nfloat + n->ntext,
				live = n->seen - n->nnull;

	if (live == 0)
		return SH_NONE;
	if (scalar * 100 >= (uint64) live * SHAPE_PCT)
		return SH_SCALAR;
	if (n->nobj * 100 >= (uint64) live * SHAPE_PCT)
		return SH_OBJECT;
	if (n->narr * 100 >= (uint64) live * SHAPE_PCT)
		return SH_ARRAY;
	return SH_NONE;
}

/* the type name of a scalar node; every kind of value the node saw decides it, so that no value overflows */
static const char *
scalar_type(const SNode *n)
{
	if (n->ntext > 0)
		return n->nbool + n->nint + n->nfloat > 0 ? "astext" : "text";
	if (n->nbool > 0)
		return n->nint + n->nfloat > 0 ? "astext" : "bool";
	if (n->nfloat > 0)
		return "float8";
	return n->big ? "int8" : "int4";
}

static bool
bare_key(const char *k)
{
	if (*k == '\0')
		return false;
	for (; *k; k++)
		if (!sift_shred_bare_char((unsigned char) *k))
			return false;
	return true;
}

static void
append_key(StringInfo s, const char *k)
{
	if (bare_key(k))
	{
		appendStringInfoString(s, k);
		return;
	}
	appendStringInfoChar(s, '"');
	for (; *k; k++)
	{
		if (*k == '"')
			appendStringInfoChar(s, '"');
		appendStringInfoChar(s, *k);
	}
	appendStringInfoChar(s, '"');
}

static int
cmp_kid(const void *a, const void *b)
{
	const SNode *x = *(SNode *const *) a,
			   *y = *(SNode *const *) b;

	if (x->seen != y->seen)
		return x->seen > y->seen ? -1 : 1;
	return strcmp(x->name, y->name);
}

static bool
add_item(StringInfo out, const char *item, int max_bytes)
{
	int			sep = out->len ? 2 : 0;
	int			len = strlen(item);

	if (out->len + sep + len > max_bytes)
		return false;
	appendStringInfo(out, "%s%s", out->len ? ", " : "", item);
	return true;
}

static void emit(Ctx *cx, SNode *n, const char *prefix, bool group, int steps, int max_bytes, StringInfo out);

/* the elements of the arrays at path: scalars as a list, objects as a group (whose keys are not arrays: sift_col holds one level of them) */
static void
emit_array(Ctx *cx, SNode *k, const char *path, int steps, int max_bytes, StringInfo out)
{
	Shape		es = k->elem != NULL ? shape_of(k->elem) : SH_NONE;

	if (steps + 1 > SIFT_SHRED_MAX_STEPS)
		return;
	if (es == SH_SCALAR && cx->ncols < MAX_COLS)
	{
		if (add_item(out, psprintf("%s[] %s", path, scalar_type(k->elem)), max_bytes))
			cx->ncols++;
	}
	else if (es == SH_OBJECT && cx->ngroups < MAX_GROUPS && steps + 2 <= SIFT_SHRED_MAX_STEPS)
	{
		StringInfoData inner;
		int			cols = cx->ncols;
		int			overhead = (out->len ? 2 : 0) + strlen(path) + 4;
		int			inner_budget = max_bytes - out->len - overhead;

		if (inner_budget <= 0)
			return;
		initStringInfo(&inner);
		cx->ngroups++;
		emit(cx, k->elem, "", true, steps + 1, inner_budget, &inner);
		if (inner.len > 0 && add_item(out, psprintf("%s[]{%s}", path, inner.data), max_bytes))
			;
		else
		{
			cx->ngroups--;
			cx->ncols = cols;
		}
	}
}

/* the keys of object n below prefix: scalars as typed paths, objects flat below their path, arrays as lists or groups (not inside a group) */
static void
emit(Ctx *cx, SNode *n, const char *prefix, bool group, int steps, int max_bytes, StringInfo out)
{
	bool		wild = n->nkids > WILD_KEYS && prefix[0] != '\0' && steps + 1 <= SIFT_SHRED_MAX_STEPS;
	const char *wtype = NULL;

	if (steps >= SIFT_SHRED_MAX_STEPS)
		return;
	for (int i = 0; wild && i < n->nkids; i++)
	{
		const char *t = shape_of(n->kid[i]) == SH_SCALAR ? scalar_type(n->kid[i]) : NULL;

		if (t == NULL || (wtype != NULL && strcmp(t, wtype) != 0))
			wild = false;
		wtype = wtype ? wtype : t;
	}
	if (wild && wtype != NULL)
	{
		if (cx->ncols < MAX_COLS && add_item(out, psprintf("%s.* %s", prefix, wtype), max_bytes))
			cx->ncols++;
		return;
	}
	qsort(n->kid, n->nkids, sizeof(SNode *), cmp_kid);
	for (int i = 0; i < n->nkids; i++)
	{
		SNode	   *k = n->kid[i];
		StringInfoData path;
		Shape		sh = shape_of(k);

		if (sh == SH_NONE || k->name[0] == '\0' || (uint64) (k->seen - k->nnull) * 1000 < (uint64) n->seen * RARE_PERMILLE ||
			(sh == SH_SCALAR && k->ntext > 0 && k->textbytes > (uint64) k->ntext * TEXT_AVG))
			continue;
		initStringInfo(&path);
		if (prefix[0] != '\0')
			appendStringInfo(&path, "%s.", prefix);
		append_key(&path, k->name);
		if (sh == SH_SCALAR && cx->ncols < MAX_COLS)
		{
			if (add_item(out, psprintf("%s %s", path.data, scalar_type(k)), max_bytes))
				cx->ncols++;
		}
		else if (sh == SH_OBJECT)
			emit(cx, k, path.data, group, steps + 1, max_bytes, out);
		else if (sh == SH_ARRAY && !group)
			emit_array(cx, k, path.data, steps + 1, max_bytes, out);
	}
}

static bool
suggest_doc(Ctx *cx, SNode *root, TupleTableSlot *slot, AttrNumber attno, MemoryContext doc_cx)
{
	bool		isnull;
	Datum		d = slot_getattr(slot, attno, &isnull);
	MemoryContext old;
	JsonbIterator *it;
	JsonbValue	v;
	JsonbIteratorToken tok;

	CHECK_FOR_INTERRUPTS();
	if (isnull)
		return false;
	old = MemoryContextSwitchTo(doc_cx);
	it = JsonbIteratorInit(&DatumGetJsonbP(d)->root);
	tok = JsonbIteratorNext(&it, &v, false);
	if (tok == WJB_BEGIN_OBJECT || tok == WJB_BEGIN_ARRAY)
	{
		root->seen++;
		root->nobj += tok == WJB_BEGIN_OBJECT;
		root->narr += tok == WJB_BEGIN_ARRAY;
		container(cx, root, &it, tok == WJB_BEGIN_OBJECT, 1);
		cx->docs++;
	}
	MemoryContextSwitchTo(old);
	MemoryContextReset(doc_cx);
	return tok == WJB_BEGIN_OBJECT || tok == WJB_BEGIN_ARRAY;
}

static void
suggest_sample(Ctx *cx, SNode *root, Relation heap, AttrNumber attno, int count,
			   MemoryContext doc_cx, const SiftColSample *sample)
{
	TupleTableSlot *slot = MakeSingleTupleTableSlot(RelationGetDescr(heap), &TTSOpsHeapTuple);
	int			quota = (count + Max(sample->nranges, 1) - 1) / Max(sample->nranges, 1);
	int			range = -1, got = 0;

	for (int i = 0; i < sample->nrows && cx->docs < count; i++)
	{
		const SiftColSampleRow *row = &sample->rows[i];

		if (row->range != range)
		{
			range = row->range;
			got = 0;
		}
		if (got < quota)
		{
			ExecStoreHeapTuple(row->tuple, slot, false);
			got += suggest_doc(cx, root, slot, attno, doc_cx);
		}
	}
	ExecDropSingleTupleTableSlot(slot);
}

static void
suggest_heap(Ctx *cx, SNode *root, Relation rel, AttrNumber attno, int count, MemoryContext doc_cx)
{
	BlockNumber nblocks = RelationGetNumberOfBlocks(rel);
	bool		heap = rel->rd_tableam == GetHeapamTableAmRoutine();
	int			nchunks = heap ? (int) Min(SAMPLE_CHUNKS, nblocks) : 1;
	Snapshot	snap = GetActiveSnapshot();
	TupleTableSlot *slot = table_slot_create(rel, NULL);

	for (int c = 0; c < nchunks && cx->docs < count; c++)
	{
		BlockNumber start = (BlockNumber) ((uint64) c * nblocks / nchunks),
					len = Min(CHUNK_BLOCKS, Max(1, nblocks / nchunks));
		int			quota = (count + nchunks - 1) / nchunks, got = 0;
		TableScanDesc scan = table_beginscan_strat(rel, snap, 0, NULL, true, false);

		if (heap)
			heap_setscanlimits(scan, start, len);
		while (got < quota && table_scan_getnextslot(scan, ForwardScanDirection, slot))
			got += suggest_doc(cx, root, slot, attno, doc_cx);
		table_endscan(scan);
	}
	ExecDropSingleTupleTableSlot(slot);
}

/*
 * The spec of column col (attribute attno of heap) read from sample of its documents; NULL when no key qualifies. *ncols and *ngroups count what earlier calls
 * of the same index took of the limits of a spec. The caller holds a lock and a snapshot.
 */
char *
sift_col_suggest_spec(Relation rel, AttrNumber attno, const char *col, int count, int *ncols, int *ngroups, const SiftColSample *sample)
{
	Ctx			cx = {.tree = sift_mem_allocset_create(CurrentMemoryContext, "sift suggest paths"), .ncols = *ncols, .ngroups = *ngroups};
	MemoryContext doc_cx = AllocSetContextCreate(CurrentMemoryContext, "sift suggest document", ALLOCSET_SMALL_SIZES);
	SNode	   *root;
	StringInfoData out;
	char	   *result;

	sift_mem_init_sub(&cx.mt, "col_suggest", cx.tree, false, sift_mem_budget_bytes(SIFT_BUDGET_WORK_MEM, 1, 1));
	root = node_new(&cx, NULL);
	cx.sink = node_new(&cx, NULL);
	if (sample != NULL)
		suggest_sample(&cx, root, rel, attno, count, doc_cx, sample);
	else
		suggest_heap(&cx, root, rel, attno, count, doc_cx);
	initStringInfo(&out);
	{
		StringInfoData col_prefix;

		initStringInfo(&col_prefix);
		append_key(&col_prefix, col);
		/* a document that is an array of objects or scalars is a list or a group at the column's own path */
		if (shape_of(root) == SH_ARRAY)
			emit_array(&cx, root, col_prefix.data, 1, SIFT_SHRED_MAX_SPEC_BYTES, &out);
		else
			emit(&cx, root, col_prefix.data, false, 1, SIFT_SHRED_MAX_SPEC_BYTES, &out);
	}
	result = out.data;
	if (result[0] != '\0')
	{
		/* the answer is a spec the option accepts: a spec the parser refuses is a bug here, not in the documents */
		(void) sift_shred_spec_parse(result);
	}
	MemoryContextDelete(doc_cx);
	MemoryContextDelete(cx.tree);
	*ncols = cx.ncols;
	*ngroups = cx.ngroups;
	return result[0] == '\0' ? NULL : result;
}

Datum
sift_col_suggest_paths(PG_FUNCTION_ARGS)
{
	Oid			relid;
	int			sample = PG_ARGISNULL(2) ? 2000 : PG_GETARG_INT32(2);
	char	   *col;
	Relation	rel;
	AttrNumber	attno;
	int			ncols = 0,
				ngroups = 0;
	char	   *result;

	SIFT_ARG_REQUIRED(0, "sift.suggest_paths", "rel");
	SIFT_ARG_REQUIRED(1, "sift.suggest_paths", "column_name");
	relid = sift_rel_must_exist(PG_GETARG_OID(0));
	col = text_to_cstring(PG_GETARG_TEXT_PP(1));
	if (sample < 1 || sample > 100000)
		ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("sample must be between 1 and 100000")));
	rel = table_open(relid, AccessShareLock);
	if (rel->rd_rel->relkind != RELKIND_RELATION && rel->rd_rel->relkind != RELKIND_MATVIEW)
		ereport(ERROR, (errcode(ERRCODE_WRONG_OBJECT_TYPE), errmsg("\"%s\" is not a table", RelationGetRelationName(rel))));
	if (pg_class_aclcheck(relid, GetUserId(), ACL_SELECT) != ACLCHECK_OK)
		aclcheck_error(ACLCHECK_NO_PRIV, get_relkind_objtype(rel->rd_rel->relkind), RelationGetRelationName(rel));
	if (check_enable_rls(relid, InvalidOid, false) == RLS_ENABLED)
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("\"%s\" has row-level security", RelationGetRelationName(rel)),
						errhint("Declare the paths by hand: the documents are not read past a policy.")));
	attno = get_attnum(relid, col);
	if (attno == InvalidAttrNumber)
		ereport(ERROR, (errcode(ERRCODE_UNDEFINED_COLUMN), errmsg("column \"%s\" does not exist", col)));
	if (TupleDescAttr(RelationGetDescr(rel), attno - 1)->atttypid != JSONBOID)
		ereport(ERROR, (errcode(ERRCODE_DATATYPE_MISMATCH), errmsg("column \"%s\" is not jsonb", col)));
	if (sift_attr_is_virtual(TupleDescAttr(RelationGetDescr(rel), attno - 1)))
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("column \"%s\" is a virtual generated column: no row stores its documents", col),
						errhint("Ask for the paths of the column it is computed from.")));
	result = sift_col_suggest_spec(rel, attno, col, sample, &ncols, &ngroups, NULL);
	/* the answer is a spec the option accepts: a spec the parser refuses is a bug here, not in the documents */
	if (result != NULL)
		(void) sift_shred_spec_parse(result);
	table_close(rel, AccessShareLock);
	if (result == NULL)
		PG_RETURN_NULL();
	PG_RETURN_TEXT_P(cstring_to_text(result));
}
