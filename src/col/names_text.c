/*
 * col/names_text.c - the options of a sift_col index or a sift_table that name a table or a column as text, written again when the name changes, and checked when a column is dropped
 * (col/names.c has the event, this file has the text)
 *
 * pg_dump writes the options as they are and a restore resolves them again, so a name left behind loses the index. Four kinds of text name a column of the table of the index:
 *   - the lists (key_cut, key_columns, ..): a name, in double quotes or not, that is not the key of a path, a value or a word of the list; order_layout: not a layout;
 *     compression: the name an entry gives a codec; sketches and preagg: a name inside the brackets of a group or a clause;
 *   - the heads (paths, rollup_leaves, buckets, skip_index, key_order): the column that an entry starts with (doc.k, doc->k, items[].kind, tags#1, a: bloom, a desc nulls first);
 *   - connect and scope: the column of the index that holds the key, the columns of the other table, the table with its schema, the btree a scope uses. They are parsed by the parsers
 *     of the options (col/f1/conn/decl.c, col/scope/parse.c), changed as specs and written again, so no name is ever found by looking at text.
 * An unqualified table of connect or scope is in the schema of the table of the index: the table of the index that moves to another schema keeps the schema its names had.
 */
#include "postgres.h"

#include "access/reloptions.h"
#include "catalog/pg_am.h"
#include "catalog/pg_class.h"
#include "commands/defrem.h"
#include "nodes/makefuncs.h"
#include "utils/builtins.h"
#include "utils/lsyscache.h"
#include "utils/rel.h"
#include "utils/syscache.h"

#include "col/am.h"
#include "col/api/journal.h"
#include "col/api/lookup_decl.h"
#include "col/names.h"
#include "col/scope/scope.h"
#include "core/catname.h"

typedef enum NamesMode
{
	NAMES_PLAIN,				/* every name of the list but its words: 'a, b', 'auto: b, id' */
	NAMES_LAYOUT,				/* ... but the layouts: 'compact: a, b; whole: c', 'compact' */
	NAMES_COMPRESSION,			/* the name an entry gives a codec: 'auto; a=zstd:9', the older 'a:zstd' */
	NAMES_SKETCHES,				/* the names inside the groups, not their parameters: 'kll(a, b(k=100)); hll(c)' */
	NAMES_PREAGG,				/* the names inside the clauses: 'cube(a: m); rollup(items[].kind); calendar(ts)' */
	NAMES_HEADS,				/* the head of each entry: 'doc.k int4, +tags[] int4', 'items[].kind, tags#1', 'a: bloom', 'a desc nulls first' */
	NAMES_CONNECT,				/* connect = 'fk -> parent(pk)' */
	NAMES_SCOPE,				/* scope = 'name: fk -> rel(a, b) [| joined via via] ...' */
	NAMES_PAIRS,				/* sift_scope pairs = 'rel(a, b) [| joined via via]' */
	NAMES_LIST_LOOKUP			/* list_lookup = '[path:]fk -> rel0(pk, attr) | rel1(attr, k=raw) -> (out) [where ...] [bypass ...]' */
} NamesMode;

static const struct
{
	const char *option;
	NamesMode	mode;
	bool		auto_prefix;	/* 'auto: ' may open the list of heads */
	const char *am;				/* NULL: any sift AM */
}			option_refs[] = {
	{"key_cut", NAMES_PLAIN, false, NULL}, {"key_columns", NAMES_PLAIN, false, NULL}, {"rollup_columns", NAMES_PLAIN, false, NULL}, {"rollup_dims", NAMES_PLAIN, false, NULL},
	{"calendar_columns", NAMES_PLAIN, false, NULL}, {"count_columns", NAMES_PLAIN, false, NULL}, {"point_columns", NAMES_PLAIN, false, NULL}, {"point_tid_columns", NAMES_PLAIN, false, NULL},
	{"order_columns", NAMES_PLAIN, false, NULL}, {"order_array_columns", NAMES_PLAIN, false, NULL}, {"order_array_group", NAMES_PLAIN, false, NULL}, {"key_order", NAMES_HEADS, true, NULL},
	{"hll_columns", NAMES_PLAIN, false, NULL}, {"sketches", NAMES_SKETCHES, false, NULL}, {"return_columns", NAMES_PLAIN, false, NULL}, {"track_changes", NAMES_PLAIN, false, NULL},
	{"preagg", NAMES_PREAGG, false, NULL}, {"order_layout", NAMES_LAYOUT, false, NULL}, {"compression", NAMES_COMPRESSION, false, NULL}, {"paths", NAMES_HEADS, true, NULL},
	{"rollup_leaves", NAMES_HEADS, false, NULL}, {"rollup", NAMES_HEADS, false, NULL}, {"buckets", NAMES_HEADS, false, NULL}, {"skip_index", NAMES_HEADS, false, NULL},
	{"connect", NAMES_CONNECT, false, NULL}, {"scope", NAMES_SCOPE, false, NULL},
	{"pairs", NAMES_PAIRS, false, "sift_scope"},
	{"list_lookup", NAMES_LIST_LOOKUP, false, NULL},
	{"unnest", NAMES_HEADS, false, "sift_preagg"},
	{"measures", NAMES_HEADS, true, "sift_scope"},
	{"dims", NAMES_HEADS, true, "sift_scope"},
	{"ring_cols", NAMES_HEADS, true, "sift_scope"}
};

/* Words of the lists that are not a column's name, unless in double quotes */
static const char *const option_words[] = {"auto", "off", "on", "all", "ctid", "none", "default", "asc", "desc"};

/* The other words of the syntax: a column renamed to one of them is written in double quotes, so that no list reads it as the word */
static const char *const syntax_words[] = {"compact", "whole", "kll", "hll", "cube", "rollup", "calendar", "nulls", "first", "last"};

/* A name of the text: in double quotes ("" a quote) or a run of the characters of an unquoted identifier */
typedef struct NameTok
{
	const char *start;
	const char *end;
	char	   *name;
	bool		quoted;
} NameTok;

static bool
ident_char(char c)
{
	return isalnum((unsigned char) c) || c == '_' || c == '$' || IS_HIGHBIT_SET(c);
}

static void
read_name(const char *p, NameTok *t)
{
	StringInfoData b;

	initStringInfo(&b);
	t->start = p;
	t->quoted = *p == '"';
	if (t->quoted)
		for (p++; *p != '\0' && (*p != '"' || p[1] == '"'); p++)
		{
			p += *p == '"';
			appendStringInfoChar(&b, *p);
		}
	else
		while (ident_char(*p))
			appendStringInfoChar(&b, *p++);
	t->end = p + (t->quoted && *p == '"');
	t->name = b.data;
}

static char
prev_char(const char *text, const char *p)
{
	while (p > text && isspace((unsigned char) p[-1]))
		p--;
	return p > text ? p[-1] : '\0';
}

static const char *
skip_space(const char *p)
{
	while (isspace((unsigned char) *p))
		p++;
	return p;
}

static bool
listed(const char *const *words, int n, const char *name)
{
	for (int i = 0; i < n; i++)
		if (pg_strcasecmp(words[i], name) == 0)
			return true;
	return false;
}

static bool
is_word(const NameTok *t)
{
	return !t->quoted && (listed(option_words, lengthof(option_words), t->name) || isdigit((unsigned char) *t->name));
}

static bool
is_auto_prefix(const NameTok *t)
{
	return !t->quoted && strcmp(t->name, "auto") == 0 && *skip_space(t->end) == ':';
}

/*
 * Whether the name t of the text is a column's: never the key of a path (after '.', '->' or '#') or a value (after '='); then what the syntax of the mode says of its place: the
 * depth of the brackets it is in, whether it starts an entry (entry) and the character that follows it. 'auto: ' opens a list only where auto_prefix says so: 'auto: bloom' of
 * skip_index is the column auto.
 */
static bool
names_column(NamesMode mode, bool auto_prefix, const char *text, const NameTok *t, bool entry, int depth)
{
	char		prev = prev_char(text, t->start);
	const char *next = skip_space(t->end);

	if (prev == '.' || prev == '>' || prev == '#' || prev == '=')
		return false;
	switch (mode)
	{
		case NAMES_PLAIN:
			return !is_word(t);
		case NAMES_LAYOUT:
			return !is_word(t) && *next != ':' &&
				!(!t->quoted && (prev == '\0' || prev == ';') && (strcmp(t->name, "compact") == 0 || strcmp(t->name, "whole") == 0));
		case NAMES_COMPRESSION:
			return entry && depth == 0 && (*next == '=' || (*next == ':' && !isdigit((unsigned char) *skip_space(next + 1))));
		case NAMES_SKETCHES:
			return depth == 1 && *next != '=';
		case NAMES_PREAGG:
			return depth > 0;
		case NAMES_HEADS:
			return entry && depth == 0 && !(is_word(t) && *next == '\0') && !(auto_prefix && is_auto_prefix(t));
		default:
			return false;
	}
	return false;
}

/* A column's name as the lists read it: in double quotes when it is a word of their syntax as well */
static const char *
quote_name(const char *name)
{
	NameTok		t = {.name = unconstify(char *, name)};
	const char *q = quote_identifier(name);

	if (q == name && (is_word(&t) || listed(syntax_words, lengthof(syntax_words), name)))
		return psprintf("\"%s\"", name);
	return q;
}

/*
 * The text of a list with the columns named `from` written as `to`, NULL when it names none; an entry starts the text or follows a ',' or a ';' outside brackets (and, where the
 * syntax has it, the 'auto: ' that opens the list)
 */
static char *
rewrite_names(const char *text, NamesMode mode, bool auto_prefix, const char *from, const char *to)
{
	StringInfoData out;
	int			depth = 0;
	bool		entry = true,
				changed = false;

	initStringInfo(&out);
	for (const char *p = text; *p != '\0';)
	{
		NameTok		t;
		bool		hit;

		if (*p != '"' && !ident_char(*p))
		{
			depth += (strchr("([{", *p) != NULL) - (strchr(")]}", *p) != NULL);
			entry = (entry && (isspace((unsigned char) *p) || *p == '+' || *p == ':')) || (depth == 0 && (*p == ',' || *p == ';'));
			appendStringInfoChar(&out, *p++);
			continue;
		}
		read_name(p, &t);
		hit = strcmp(t.name, from) == 0 && names_column(mode, auto_prefix, text, &t, entry, depth);
		entry = entry && auto_prefix && is_auto_prefix(&t);
		if (hit)
			appendStringInfoString(&out, quote_name(to));
		else
			appendBinaryStringInfo(&out, p, t.end - p);
		changed |= hit;
		p = t.end;
	}
	return changed ? out.data : NULL;
}

static bool
is_list_mode(NamesMode mode)
{
	return mode <= NAMES_HEADS;
}

static int
find_option_ref(const char *option, const char *amname)
{
	for (int i = 0; i < lengthof(option_refs); i++)
		if (strcmp(option_refs[i].option, option) == 0 &&
			(option_refs[i].am == NULL || (amname != NULL && strcmp(option_refs[i].am, amname) == 0)))
			return i;
	return -1;
}

char *
sift_names_list_option(const char *option, const char *text, const char *from, const char *to)
{
	int			idx = find_option_ref(option, NULL);

	if (idx >= 0 && is_list_mode(option_refs[idx].mode))
		return rewrite_names(text, option_refs[idx].mode, option_refs[idx].auto_prefix, from, to);
	return NULL;
}

/* A column of the table of the index (the host) named in the text */
static bool
follow_host(const SiftNameChange *c, Oid host, char **col)
{
	if (c->kind != SIFT_NAME_COLUMN || host != c->relid || strcmp(*col, c->from) != 0)
		return false;
	*col = pstrdup(c->to);
	return true;
}

/*
 * A relation named by schema and name (with the columns, and the btree, the text says of it) in the options of an index of the table host. A column renamed or an index renamed: the
 * name resolves to the table as the catalog has it now. A table renamed or moved: the name it had is compared with the name the text has (an unqualified name is in the schema the
 * table of the index is in, which for the table of the index that moved is the one it left).
 */
static bool
follow_ref(const SiftNameChange *c, Oid host, char **schema, char **name, char ***cols, int ncols, char **index_name)
{
	bool		changed = false;

	if (c->kind == SIFT_NAME_SCHEMA)
	{
		if (*schema == NULL || strcmp(*schema, c->from_schema) != 0)
			return false;
		*schema = pstrdup(c->to_schema);
		return true;
	}
	if (c->kind == SIFT_NAME_TABLE)
	{
		const char *now = sift_namespace_name(get_rel_namespace(host));
		const char *was = host == c->relid ? c->from_schema : now;

		if (strcmp(*schema ? *schema : was, c->from_schema) == 0 && strcmp(*name, c->from) == 0)
		{
			*name = pstrdup(c->to);
			if (*schema != NULL || strcmp(c->to_schema, now) != 0)
				*schema = pstrdup(c->to_schema);
			return true;
		}
		if (*schema == NULL && strcmp(was, now) != 0)
		{
			*schema = pstrdup(was);
			return true;
		}
		return false;
	}
	if (sift_conn_relation_oid(host, *schema, *name, NoLock, true) != c->relid)
		return false;
	if (c->kind == SIFT_NAME_INDEX && index_name != NULL && *index_name != NULL && strcmp(*index_name, c->from) == 0)
	{
		*index_name = pstrdup(c->to);
		return true;
	}
	for (int i = 0; c->kind == SIFT_NAME_COLUMN && i < ncols; i++)
		if (strcmp(*cols[i], c->from) == 0)
		{
			*cols[i] = pstrdup(c->to);
			changed = true;
		}
	return changed;
}

static void
put_ref(StringInfo s, const char *schema, const char *name, const char *a, const char *b)
{
	if (schema != NULL)
		appendStringInfo(s, "%s.", quote_identifier(schema));
	appendStringInfo(s, "%s(%s", quote_identifier(name), quote_identifier(a));
	if (b != NULL)
		appendStringInfo(s, ", %s", quote_identifier(b));
	appendStringInfoChar(s, ')');
}

static char *
connect_text(const char *text, Oid host, const SiftNameChange *c)
{
	const char *err = NULL;
	SiftConnSpecs *all = sift_conn_parse(text, &err);
	StringInfoData out;
	bool		changed = false;

	if (all == NULL)
		return NULL;
	initStringInfo(&out);
	if (all->automatic)
		appendStringInfoString(&out, "auto: ");
	for (int i = 0; i < all->n; i++)
	{
		SiftConnSpec *s = all->c[i];
		char	  **key[] = {&s->parent_key};

		changed |= follow_host(c, host, &s->fk);
		changed |= follow_ref(c, host, &s->parent_schema, &s->parent_table, key, 1, NULL);
		if (i > 0)
			appendStringInfoString(&out, "; ");
		appendStringInfo(&out, "%s -> ", quote_identifier(s->fk));
		put_ref(&out, s->parent_schema, s->parent_table, s->parent_key, NULL);
	}
	return changed ? out.data : NULL;
}

static bool
follow_scope_rel(const SiftNameChange *c, Oid host, SiftScopeRel *r)
{
	char	  **cols[] = {&r->a, &r->b};

	return follow_ref(c, host, &r->schema, &r->name, cols, 2, &r->index_name);
}

static void
put_scope_rel(StringInfo s, const SiftScopeRel *r)
{
	put_ref(s, r->schema, r->name, r->a, r->b);
	if (r->index_name != NULL)
		appendStringInfo(s, " using %s", quote_identifier(r->index_name));
}

static char *
scope_text(const char *text, Oid host, const SiftNameChange *c)
{
	const char *err = NULL;
	SiftScopeSpecs *all = sift_scope_parse(text, &err);
	StringInfoData out;
	bool		changed = false;

	if (all == NULL)
		return NULL;
	initStringInfo(&out);
	for (int i = 0; i < all->n; i++)
	{
		SiftScopeSpec *s = all->s[i];
		ListCell   *lc;
		char	   *sep = "";

		changed |= follow_host(c, host, &s->fk);
		changed |= follow_scope_rel(c, host, &s->rel);
		if (s->joined != NULL)
		{
			changed |= follow_scope_rel(c, host, s->joined);
			changed |= follow_scope_rel(c, host, s->via);
		}
		foreach(lc, s->cols)
		{
			char	   *col = lfirst(lc);

			if (follow_host(c, host, &col))
			{
				lfirst(lc) = col;
				changed = true;
			}
		}
		if (i > 0)
			appendStringInfoString(&out, "; ");
		appendStringInfo(&out, "%s: %s -> ", quote_identifier(s->key_name), quote_identifier(s->fk));
		put_scope_rel(&out, &s->rel);
		if (s->joined != NULL)
		{
			appendStringInfoString(&out, " | ");
			put_scope_rel(&out, s->joined);
			appendStringInfoString(&out, " via ");
			put_scope_rel(&out, s->via);
		}
		if (s->cols != NIL)
		{
			appendStringInfoString(&out, " cols(");
			foreach_ptr(char, col, s->cols)
			{
				appendStringInfoString(&out, sep);
				appendStringInfoString(&out, quote_identifier(col));
				sep = ", ";
			}
			appendStringInfoChar(&out, ')');
		}
		if (s->max_multiplicity > 0)
			appendStringInfo(&out, " max_multiplicity(%.15g)", s->max_multiplicity);
	}
	return changed ? out.data : NULL;
}

static char *
pairs_text(const char *text, Oid host, const SiftNameChange *c)
{
	const char *err = NULL;
	SiftScopeSpecs *all = sift_scope_parse(psprintf("_scope: member -> %s", text), &err);
	StringInfoData out;
	SiftScopeSpec *s;
	bool		changed = false;

	if (all == NULL || all->n != 1)
		return NULL;
	s = all->s[0];
	changed |= follow_scope_rel(c, host, &s->rel);
	if (s->joined != NULL)
	{
		changed |= follow_scope_rel(c, host, s->joined);
		changed |= follow_scope_rel(c, host, s->via);
	}
	if (!changed)
		return NULL;
	initStringInfo(&out);
	put_scope_rel(&out, &s->rel);
	if (s->joined != NULL)
	{
		appendStringInfoString(&out, " | ");
		put_scope_rel(&out, s->joined);
		appendStringInfoString(&out, " via ");
		put_scope_rel(&out, s->via);
	}
	return out.data;
}

static char *
list_lookup_text(const char *text, Oid host, const SiftNameChange *c)
{
	SiftListLookupDecl *d = sift_list_lookup_parse(text, "");
	bool		has_list_prefix = d->list_path[0] != '\0';
	char	  **cols0[] = {&d->entity_pk, &d->entity_attr};
	char	  **cols1[5] = {&d->lk_attr};
	int			n1 = 1;
	bool		changed = false;
	StringInfoData out;

	if (has_list_prefix && c->kind == SIFT_NAME_COLUMN && host == c->relid)
	{
		char	   *lp = rewrite_names(d->list_path, NAMES_HEADS, false, c->from, c->to);

		if (lp != NULL)
		{
			d->list_path = lp;
			changed = true;
		}
	}
	changed |= follow_host(c, host, &d->fk);
	changed |= follow_ref(c, host, &d->schema[0], &d->relation[0], cols0, 2, NULL);
	if (d->key[0] != NULL && n1 < (int) lengthof(cols1))
		cols1[n1++] = &d->key[0];
	if (d->key[1] != NULL && n1 < (int) lengthof(cols1))
		cols1[n1++] = &d->key[1];
	if (d->out[0] != NULL && n1 < (int) lengthof(cols1))
		cols1[n1++] = &d->out[0];
	if (d->out[1] != NULL && n1 < (int) lengthof(cols1))
		cols1[n1++] = &d->out[1];
	changed |= follow_ref(c, host, &d->schema[1], &d->relation[1], cols1, n1, NULL);
	if (d->where != NULL && c->kind == SIFT_NAME_COLUMN &&
		sift_conn_relation_oid(host, d->schema[1], d->relation[1], NoLock, true) == c->relid)
	{
		char	   *w = sift_names_rewrite_expr(d->where, c->from, c->to);

		if (strcmp(w, d->where) != 0)
		{
			d->where = w;
			changed = true;
		}
	}
	if (!changed)
		return NULL;
	initStringInfo(&out);
	if (has_list_prefix)
		appendStringInfo(&out, "%s:", d->list_path);
	appendStringInfo(&out, "%s -> ", quote_identifier(d->fk));
	if (d->schema[0] != NULL)
		appendStringInfo(&out, "%s.", quote_identifier(d->schema[0]));
	appendStringInfo(&out, "%s(%s, %s) | ",
					 quote_identifier(d->relation[0]), quote_identifier(d->entity_pk), quote_identifier(d->entity_attr));
	if (d->schema[1] != NULL)
		appendStringInfo(&out, "%s.", quote_identifier(d->schema[1]));
	appendStringInfo(&out, "%s(%s", quote_identifier(d->relation[1]), quote_identifier(d->lk_attr));
	for (int i = 0; i < 2; i++)
		if (d->key[i] != NULL)
			appendStringInfo(&out, ", %s=%s", quote_identifier(d->key[i]), quote_identifier(d->raw[i]));
	appendStringInfo(&out, ") -> (%s", quote_identifier(d->out[0]));
	if (d->out[1] != NULL)
		appendStringInfo(&out, ", %s", quote_identifier(d->out[1]));
	appendStringInfoChar(&out, ')');
	if (d->where != NULL)
		appendStringInfo(&out, " where %s", d->where);
	if (d->bypass != NULL)
		appendStringInfo(&out, " bypass %s", quote_identifier(d->bypass));
	return out.data;
}

static char *
rewrite_option_ref(int idx, const char *text, Oid host, const SiftNameChange *c)
{
	switch (option_refs[idx].mode)
	{
		case NAMES_CONNECT:
			return connect_text(text, host, c);
		case NAMES_SCOPE:
			return scope_text(text, host, c);
		case NAMES_PAIRS:
			return pairs_text(text, host, c);
		case NAMES_LIST_LOOKUP:
			return list_lookup_text(text, host, c);
		default:
			if (c->kind == SIFT_NAME_COLUMN && host == c->relid)
				return rewrite_names(text, option_refs[idx].mode, option_refs[idx].auto_prefix, c->from, c->to);
			return NULL;
	}
}

char *
sift_names_renamed_option(const char *name, const char *text, Oid host, const SiftNameChange *c)
{
	int			idx = find_option_ref(name, NULL);

	return idx >= 0 && !is_list_mode(option_refs[idx].mode) ? rewrite_option_ref(idx, text, host, c) : NULL;
}

bool
sift_names_option_names_column(const char *option, const char *text, Oid host, const char *column)
{
	SiftNameChange c = {.kind = SIFT_NAME_COLUMN,.relid = host,.from = column,.to = column};

	return sift_names_renamed_option(option, text, host, &c) != NULL || sift_names_list_option(option, text, column, column) != NULL;
}

List *
sift_names_renamed_options(Relation index, const SiftNameChange *c)
{
	Oid			host = index->rd_index->indrelid;
	char	   *amname = NULL;
	HeapTuple	amtp = SearchSysCache1(AMOID, ObjectIdGetDatum(index->rd_rel->relam));
	HeapTuple	tp = SearchSysCache1(RELOID, ObjectIdGetDatum(RelationGetRelid(index)));
	bool		isnull;
	Datum		d;
	List	   *out = NIL;

	if (HeapTupleIsValid(amtp))
	{
		amname = pstrdup(NameStr(((Form_pg_am) GETSTRUCT(amtp))->amname));
		ReleaseSysCache(amtp);
	}

	if (!HeapTupleIsValid(tp))
		ereport(ERROR, (errcode(ERRCODE_UNDEFINED_TABLE), errmsg("relation with OID %u does not exist", RelationGetRelid(index))));
	d = SysCacheGetAttr(RELOID, tp, Anum_pg_class_reloptions, &isnull);
	if (!isnull)
		foreach_node(DefElem, opt, untransformRelOptions(d))
		{
			int			idx;
			char	   *text;

			if (opt->arg == NULL)
				continue;
			idx = find_option_ref(opt->defname, amname);
			if (idx < 0)
				continue;
			text = rewrite_option_ref(idx, defGetString(opt), host, c);
			if (text != NULL)
				out = lappend(out, makeDefElem(pstrdup(opt->defname), (Node *) makeString(text), -1));
		}
	ReleaseSysCache(tp);
	return out;
}
