/*
 * col/f1/store_ops_member.c - a member of a map of a document (`(doc -> 'a' ->> 'k')::float8` of a map of numbers, `doc -> 'a' ->> 'k'` of a map of text, the map `doc.a.*` of the paths option)
 * as a column of a Format 1 source, read from the leaves of the map (col/f1/store_ops.h): the group leaf of the number of members of each row, and its two children, the key (a dictionary code) and the
 * value of each member.
 *
 * A row's member is the value of its leaf when the group is NULL (the document, the map or the key is no object member: `->>` of it is NULL), when the map has no member of the key, or when the member's
 * value is one the leaf holds (a number, or a string of a map of text) or a JSON null (NULL). The rows the leaves cannot hold are poison, and the source reads their value from the heap row, which gives PostgreSQL's answers and
 * errors: a map the shredder cut or whose shape it did not take (the group has an overflow bit), a member whose key it could not intern, and the member itself when its value is not one the leaf holds.
 */
/* check-memory: allow-allocs every array here follows the columns of one statement, not the rows of the table */
#include "postgres.h"

#include "fmgr.h"
#include "utils/builtins.h"
#include "utils/fmgrprotos.h"
#include "utils/jsonb.h"

#include "agg/engine.h"
#include "agg/vec.h"
#include "col/f1/store_ops.h"

struct SiftF1Member
{
	int			leaf[3];		/* the group, its key and its value */
	int			slot[3];		/* where the source reads them */
	const List *path;
	const char *key;
	Oid			typid;
	bool		jsonb_cast;
	bool		int_cast;
	const SiftSrcVec *vec[3];
	const void *dict_id;
	bool		text;			/* the values are strings (a dictionary code of the unit each), not float8 */
	bool		coded;			/* the key is in the dictionary of the unit, as code */
	uint32		code;
	uint64		poison[SIFT_VEC_WORDS];
};

static inline bool
bit_at(const uint64 *bits, uint32 i)
{
	return bits != NULL && ((bits[i >> 6] >> (i & 63)) & 1);
}

static int
child_of(const SiftSrcLayout *lay, int group, const char *name)
{
	for (int i = 0; i < lay->nleaves; i++)
		if (lay->leaf[i].parent == group && strcmp(lay->leaf[i].name, name) == 0)
			return i;
	return -1;
}

/* the values of a member the leaf holds as `->>` reads them: the float8 of a map of numbers, the strings of a map of text */
static bool
value_leaf(const SiftSrcLeaf *l)
{
	return l->vtype == SCV_F64 ? l->typid == FLOAT8OID && !l->astext : l->vtype == SCV_CODE && l->typid == TEXTOID;
}

int
sift_f1_member_value_leaf(const SiftSrcLayout *lay, int att, const List *path)
{
	for (int g = 0; g < lay->nleaves; g++)
	{
		const SiftSrcLeaf *l = &lay->leaf[g];
		const int	key = child_of(lay, g, "key"),
					value = child_of(lay, g, "value");

		if (l->kind != SCL_OBJECT || l->attno != att || l->parent >= 0 || list_length(l->path) != list_length(path) - 1 || !equal(list_copy_head(path, list_length(path) - 1), l->path))
			continue;
		if (key >= 0 && value >= 0 && lay->leaf[key].vtype == SCV_CODE && lay->leaf[value].kind == SCL_SCALAR && !lay->leaf[value].wide && value_leaf(&lay->leaf[value]))
			return value;
	}
	return -1;
}

SiftF1Member *
sift_f1_member_new(MemoryContext cx, const SiftSrcLayout *lay, int value_leaf, const List *path, Oid typid, bool jsonb_cast)
{
	SiftF1Member *m = MemoryContextAllocZero(cx, sizeof(SiftF1Member));
	const int	group = lay->leaf[value_leaf].parent;

	m->leaf[0] = group;
	m->leaf[1] = child_of(lay, group, "key");
	m->leaf[2] = value_leaf;
	m->path = path;
	m->key = strVal(llast(path));
	m->typid = typid;
	m->jsonb_cast = jsonb_cast;
	m->int_cast = typid == INT2OID || typid == INT4OID || typid == INT8OID;
	m->text = lay->leaf[value_leaf].vtype == SCV_CODE;
	return m;
}

bool
sift_f1_member_text(const SiftF1Member *m)
{
	return m->text;
}

int
sift_f1_member_leaf(const SiftF1Member *m, int part)
{
	return m->leaf[part];
}

void
sift_f1_member_bind(SiftF1Member *m, int part, int slot)
{
	m->slot[part] = slot;
}

/* the code of the key in the dictionary of the unit that is read: the dictionary is the same for the units that share it */
static void
find_code(SiftF1Member *m, const SiftSrcDict *dict)
{
	const size_t len = strlen(m->key);

	if (dict->id == m->dict_id && m->dict_id != NULL)
		return;
	m->dict_id = dict->id;
	m->coded = false;
	for (uint32 c = 0; c < dict->n && !m->coded; c++)
	{
		char		buf[SIFT_SRC_DICT_ENTRY];
		uint32		n;
		const char *s = sift_srcdict_str(dict, c, &n, buf);

		if (n == len && memcmp(s, m->key, len) == 0)
		{
			m->coded = true;
			m->code = c;
		}
	}
}

void
sift_f1_member_unit(SiftF1Member *m, const SiftSrcVec *read)
{
	for (int p = 0; p < 3; p++)
		m->vec[p] = &read[m->slot[p]];
	find_code(m, m->vec[1]->dict);
}

void
sift_f1_member_batch(SiftF1Member *m)
{
	memset(m->poison, 0, sizeof(m->poison));
}

/* the row at ordinal o of the unit has its member in the leaves: *el is the element of its value, -1 when it has none; false when the leaves cannot hold the row */
static bool
row_element(const SiftF1Member *m, uint32 o, int64 *el)
{
	const SiftSrcVec *group = m->vec[0],
			   *key = m->vec[1],
			   *val = m->vec[2];

	*el = -1;
	if (bit_at(group->ovf, o))
		return false;
	if (group->isnull != NULL && group->isnull[o])
		return true;
	if (group->eoff == NULL)
		return false;
	for (uint32 e = group->eoff[o]; e < group->eoff[o + 1]; e++)
	{
		if ((key->isnull != NULL && key->isnull[e]) || bit_at(key->ovf, e))
			return false;
		if (!m->coded || ((const uint32 *) key->data)[e] != m->code)
			continue;
		if (bit_at(val->ovf, e))
			return false;
		*el = val->isnull == NULL || !val->isnull[e] ? (int64) e : -1;
		return true;
	}
	return true;
}

static int64
int_datum_val(Oid typid, Datum d)
{
	return typid == INT2OID ? DatumGetInt16(d) : typid == INT4OID ? DatumGetInt32(d) : DatumGetInt64(d);
}

void
sift_f1_member_put(SiftF1Member *m, MemoryContext cx, uint32 o, uint32 n, void *data, uint64 *valid, uint64 *raises, bool *has_raises)
{
	const SiftSrcVec *val = m->vec[2];
	int64		el;

	if (!row_element(m, o, &el))
		m->poison[n >> 6] |= UINT64CONST(1) << (n & 63);
	if (m->text && el >= 0)
		sift_f1_strview(cx, &((SiftStrView *) data)[n], val->dict, ((const uint32 *) val->data)[el]);
	else if (m->text)
		((SiftStrView *) data)[n] = (SiftStrView) {0};
	else if (m->int_cast)
	{
		if (el >= 0)
		{
			Datum		v;
			const SiftAggJsonExc x = sift_agg_json_float_int(m->typid, ((const double *) val->data)[el], &v);

			if (x == SAGG_JX_VALUE)
			{
				((int64 *) data)[n] = int_datum_val(m->typid, v);
				valid[n >> 6] |= UINT64CONST(1) << (n & 63);
			}
			else if (x == SAGG_JX_INEXACT)
			{
				((int64 *) data)[n] = 0;
				m->poison[n >> 6] |= UINT64CONST(1) << (n & 63);
			}
			else
			{
				((int64 *) data)[n] = 0;
				raises[n >> 6] |= UINT64CONST(1) << (n & 63);
				*has_raises = true;
			}
		}
		else
			((int64 *) data)[n] = 0;
		return;
	}
	else
		((double *) data)[n] = el >= 0 && ((const double *) val->data)[el] != 0 ? ((const double *) val->data)[el] : 0;
	valid[n >> 6] |= (uint64) (el >= 0) << (n & 63);
}

const uint64 *
sift_f1_member_poison(const SiftF1Member *m)
{
	return m->poison;
}

bool
sift_f1_member_doc(const SiftF1Member *m, Datum doc, MemoryContext cx, void *data, uint32 n, uint64 *raises, bool *has_raises)
{
	LOCAL_FCINFO(fcinfo, 2);
	MemoryContext old = MemoryContextSwitchTo(cx);
	Datum		d = doc;
	int			at = 0;
	bool		found = true;

	if (m->int_cast)
	{
		Jsonb	   *jb = DatumGetJsonbP(doc);
		const char *pay;
		uint32		plen;
		SiftAggJsonValue v;
		SiftAggJsonExc x;

		if (!sift_agg_json_payload_member((const char *) jb, VARSIZE(jb), m->path, cx, &pay, &plen))
		{
			MemoryContextSwitchTo(old);
			return false;
		}
		x = sift_agg_json_exception_read(m->typid, m->jsonb_cast, pay, plen, cx, &v);
		if (x == SAGG_JX_RAISES)
		{
			raises[n >> 6] |= UINT64CONST(1) << (n & 63);
			*has_raises = true;
			MemoryContextSwitchTo(old);
			return false;
		}
		if (x == SAGG_JX_VALUE)
			((int64 *) data)[n] = int_datum_val(m->typid, v.value);
		MemoryContextSwitchTo(old);
		return x == SAGG_JX_VALUE;
	}
	foreach_node(String, k, m->path)
	{
		const bool	last = ++at == list_length(m->path);

		InitFunctionCallInfoData(*fcinfo, NULL, 2, InvalidOid, NULL, NULL);
		fcinfo->args[0] = (NullableDatum) {.value = d};
		fcinfo->args[1] = (NullableDatum) {.value = PointerGetDatum(cstring_to_text(strVal(k)))};
		d = last ? jsonb_object_field_text(fcinfo) : jsonb_object_field(fcinfo);
		if (!(found = !fcinfo->isnull))
			break;
	}
	if (found && m->text)
		((SiftStrView *) data)[n] = sift_vstr_make(VARDATA_ANY(DatumGetTextPP(d)), VARSIZE_ANY_EXHDR(DatumGetTextPP(d)));
	else if (found)
		((double *) data)[n] = DatumGetFloat8(DirectFunctionCall1(float8in, CStringGetDatum(text_to_cstring(DatumGetTextPP(d)))));
	MemoryContextSwitchTo(old);
	return found;
}

void
sift_f1_member_raise(const SiftF1Member *m, Datum doc, MemoryContext cx)
{
	Jsonb	   *jb = DatumGetJsonbP(doc);
	const char *pay;
	uint32		plen;

	if (sift_agg_json_payload_member((const char *) jb, VARSIZE(jb), m->path, cx, &pay, &plen))
		sift_agg_json_exception_raise(m->typid, m->jsonb_cast, pay, plen, cx);
	SIFT_INVARIANT(false, "the integer cast of a map member that does not convert raises");
}
