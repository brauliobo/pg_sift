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
#include "col/col.h"
#include "col/f1/store_ops.h"
#include "col/shred/pg.h"

struct SiftF1Member
{
	int			leaf[3];		/* the group, its key and its value */
	int			slot[3];		/* where the source reads them */
	const List *path;
	const char *key;
	Oid			typid;			/* the values are read as: text, float8, or an integer type the float8 converts to */
	const Const *numeric_match; /* jsonb_eq with an exact integer constant on a float8 map */
	const SiftSrcVec *vec[3];
	const void *dict_id;
	bool		text;			/* the values are strings (a dictionary code of the unit each), not float8 */
	bool		jsonb_cast;		/* read as (doc -> ... -> 'k')::float8 instead of (->> 'k')::float8 */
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
sift_f1_member_new(MemoryContext cx, const SiftSrcLayout *lay, int value_leaf, const List *path, Oid typid, const Const *numeric_match, bool jsonb_cast)
{
	SiftF1Member *m = MemoryContextAllocZero(cx, sizeof(SiftF1Member));
	const int	group = lay->leaf[value_leaf].parent;

	m->leaf[0] = group;
	m->leaf[1] = child_of(lay, group, "key");
	m->leaf[2] = value_leaf;
	m->path = path;
	m->key = strVal(llast(path));
	m->text = lay->leaf[value_leaf].vtype == SCV_CODE;
	m->typid = m->text ? TEXTOID : typid == INT2OID || typid == INT4OID || typid == INT8OID ? typid : FLOAT8OID;
	m->numeric_match = numeric_match;
	m->jsonb_cast = jsonb_cast;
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

/* the row at ordinal o of the unit has its member in the leaves: *el is the element of its value, -1 when it has none (-2 for a JSON null); false when the leaves cannot hold the row */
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
		*el = val->isnull == NULL || !val->isnull[e] ? (int64) e : -2;
		return true;
	}
	return true;
}

int64
sift_f1_datum_int(Oid typid, Datum d)
{
	return typid == BOOLOID ? DatumGetBool(d) : typid == INT2OID ? DatumGetInt16(d) : typid == INT4OID ? DatumGetInt32(d) : DatumGetInt64(d);
}

bool
sift_f1_num_match(double f, int64 wanted, int64 *match)
{
	*match = f == (double) wanted;
	return !*match || sift_f8_exact_int(f);
}

void
sift_f1_put_f8_int(Oid typid, double f, uint32 n, int64 *data, uint64 *valid, uint64 *unheld, bool *has_unheld, uint64 *raises, bool *has_raises)
{
	Datum		d;

	switch (sift_agg_json_float_int(typid, f, &d))
	{
		case SAGG_JX_VALUE:
			data[n] = sift_f1_datum_int(typid, d);
			valid[n >> 6] |= UINT64CONST(1) << (n & 63);
			return;
		case SAGG_JX_INEXACT:
			unheld[n >> 6] |= UINT64CONST(1) << (n & 63);
			*has_unheld = true;
			return;
		default:
			raises[n >> 6] |= UINT64CONST(1) << (n & 63);
			*has_raises = true;
			return;
	}
}

int64
sift_f1_num_match_payload(const Const *wanted, const char *pay, uint32 len)
{
	int64		num;

	return sift_shred_held_int(pay, len, &num) && num == DatumGetInt64(wanted->constvalue);
}

void
sift_f1_member_put(SiftF1Member *m, MemoryContext cx, uint32 o, uint32 n, void *data, uint64 *valid, uint64 *raises, bool *has_raises)
{
	const SiftSrcVec *val = m->vec[2];
	int64		el;

	if (!row_element(m, o, &el))
		m->poison[n >> 6] |= UINT64CONST(1) << (n & 63);
	if (m->numeric_match != NULL)
	{
		if (el >= 0)
		{
			if (!sift_f1_num_match(((const double *) val->data)[el], DatumGetInt64(m->numeric_match->constvalue), &((int64 *) data)[n]))
				m->poison[n >> 6] |= UINT64CONST(1) << (n & 63);
			valid[n >> 6] |= UINT64CONST(1) << (n & 63);
		}
		else if (el == -2)
		{
			((int64 *) data)[n] = 0;
			valid[n >> 6] |= UINT64CONST(1) << (n & 63);
		}
		return;
	}
	if (m->text && el >= 0)
		sift_f1_strview(cx, &((SiftStrView *) data)[n], val->dict, ((const uint32 *) val->data)[el]);
	else if (m->text)
		((SiftStrView *) data)[n] = (SiftStrView) {0};
	else if (m->typid != FLOAT8OID)
	{
		bool		poisoned;

		((int64 *) data)[n] = 0;
		if (el >= 0)
			sift_f1_put_f8_int(m->typid, ((const double *) val->data)[el], n, (int64 *) data, valid, m->poison, &poisoned, raises, has_raises);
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

static bool
member_payload(const SiftF1Member *m, Datum doc, MemoryContext cx, const char **pay, uint32 *plen)
{
	Jsonb	   *jb = DatumGetJsonbP(doc);

	return sift_agg_json_payload_member((const char *) jb, VARSIZE(jb), m->path, cx, pay, plen);
}

bool
sift_f1_member_doc(const SiftF1Member *m, Datum doc, MemoryContext cx, void *data, uint32 n, uint64 *raises, bool *has_raises)
{
	const char *pay;
	uint32		plen;
	SiftAggJsonValue v;
	SiftAggJsonExc x;

	if (!member_payload(m, doc, cx, &pay, &plen))
		return false;
	if (m->numeric_match != NULL)
	{
		MemoryContext old = MemoryContextSwitchTo(cx);

		((int64 *) data)[n] = sift_f1_num_match_payload(m->numeric_match, pay, plen);
		MemoryContextSwitchTo(old);
		return true;
	}
	x = sift_agg_json_exception_read(m->typid, m->jsonb_cast, pay, plen, cx, &v);
	if (x == SAGG_JX_RAISES)
	{
		raises[n >> 6] |= UINT64CONST(1) << (n & 63);
		*has_raises = true;
	}
	if (x != SAGG_JX_VALUE)
		return false;
	if (m->text)
		((SiftStrView *) data)[n] = sift_vstr_make(v.text, v.tlen);
	else if (m->typid == FLOAT8OID)
		((double *) data)[n] = DatumGetFloat8(v.value);
	else
		((int64 *) data)[n] = sift_f1_datum_int(m->typid, v.value);
	return true;
}

void
sift_f1_member_raise(const SiftF1Member *m, Datum doc, MemoryContext cx)
{
	const char *pay;
	uint32		plen;

	if (member_payload(m, doc, cx, &pay, &plen))
		sift_agg_json_exception_raise(m->typid, m->jsonb_cast, pay, plen, cx);
}
