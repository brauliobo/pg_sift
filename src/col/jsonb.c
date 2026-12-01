/*
 * col/jsonb.c - the jsonb attributes of a sift_col index: the "paths" reloption is parsed by the shredder
 * (col/shred/shred.h), whose columns and groups become the index's leaves, and every tuple's jsonb values are shredded into the rows the engine
 * stores. One level of arrays and objects is held: a list (key[]) or map (key.*) group becomes a GROUP leaf with the group's columns as
 * children; a map also gets the member name as a text child. A path inside an array inside another (a[].b[].c) is no leaf: it stays in the
 * jsonb column, which a query that reads it takes from the heap with the normal plan.
 */
#include "postgres.h"

#include "access/htup_details.h"
#include "lib/ilist.h"
#include "storage/ipc.h"
#include "catalog/pg_type.h"
#include "utils/jsonb.h"
#include "utils/lsyscache.h"
#include "utils/rel.h"
#include "utils/syscache.h"

#include "col/am.h"
#include "col/api/predicate.h"
#include "col/shred/pg.h"

typedef enum LeafKind
{
	LEAF_ROOT_COL,				/* a column of the root group */
	LEAF_GROUP,					/* a list or map */
	LEAF_CHILD_COL,				/* a column of a group */
	LEAF_MAP_KEY,				/* the member name of a map */
	LEAF_PRESENT				/* the document itself: true, NULL where it is SQL NULL */
} LeafKind;

typedef struct ShredLeaf
{
	SiftColDef	def;			/* parent relative to the attribute's first leaf */
	LeafKind	kind;
	int			col;			/* shredder column */
	int			group;			/* shredder group */
} ShredLeaf;

typedef struct ShredAttr
{
	char	   *name;
	int			attno;
	int			n;
	ShredLeaf  *leaf;
	bool		array;			/* a native array of a type sift_shred_array_elem_ok: its elements are a list of the spec */
	int			base;			/* leaves of the attribute before the first of the spec (the images of an array) */
	bool		image;			/* its entry in the spec begins with '+': the whole-array image is kept beside the elements */
} ShredAttr;

struct SiftColShredAdapter
{
	SiftShredSpec *spec;
	SiftShred  *sh;				/* created by the first row shredded (shred_of) */
	MemoryContext mcxt;			/* the parent of the shredder: the owner of the adapter */
	bool		keep_payloads;
	int			natts;
	ShredAttr  *attr;			/* [natts + 1] */
	char	  **attname;		/* [natts + 1] */
};

/* The first key of a canonical path (a.b[].c: a), unquoted */
static char *
leading_key(const char *path)
{
	StringInfoData b;
	const char *p = path;

	initStringInfo(&b);
	if (*p == '"')
	{
		for (p++; *p; p++)
		{
			if (*p == '"' && p[1] == '"')
				p++;
			else if (*p == '"')
				break;
			appendStringInfoChar(&b, *p);
		}
	}
	else
		for (; *p && *p != '.' && *p != '['; p++)
			appendStringInfoChar(&b, *p);
	return b.data;
}

static int
attr_of(const SiftColShredAdapter *a, const char *path)
{
	char	   *key = leading_key(path);

	for (int i = 1; i <= a->natts; i++)
		if (a->attr[i].name && strcmp(a->attr[i].name, key) == 0)
			return i;
	ereport(ERROR,
			(errcode(ERRCODE_INVALID_PARAMETER_VALUE),
			 errmsg("the paths option names \"%s\", which is not a jsonb column of the index", key),
			 errhint("A path starts with the name of an indexed jsonb column.")));
	return 0;
}

static void
leaf_type(SiftShredType t, uint8 *store, uint8 *type)
{
	switch (t)
	{
		case SIFT_SHRED_BOOL:
			*store = SIFT_COLS_INT, *type = SIFT_COLT_BOOL;
			break;
		case SIFT_SHRED_INT2:
			*store = SIFT_COLS_INT, *type = SIFT_COLT_INT2;
			break;
		case SIFT_SHRED_INT4:
			*store = SIFT_COLS_INT, *type = SIFT_COLT_INT4;
			break;
		case SIFT_SHRED_INT8:
			*store = SIFT_COLS_INT, *type = SIFT_COLT_INT8;
			break;
		case SIFT_SHRED_FLOAT4:
			*store = SIFT_COLS_F4, *type = SIFT_COLT_FLOAT4;
			break;
		case SIFT_SHRED_FLOAT8:
			*store = SIFT_COLS_F8, *type = SIFT_COLT_FLOAT8;
			break;
		case SIFT_SHRED_TEXT:
		case SIFT_SHRED_ASTEXT:
			*store = SIFT_COLS_STR, *type = SIFT_COLT_TEXT;
			break;
	}
}

static ShredLeaf *
add_leaf(ShredAttr *at, LeafKind kind, int parent, uint8 kind_def, const char *path, int col, int group)
{
	ShredLeaf  *l = &at->leaf[at->n++];

	memset(l, 0, sizeof(*l));
	l->kind = kind;
	l->col = col;
	l->group = group;
	l->def = (SiftColDef) {.parent = parent,.kind = kind_def,.path = path};
	return l;
}

static void
add_column(const SiftColShredAdapter *a, ShredAttr *at, int c, int parent, LeafKind kind, int group)
{
	const SiftShredColDef *cd = &a->spec->cols[c];
	ShredLeaf  *l = add_leaf(at, kind, parent, SIFT_COLK_SCALAR, pstrdup(cd->name), c, group);

	leaf_type(cd->type, &l->def.store, &l->def.type);
	if (cd->type == SIFT_SHRED_ASTEXT)
		l->def.flags |= SIFT_COLD_ASTEXT;
}

static void
add_group(const SiftColShredAdapter *a, ShredAttr *at, int g)
{
	const SiftShredGroupDef *gd = &a->spec->groups[g];
	int			gid = at->n;
	ShredLeaf  *l;

	l = add_leaf(at, LEAF_GROUP, -1, SIFT_COLK_GROUP, pstrdup(gd->name), -1, g);
	l->def.store = SIFT_COLS_INT;
	l->def.type = SIFT_COLT_INT8;
	if (gd->kind == SIFT_SHRED_MAP)
	{
		l = add_leaf(at, LEAF_MAP_KEY, gid, SIFT_COLK_SCALAR, psprintf("%s#key", gd->name), -1, g);
		l->def.store = SIFT_COLS_STR;
		l->def.type = SIFT_COLT_TEXT;
	}
	for (int i = 0; i < gd->ncols; i++)
		add_column(a, at, gd->cols[i], gid, LEAF_CHILD_COL, g);
}

/*
 * The entry of an array column that begins with '+' ('+tags[] text, ids[] int4') keeps the image of the array beside its elements; the mark is the build's
 * choice for a column whose arrays repeat (col/f1/keycols/keycols.c) and is stored with the paths. Returns the spec without the marks and sets ShredAttr.image.
 */
static char *
take_image_marks(const char *paths, ShredAttr *attr, int natts)
{
	char	   *out = palloc(strlen(paths) + 1);
	int			n = 0,
				depth = 0;
	bool		start = true;

	for (const char *p = paths; *p; p++)
	{
		if (*p == '{')
			depth++;
		else if (*p == '}')
			depth--;
		if (start && depth == 0 && *p == '+')
		{
			const char *name = p + 1 + strspn(p + 1, " ");
			size_t		len = strcspn(name, "[ ");

			for (int i = 1; i <= natts; i++)
				if (attr[i].array && strlen(attr[i].name) == len && strncmp(attr[i].name, name, len) == 0)
					attr[i].image = true;
			continue;
		}
		if (*p != ' ')
			start = (*p == ',' && depth == 0) || (start && *p == '+');
		out[n++] = *p;
	}
	out[n] = '\0';
	return out;
}

/* The adapter of a paths specification over the first natts attributes of desc (the jsonb ones are the columns it may name) */
SiftColShredAdapter *
sift_col_shred_create_for(MemoryContext mcxt, TupleDesc desc, int natts, const char *paths)
{
	MemoryContext old = MemoryContextSwitchTo(mcxt);
	SiftColShredAdapter *a = palloc0(sizeof(SiftColShredAdapter));
	const SiftShredSpec *spec;

	a->natts = natts;
	a->mcxt = mcxt;
	a->attr = palloc0((a->natts + 1) * sizeof(ShredAttr));
	for (int i = 1; i <= a->natts; i++)
	{
		Oid			typid = TupleDescAttr(desc, i - 1)->atttypid;
		bool		array = sift_shred_array_elem_ok(get_element_type(typid));

		if (typid == JSONBOID || array)
		{
			a->attr[i].name = pstrdup(NameStr(TupleDescAttr(desc, i - 1)->attname));
			a->attr[i].attno = i;
			a->attr[i].array = array;
		}
	}
	a->spec = sift_shred_spec_parse_one_level(take_image_marks(paths, a->attr, a->natts));
	spec = a->spec;
	SIFT_INVARIANT(spec->ngroups >= 1 && spec->groups[0].kind == SIFT_SHRED_ROOT, "sift_col: the shredder spec has no root group");
	for (int i = 1; i <= a->natts; i++)
		a->attr[i].leaf = palloc0((spec->ncols + spec->ngroups * 2 + 2) * sizeof(ShredLeaf));
	for (int c = 0; c < spec->ncols; c++)
		if (spec->cols[c].group == 0)
			add_column(a, &a->attr[attr_of(a, spec->cols[c].name)], c, -1, LEAF_ROOT_COL, 0);
	for (int g = 1; g < spec->ngroups; g++)
		add_group(a, &a->attr[attr_of(a, spec->groups[g].name)], g);
	MemoryContextSwitchTo(old);
	return a;
}

SiftColShredAdapter *
sift_col_shred_create(MemoryContext mcxt, Relation index, uint32 present)
{
	const char *paths = sift_col_options_paths(index);
	SiftColShredAdapter *a;

	if (paths[0] == '\0')
		return NULL;
	paths = pstrdup(paths);
	a = sift_col_shred_create_for(mcxt, RelationGetDescr(index), IndexRelationGetNumberOfAttributes(index), paths);
	for (int i = 1; i <= a->natts; i++)
		if (a->attr[i].n > 0 && !a->attr[i].array && (present >> i & 1))
		{
			ShredLeaf  *l = add_leaf(&a->attr[i], LEAF_PRESENT, -1, SIFT_COLK_SCALAR, MemoryContextStrdup(mcxt, psprintf("%s#present", a->attr[i].name)), -1, -1);

			l->def.store = SIFT_COLS_INT;
			l->def.type = SIFT_COLT_BOOL;
		}
	return a;
}

#ifdef SIFT_TESTING
bool		sift_test_col_no_present = false;
#endif

/* An index at the limit of leaves goes without the presence leaf of a column rather than fail: the leaf is the last one of its attribute */
bool
sift_col_shred_drop_present(SiftColShredAdapter *a, int attno)
{
	ShredAttr  *at = &a->attr[attno];

	if (at->n == 0 || at->leaf[at->n - 1].kind != LEAF_PRESENT)
		return false;
	at->n--;
	return true;
}

/*
 * The attributes (bit a, 1-based) that have a presence leaf: the jsonb columns of the index with paths whose column of the table may hold a NULL (no NOT NULL
 * constraint; an index expression counts as nullable), which is what CREATE INDEX and REINDEX write; SIFT_COL_PRESENT_ALL is every jsonb column. The layout of an index
 * that exists is the one its metapage hash says (col/am/rel.c tries the three of them), so ALTER TABLE .. SET NOT NULL and an index built before the leaf change
 * nothing. A CHECK or a domain that forbids NULL is not seen.
 */
uint32
sift_col_present_attrs(Relation index, SiftColPresent which)
{
	uint32		mask = 0;

	if (which == SIFT_COL_PRESENT_NONE)
		return 0;
#ifdef SIFT_TESTING
	if (which == SIFT_COL_PRESENT_NULLABLE && sift_test_col_no_present)
		return 0;
#endif
	for (int i = 0; i < IndexRelationGetNumberOfAttributes(index) && i < 31; i++)
	{
		AttrNumber	col = index->rd_index->indkey.values[i];
		bool		nullable = true;

		if (TupleDescAttr(RelationGetDescr(index), i)->atttypid != JSONBOID)
			continue;
		if (which == SIFT_COL_PRESENT_NULLABLE && col != 0)
		{
			HeapTuple	tp = SearchSysCache2(ATTNUM, ObjectIdGetDatum(index->rd_index->indrelid), Int16GetDatum(col));

			if (HeapTupleIsValid(tp))
			{
				nullable = !((Form_pg_attribute) GETSTRUCT(tp))->attnotnull;
				ReleaseSysCache(tp);
			}
		}
		if (nullable)
			mask |= 1U << (i + 1);
	}
	return mask;
}

int
sift_col_shred_nleaves(const SiftColShredAdapter *a, int attno)
{
	return a->attr[attno].n;
}

void
sift_col_shred_leaf(const SiftColShredAdapter *a, int attno, int i, SiftColDef *def)
{
	*def = a->attr[attno].leaf[i].def;
	if (def->parent >= 0)
		def->parent += a->attr[attno].base;
}

typedef struct ShredKeysCleanup
{
	dlist_node	link;
	MemoryContextCallback reset;
	SiftShred  *shred;
} ShredKeysCleanup;

static dlist_head live_shred_keys = DLIST_STATIC_INIT(live_shred_keys);

static void
shred_keys_unlink(void *arg)
{
	ShredKeysCleanup *entry = arg;

	dlist_delete(&entry->link);
}

static void
shred_keys_at_exit(int code, Datum arg)
{
	dlist_iter	it;

	dlist_foreach(it, &live_shred_keys)
		sift_shred_reset_keys(dlist_container(ShredKeysCleanup, link, it.cur)->shred);
}

static void
track_shred_keys(SiftShred *sh)
{
	static bool hooked;
	ShredKeysCleanup *entry = MemoryContextAlloc(sh->mcxt, sizeof(*entry));

	if (!hooked)
	{
		before_shmem_exit(shred_keys_at_exit, 0);
		hooked = true;
	}
	entry->shred = sh;
	entry->reset = (MemoryContextCallback) {.func = shred_keys_unlink,.arg = entry};
	dlist_push_head(&live_shred_keys, &entry->link);
	MemoryContextRegisterResetCallback(sh->mcxt, &entry->reset);
}

/* MEM[MEM-IDLE-16]: lazy shredder ctx + frames + cdict (0 B for an index that is only read; ~5 KB on the first row shredded; lives as long as its owner) */
static SiftShred *
shred_of(SiftColShredAdapter *a)
{
	if (a->sh == NULL)
	{
		MemoryContext old = MemoryContextSwitchTo(a->mcxt);

		a->sh = sift_shred_create(a->spec, NULL, true);
		MemoryContextSwitchTo(old);
		for (int g = 1; g < a->spec->ngroups; g++)
			if (a->spec->groups[g].kind == SIFT_SHRED_MAP)
			{
				track_shred_keys(a->sh);
				break;
			}
		if (a->keep_payloads)
			a->sh->pay_fn = sift_shred_pay_jsonb;
	}
	return a->sh;
}

/* A value a leaf cannot hold is kept as the payload of its slot (SiftColValue.xp), as a jsonb datum: what a part of format major 2 keeps in the exceptions of its granules */
void
sift_col_shred_reset_keys(SiftColShredAdapter *a)
{
	if (a != NULL && a->sh != NULL)
		sift_shred_reset_keys(a->sh);
}

void
sift_col_shred_keep_payloads(SiftColShredAdapter *a)
{
	a->keep_payloads = true;
	if (a->sh != NULL)
		a->sh->pay_fn = sift_shred_pay_jsonb;
}

/* does the array attribute keep its image beside its elements */
bool
sift_col_shred_keeps_image(const SiftColShredAdapter *a, int attno)
{
	return a->attr[attno].image;
}

/* The leaves of an array attribute that come before the spec's: the spec's parents and rows move up by them */
void
sift_col_shred_set_base(SiftColShredAdapter *a, int attno, int base)
{
	a->attr[attno].base = base;
}

/* What an overflowing slot stood for, copied for the row (NULL: the walk kept none) */
static void
keep_payload(SiftColValue *v, const SiftShredDoc *doc, int32 key, uint32 slot)
{
	uint8		tag;
	const char *p = sift_shred_pay(doc, key, slot, &v->xplen, &tag);

	if (p == NULL)
		return;
	v->xp = memcpy(palloc(v->xplen), p, v->xplen);
	v->tag = tag;
}

static void
set_value(SiftColValue *v, const SiftShredDoc *doc, const char *text, const SiftShredCol *col, SiftShredType type, uint32 i)
{
	memset(v, 0, sizeof(*v));
	v->tag = col->tag[i];
	switch (col->state[i])
	{
		case SIFT_SHRED_ABSENT:
		case SIFT_SHRED_NULL:
			v->isnull = true;
			return;
		case SIFT_SHRED_OVERFLOW:
			v->isnull = v->overflow = true;
			keep_payload(v, doc, col - doc->col, i);
			return;
		default:
			break;
	}
	switch (type)
	{
		case SIFT_SHRED_FLOAT4:
		case SIFT_SHRED_FLOAT8:
			v->v.f = col->val[i].f;
			break;
		case SIFT_SHRED_TEXT:
		case SIFT_SHRED_ASTEXT:
			v->v.s = text + col->val[i].s.off;
			v->len = col->val[i].s.len;
			break;
		default:
			v->v.i = col->val[i].i;
	}
}

static void
set_key(SiftColValue *v, const SiftShred *sh, uint32 id)
{
	uint32		len;
	const char *s = id == SIFT_SHRED_NO_KEY ? NULL : sift_cdict_str(sh->dict, id, &len);

	memset(v, 0, sizeof(*v));
	if (s == NULL)
		v->isnull = v->overflow = true;
	else
	{
		v->v.s = s;
		v->len = len;
	}
}

/* The group's own value in the row (its element count) and the children's elements */
static void
fill_group(SiftColShredAdapter *a, const ShredAttr *at, int gl, SiftColRow *row, int first, const char *text, MemoryContext mcxt)
{
	const ShredLeaf *gleaf = &at->leaf[gl];
	const SiftShredGroup *grp = &shred_of(a)->doc.grp[gleaf->group];
	SiftColValue *gv = &row->val[first + gl];
	uint32		n = grp->n;

	memset(gv, 0, sizeof(*gv));
	if (grp->lstate[0] != SIFT_SHRED_VALUE)
	{
		gv->isnull = true;
		gv->overflow = grp->lstate[0] == SIFT_SHRED_OVERFLOW;
		gv->tag = grp->ltag[0];
		if (gv->overflow)
			keep_payload(gv, &shred_of(a)->doc, -(1 + gleaf->group), 0);
		return;
	}
	gv->v.i = n;
	for (int i = gl + 1; i < at->n && at->leaf[i].def.parent == gl; i++)
	{
		const ShredLeaf *l = &at->leaf[i];
		SiftColValue *e = MemoryContextAlloc(mcxt, Max(n, 1) * sizeof(SiftColValue));

		for (uint32 k = 0; k < n; k++)
		{
			if (l->kind == LEAF_MAP_KEY)
				set_key(&e[k], shred_of(a), grp->keyid[k]);
			else
				set_value(&e[k], &shred_of(a)->doc, text, &shred_of(a)->doc.col[l->col], a->spec->cols[l->col].type, k);
		}
		row->elem[first + i] = e;
	}
}

static void
shred_row_fill(SiftColShredAdapter *a, const Datum *values, const bool *isnull, SiftShredRecheck *rc)
{
	SiftShred  *sh = shred_of(a);

	if (rc)
		sift_shred_recheck_begin(rc);
	sift_shred_begin(sh);
	sift_shred_enter(sh, false);
	sift_shred_in_row(sh);
	for (int i = 1; i <= a->natts; i++)
	{
		SiftShredKey k;

		if (a->attr[i].n == 0 || isnull[i - 1])
			continue;
		k = sift_shred_key(sh, a->attr[i].name, strlen(a->attr[i].name));
		if (k == SIFT_SHRED_SKIP)
			continue;
		sh->ev = NULL;
		if (a->attr[i].array)
			sift_shred_array(sh, DatumGetArrayTypeP(values[i - 1]));
		else
			sift_shred_container_rc(sh, &DatumGetJsonbP(values[i - 1])->root, rc);
		if (k == SIFT_SHRED_STOP)
			break;
	}
	sift_shred_leave(sh);
	sift_shred_finish(sh);
}

void
sift_col_shred_row_rc(SiftColShredAdapter *a, const Datum *values, const bool *isnull, SiftColRow *row, const int *first,
					  MemoryContext mcxt, SiftShredRecheck *rc)
{
	SiftShred  *sh = shred_of(a);
	MemoryContext old = MemoryContextSwitchTo(mcxt);
	SiftShredLimits limits = sh->limits;
	const char *text;

	/* a row read again is the one SQL reads whole: the limits that keep a write from growing a unit without bound are wider */
	if (rc)
	{
		sh->limits.max_elems = Max(limits.max_elems, SIFT_SHRED_RECHECK_ELEMS);
		sh->limits.max_bytes = Max(limits.max_bytes, SIFT_SHRED_RECHECK_BYTES);
	}
	PG_TRY();
	{
		shred_row_fill(a, values, isnull, rc);
	}
	PG_FINALLY();
	{
		sh->limits = limits;
	}
	PG_END_TRY();
	text = sh->doc.ntext > 0 ? memcpy(palloc(sh->doc.ntext), sh->doc.text, sh->doc.ntext) : NULL;
	for (int i = 1; i <= a->natts; i++)
	{
		const ShredAttr *at = &a->attr[i];

		for (int l = 0; l < at->n; l++)
		{
			const ShredLeaf *lf = &at->leaf[l];

			if (lf->kind == LEAF_ROOT_COL)
				set_value(&row->val[first[i] + at->base + l], &sh->doc, text, &sh->doc.col[lf->col], a->spec->cols[lf->col].type, 0);
			else if (lf->kind == LEAF_GROUP)
				fill_group(a, at, l, row, first[i] + at->base, text, mcxt);
			else if (lf->kind == LEAF_PRESENT)
			{
				SiftColValue *v = &row->val[first[i] + at->base + l];

				memset(v, 0, sizeof(*v));
				v->isnull = isnull[i - 1];
				v->v.i = 1;
			}
		}
	}
	MemoryContextSwitchTo(old);
}

void
sift_col_shred_row(SiftColShredAdapter *a, const Datum *values, const bool *isnull, SiftColRow *row, const int *first, MemoryContext mcxt)
{
	sift_col_shred_row_rc(a, values, isnull, row, first, mcxt, NULL);
}

/* The recheck of the rows of the adapter's spec (col/shred/pg.h): how the query reads leaf i of attribute attno, a column or a list of the shredder */
SiftShredRecheck *
sift_col_shred_recheck_create(MemoryContext mcxt, const SiftColShredAdapter *a)
{
	return sift_shred_recheck_create(mcxt, a->spec);
}

void
sift_col_shred_recheck_set(SiftShredRecheck *rc, const SiftColShredAdapter *a, int attno, int i, uint8 mode)
{
	const ShredLeaf *l = &a->attr[attno].leaf[i - a->attr[attno].base];

	if (l->kind == LEAF_GROUP)
		rc->grp[l->group] = mode;
	else if (l->kind != LEAF_MAP_KEY && l->kind != LEAF_PRESENT)
		rc->col[l->col] = mode;
}

void
sift_col_shred_recheck_haskey(SiftShredRecheck *rc, const SiftColShredAdapter *a, int attno, int i, const char *key)
{
	sift_shred_recheck_haskey(rc, a->attr[attno].leaf[i - a->attr[attno].base].col, key);
}

void
sift_col_shred_recheck_member(SiftShredRecheck *rc, const SiftColShredAdapter *a, int attno, int i, const char *key, Oid cast)
{
	sift_shred_recheck_member(rc, a->attr[attno].leaf[i - a->attr[attno].base].col, key, cast);
}
