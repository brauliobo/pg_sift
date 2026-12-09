/*
 * col/scope/parse.c - the text of the option scope of a sift_col index (col/scope/decl.c) as specs, and the specs of an index kept for the text they were parsed from
 */
#include "postgres.h"

#include <ctype.h>

#include "utils/memutils.h"
#include "utils/lsyscache.h"
#include "utils/builtins.h"
#include "utils/rel.h"

#include "core/ring.h"
#include "col/am.h"
#include "core/catalog.h"
#include "col/scope/scope.h"
#include "col/scope/memo.h"
#include "core/cachebudget.h"

/* [using name], when the text has it; p is after the closing parenthesis of the relation */
static const char *
parse_using(const char *p, char **name, const char **err)
{
	p = sift_conn_skip_ws(p);
	if (strncmp(p, "using", 5) != 0 || !isspace((unsigned char) p[5]))
		return p;
	if ((p = sift_conn_read_name(sift_conn_skip_ws(p + 5), name, err)) == NULL)
		return NULL;
	return sift_conn_skip_ws(p);
}

/* [schema.]name(a, b) [using index] of one relation, whose columns have the roles ra and rb (the words of the errors) */
static const char *
parse_rel(const char *p, SiftScopeRel *r, const char *ra, const char *rb, const char **err)
{
	char	   *name;

	if ((p = sift_conn_read_name(sift_conn_skip_ws(p), &name, err)) == NULL)
		return NULL;
	if (*p == '.')
	{
		r->schema = name;
		if ((p = sift_conn_read_name(p + 1, &r->name, err)) == NULL)
			return NULL;
	}
	else
		r->name = name;
	p = sift_conn_skip_ws(p);
	if (*p != '(')
	{
		*err = psprintf("expected '(' and the %s and %s columns of the relation after its name", ra, rb);
		return NULL;
	}
	if ((p = sift_conn_read_name(sift_conn_skip_ws(p + 1), &r->a, err)) == NULL)
		return NULL;
	p = sift_conn_skip_ws(p);
	if (*p != ',')
	{
		*err = psprintf("expected ',' and the %s column after the %s column", rb, ra);
		return NULL;
	}
	if ((p = sift_conn_read_name(sift_conn_skip_ws(p + 1), &r->b, err)) == NULL)
		return NULL;
	p = sift_conn_skip_ws(p);
	if (*p != ')')
	{
		*err = psprintf("expected ')' after the %s column: a scope is a member column and a scope key column", rb);
		return NULL;
	}
	return parse_using(p + 1, &r->index_name, err);
}

/* cols(a, b, c) at p: the list of the columns the scope segments keep; returns after the closing parenthesis */
static const char *
parse_cols(const char *p, SiftScopeSpec *s, const char **err)
{
	p = sift_conn_skip_ws(p + 4) + 1;
	for (;;)
	{
		char	   *col;

		if ((p = sift_conn_read_name(sift_conn_skip_ws(p), &col, err)) == NULL)
			return NULL;
		s->cols = lappend(s->cols, col);
		p = sift_conn_skip_ws(p);
		if (*p == ',')
		{
			p++;
			continue;
		}
		if (*p++ != ')')
		{
			*err = "expected ',' or ')' in cols(..), the list of the columns the scope segments keep";
			return NULL;
		}
		return sift_conn_skip_ws(p);
	}
}

/* max_multiplicity(n) at p: the most entries a row the scope accepts, a number from 1 to 1,000,000 (the range of sift.scope_max_multiplicity) */
static const char *
parse_limit(const char *p, SiftScopeSpec *s, const char **err)
{
	char	   *end;

	p = sift_conn_skip_ws(p + 16) + 1;
	s->max_multiplicity = strtod(p, &end);
	if (end == p || !(s->max_multiplicity >= 1 && s->max_multiplicity <= 1000000))
	{
		*err = "expected a number from 1 to 1000000 in max_multiplicity(..), the most entries a row the scope accepts";
		return NULL;
	}
	p = sift_conn_skip_ws(end);
	if (*p++ != ')')
	{
		*err = "expected ')' after the number in max_multiplicity(..)";
		return NULL;
	}
	return sift_conn_skip_ws(p);
}

/* One scope, from *pp to its end (a ';' or the end of the text); NULL with *err set when it does not parse */
static SiftScopeSpec *
parse_one(const char **pp, const char **err)
{
	SiftScopeSpec *s = palloc0(sizeof(SiftScopeSpec));
	const char *start = sift_conn_skip_ws(*pp),
			   *p = start,
			   *end;

	if ((p = sift_conn_read_name(p, &s->key_name, err)) == NULL)
		return NULL;
	p = sift_conn_skip_ws(p);
	if (*p != ':')
	{
		*err = "expected ':' after the name of the derived key";
		return NULL;
	}
	if ((p = sift_conn_read_name(sift_conn_skip_ws(p + 1), &s->fk, err)) == NULL)
		return NULL;
	p = sift_conn_skip_ws(p);
	if (strncmp(p, "->", 2) != 0)
	{
		*err = "expected '->' after the column of this index that holds the member key";
		return NULL;
	}
	if ((p = parse_rel(p + 2, &s->rel, "member", "scope key", err)) == NULL)
		return NULL;
	if (*p == '|')
	{
		s->joined = palloc0(sizeof(SiftScopeRel));
		s->via = palloc0(sizeof(SiftScopeRel));
		if ((p = parse_rel(p + 1, s->joined, "via", "scope key", err)) == NULL)
			return NULL;
		if (strncmp(p, "via", 3) != 0 || !isspace((unsigned char) p[3]))
		{
			*err = "expected 'via' and the relation that pairs the via column with the member after the second path";
			return NULL;
		}
		if ((p = parse_rel(p + 3, s->via, "via", "member", err)) == NULL)
			return NULL;
	}
	for (;;)
	{
		if (s->cols == NIL && strncmp(p, "cols", 4) == 0 && *sift_conn_skip_ws(p + 4) == '(')
			p = parse_cols(p, s, err);
		else if (s->max_multiplicity == 0 && strncmp(p, "max_multiplicity", 16) == 0 && *sift_conn_skip_ws(p + 16) == '(')
			p = parse_limit(p, s, err);
		else
			break;
		if (p == NULL)
			return NULL;
	}
	for (end = p; end > start && isspace((unsigned char) end[-1]);)
		end--;
	s->text = pnstrdup(start, end - start);
	*pp = p;
	return s;
}

SiftScopeSpecs *
sift_scope_parse(const char *text, const char **err)
{
	SiftScopeSpecs *all = palloc0(sizeof(SiftScopeSpecs));
	const char *p = text;

	for (;;)
	{
		SiftScopeSpec *s;

		if (all->n == SIFT_SCOPE_MAX)
		{
			*err = psprintf("too many scopes (%d at most in an index)", SIFT_SCOPE_MAX);
			return NULL;
		}
		if ((s = parse_one(&p, err)) == NULL)
			return NULL;
		for (int i = 0; i < all->n; i++)
			if (strcmp(all->s[i]->key_name, s->key_name) == 0)
			{
				*err = psprintf("the derived key \"%s\" is declared twice: each scope has a name of its own", s->key_name);
				return NULL;
			}
		all->s[all->n++] = s;
		if (*p == ';')
		{
			p++;
			continue;
		}
		if (*p != '\0')
		{
			*err = "unexpected text after the scope";
			return NULL;
		}
		return all;
	}
}

/*
 * The scopes of the index, or NULL: the option is not set, or 'off'. The parse is remembered with the text it was made of (a statement asks for it a dozen times): the text is the whole of what it depends
 * on, so a changed option parses again. The specs are read, never changed.
 */
#define SPECS_MEMO_N 8
static struct
{
	SiftScopeMemoSlot memo;
	Oid			index;
	char	   *text;
	SiftScopeSpecs *specs;
} specs_memo[SPECS_MEMO_N];
static SiftRing specs_memo_ring;

static SiftScopeMemoRing specs_ring = SIFT_SCOPE_MEMO_RING(specs_memo);
static const SiftCacheKind specs_kind = SIFT_SCOPE_MEMO_KIND("col_scope_specs", &specs_ring);

SiftScopeSpecs *
sift_scope_specs(Relation index)
{
	const char *text;
	static bool registered;
	const char *err = NULL;
	SiftScopeSpecs *s;
	char	   *kept_text;
	MemoryContext cx,
				old;
	int			slot;

	if (index->rd_rel->relam == sift_catalog()->scope_am)
	{
		const char *pairs = sift_scope_am_pairs(index);
		AttrNumber	member = index->rd_index->indkey.values[0];

		if (pairs == NULL || member <= 0)
			return NULL;
		text = psprintf("_scope: %s -> %s", quote_identifier(get_attname(index->rd_index->indrelid, member, false)), pairs);
	}
	else
		text = index->rd_index != NULL ? sift_col_options_scope(index) : sift_table_scope_option(index);
	if (text[0] == '\0' || strcmp(text, "off") == 0)
		return NULL;
	for (int i = 0; i < SPECS_MEMO_N; i++)
		if (specs_memo[i].memo.cx != NULL && specs_memo[i].index == RelationGetRelid(index) && strcmp(specs_memo[i].text, text) == 0)
		{
			specs_memo[i].memo.used = sift_cache_tick();
			return specs_memo[i].specs;
		}
	sift_scope_memo_register(&registered, &specs_kind);
	cx = sift_cache_create_context_in(CurrentMemoryContext, "sift cache scope specs");
	old = MemoryContextSwitchTo(cx);
	s = sift_scope_parse(text, &err);
	if (s == NULL)
		ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("invalid scope option \"%s\": %s", text, err)));
	kept_text = pstrdup(text);
	MemoryContextSwitchTo(old);
	slot = SIFT_RING_SLOT(specs_memo_ring, SPECS_MEMO_N);
	if (sift_scope_memo_publish(&specs_memo[slot].memo, cx))
	{
		specs_memo[slot].text = kept_text;
		specs_memo[slot].index = RelationGetRelid(index);
		specs_memo[slot].specs = s;
	}
	else
	{
		specs_memo[slot].text = NULL;
		specs_memo[slot].index = InvalidOid;
		specs_memo[slot].specs = NULL;
	}
	return s;
}
