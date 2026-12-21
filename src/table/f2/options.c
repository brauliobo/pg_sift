/*
 * table/f2/options.c - the options of a sift_table of format major 2: the ten that are documented (the five of the storage and the five of the analytics that sift_col has
 * under the same names and grammar), and the thirteen of Format 1 that are still accepted so that the scripts of a table that was upgraded keep running. A table access method has
 * no reloptions before PostgreSQL 20: the rows are in sift.table_option_values.
 */
#include "postgres.h"

#include "access/genam.h"
#include "catalog/pg_type.h"
#include "fmgr.h"
#include "miscadmin.h"
#include "utils/builtins.h"
#include "utils/guc.h"
#include "utils/lsyscache.h"
#include "utils/rel.h"

#include "col/api/journal.h"
#include "col/api/rel.h"
#include "col/codec/codec.h"
#include "col/f2/kll/kll.h"
#include "col/f2/preagg/v2.h"
#include "col/f2/store/schema.h"
#include "col/pg.h"
#include "col/scope/scope.h"
#include "core/cmp.h"
#include "table/f2/tbl.h"
#include "table/options_int.h"

const char *const sift_tbl_f2_option_names[] = {
	"compression", "key_order", "paths", "dead_rewrite_pct", "auto_defrag", "scope", "connect", "preagg", "sketches", "time_slice", "skip_index",
	"compact_l0_threshold", "dead_scale_factor",
};

const char *const sift_tbl_f2_hidden_option_names[] = {
	"write_buffer_limit", "wide_rows", "inline_promote", "async_promote", "backpressure", "hot_update", "bulk_groups", "dict_lookup", "key_table",
	"auto_defrag_free_pct", "auto_defrag_budget", "auto_defrag_coalesce", "auto_defrag_indexes",
};

typedef enum OptKind
{
	OPT_TEXT,
	OPT_BOOL,
	OPT_PCT,
	OPT_KB,
	OPT_MB,
	OPT_L0,
	OPT_SCALE
} OptKind;

static const OptKind hidden_kinds[] = {
	OPT_KB, OPT_BOOL, OPT_BOOL, OPT_BOOL, OPT_BOOL, OPT_BOOL, OPT_BOOL, OPT_BOOL, OPT_BOOL, OPT_PCT, OPT_MB, OPT_BOOL, OPT_BOOL,
};

static const OptKind documented_kinds[] = {
	OPT_TEXT, OPT_TEXT, OPT_TEXT, OPT_PCT, OPT_BOOL, OPT_TEXT, OPT_TEXT, OPT_TEXT, OPT_TEXT, OPT_TEXT, OPT_TEXT, OPT_L0, OPT_SCALE,
};

StaticAssertDecl(lengthof(sift_tbl_f2_option_names) == SIFT_TBL_F2_OPTIONS, "documented sift_table options");
StaticAssertDecl(lengthof(sift_tbl_f2_hidden_option_names) == SIFT_TBL_F2_HIDDEN_OPTIONS, "thirteen hidden Format 1 options");
StaticAssertDecl(lengthof(hidden_kinds) == SIFT_TBL_F2_HIDDEN_OPTIONS && lengthof(documented_kinds) == SIFT_TBL_F2_OPTIONS, "a kind for every option");

/* An integer, with a unit of memory when unit is one (as a setting of the server takes it: "2MB", "2048") */
static bool
int_in(const char *value, int unit, int lo, int hi)
{
	int			v;

	return parse_int(value, &v, unit, NULL) && v >= lo && v <= hi;
}

static bool
value_ok(OptKind kind, const char *value)
{
	bool		b;
	double		scale;

	switch (kind)
	{
		case OPT_L0:
			return int_in(value, 0, 2, INT_MAX) || int_in(value, 0, -1, -1);
		case OPT_SCALE:
			return parse_real(value, &scale, 0, NULL) && (scale == -1 || (scale >= 0 && scale <= 1));
		case OPT_TEXT:
			return *value != '\0';
		case OPT_BOOL:
			return parse_bool(value, &b);
		case OPT_PCT:
			return int_in(value, 0, 1, 100);
		case OPT_KB:
			return int_in(value, GUC_UNIT_KB, 0, INT_MAX);
		case OPT_MB:
			return int_in(value, GUC_UNIT_MB, 0, INT_MAX);
	}
	return false;
}

static bool
sift_tbl_f2_option_check(const char *name, const char *value, const char **why)
{
	int			i = sift_find_name(sift_tbl_f2_option_names, lengthof(sift_tbl_f2_option_names), name);
	int			h = sift_find_name(sift_tbl_f2_hidden_option_names, lengthof(sift_tbl_f2_hidden_option_names), name);

	if (i < 0 && h < 0)
	{
		*why = "no such option";
		return false;
	}
	if (!value_ok(i >= 0 ? documented_kinds[i] : hidden_kinds[h], value))
	{
		*why = "the value does not fit the type of the option";
		return false;
	}
	if (i == 0 && sift_cc_policy_validate_list(value) != NULL)
	{
		*why = "compression is a policy (auto, none, lz4[:level], zstd[:level]) or a list \"policy; column=policy; ...\"";
		return false;
	}
	if (i == 1 && strcmp(value, "off") != 0 && strcmp(value, "auto") != 0)
	{
		SiftKeyOrderItem items[SIFT_KEY_ORDER_MAX];
		int			n;

		if ((*why = sift_key_order_parse(value, items, &n, true)) != NULL)
			return false;
		for (int j = 0; j < n; j++)
			pfree(items[j].name);
	}
	if (i == 5 && strcmp(value, "off") != 0 && sift_scope_parse(value, why) == NULL)
		return false;
	if (i == 6 && strcmp(value, "off") != 0 && strcmp(value, "auto") != 0 && strcmp(value, "auto:") != 0 && sift_conn_parse(value, why) == NULL)
		return false;
	if (i == 8)
		sift_f2_kll_validate(value);
	if (i == 9 && (*why = sift_epoch_parse(value, NULL, NULL)) != NULL)
		return false;
	if (i == 10 && (*why = sift_skip_index_syntax(value)) != NULL)
		return false;
	return true;
}

Datum
sift_tbl_f2_option_names_array(void)
{
	return sift_tbl_option_names_array(sift_tbl_f2_option_names, SIFT_TBL_F2_OPTIONS);
}

/* What a table that sets nothing has: the two options that a setting of the cluster stands for follow it, the others are empty (the analytics options) or ignored (those of Format 1); a table of Format 1 follows no setting */
char *
sift_tbl_f2_option_default(const char *name, const char **setting)
{
	*setting = NULL;
	if (strcmp(name, "compact_l0_threshold") == 0 || strcmp(name, "dead_scale_factor") == 0)
		return pstrdup("-1");
	if (strcmp(name, "dead_rewrite_pct") == 0)
	{
		*setting = "sift.dead_rewrite_pct";
		return psprintf("%d", sift_dead_rewrite_pct);
	}
	if (strcmp(name, "auto_defrag") == 0)
	{
		*setting = "sift.async_maintenance";
		return pstrdup(sift_async_maintenance ? "on" : "off");
	}
	return pstrdup("");
}

bool
sift_tbl_f2_option_known(const char *name)
{
	return sift_find_name(sift_tbl_f2_option_names, lengthof(sift_tbl_f2_option_names), name) >= 0 ||
		sift_find_name(sift_tbl_f2_hidden_option_names, lengthof(sift_tbl_f2_hidden_option_names), name) >= 0;
}

/* The cubes of preagg name columns of the table */
static bool
preagg_ok(Relation rel, const char *value, const char **why)
{
	SiftPreaggDecl decl;
	bool		off;

	*why = sift_preagg_decl_parse(value, sift_f2_store_open(rel)->schema, true, &decl, &off);
	return *why == NULL;
}

static void
paths_check_set(Relation rel, const char *value)
{
	sift_tbl_f2_paths_check_opt(rel, value);
	sift_tbl_f2_paths_changed(rel);
}

static bool
key_order_ok(Relation rel, const char *value, const char **why)
{
	SiftKeyOrderItem items[SIFT_KEY_ORDER_MAX];
	TupleDesc	desc = RelationGetDescr(rel);
	int			n;

	if (strcmp(value, "off") == 0 || strcmp(value, "auto") == 0)
		return true;
	if ((*why = sift_key_order_parse(value, items, &n, true)) != NULL)
		return false;
	for (int i = 0; i < n; i++)
	{
		AttrNumber	a = get_attnum(RelationGetRelid(rel), items[i].name);

		if (a > 0 && sift_f2_attr_is_virtual(TupleDescAttr(desc, a - 1)))
			ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED),
							errmsg("key_order names the column \"%s\", a virtual generated column, which table \"%s\" does not store",
								   items[i].name, RelationGetRelationName(rel)),
							errhint("Name a stored column in key_order.")));
		if (a <= 0 || !sift_f2_attr_has_leaf(TupleDescAttr(desc, a - 1)))
			ereport(ERROR, (errcode(ERRCODE_UNDEFINED_COLUMN),
							errmsg("key_order names the column \"%s\", which table \"%s\" does not have",
								   items[i].name, RelationGetRelationName(rel))));
		pfree(items[i].name);
	}
	return true;
}

static bool
scope_ok(Relation rel, const char *value, const char **why)
{
	SiftScopeSpecs *all;
	TupleDesc	desc = RelationGetDescr(rel);

	if (strcmp(value, "off") == 0)
		return true;
	all = sift_scope_parse(value, why);
	if (all == NULL)
		return false;
	for (int i = 0; i < all->n; i++)
	{
		AttrNumber	a = get_attnum(RelationGetRelid(rel), all->s[i]->fk);

		if (a <= 0 || !sift_f2_attr_has_leaf(TupleDescAttr(desc, a - 1)))
			ereport(ERROR, (errcode(ERRCODE_UNDEFINED_COLUMN),
							errmsg("scope of table \"%s\" names the column \"%s\", which it does not have",
								   RelationGetRelationName(rel), all->s[i]->fk)));
	}
	return true;
}

bool
sift_tbl_f2_option_check_set(Relation rel, const char *name, const char *value, const char **why)
{
	if (!sift_tbl_f2_option_check(name, value, why))
		return false;
	if (strcmp(name, "key_order") == 0 && !key_order_ok(rel, value, why))
		return false;
	if (strcmp(name, "scope") == 0 && !scope_ok(rel, value, why))
		return false;
	if (strcmp(name, "sketches") == 0)
		sift_f2_kll_columns(rel, NULL, value, NULL);
	if (strcmp(name, "preagg") == 0 && !preagg_ok(rel, value, why))
		return false;
	if (strcmp(name, "paths") == 0)
		paths_check_set(rel, value);
	if (sift_find_name(sift_tbl_f2_hidden_option_names, lengthof(sift_tbl_f2_hidden_option_names), name) >= 0 && !IsBinaryUpgrade)
		ereport(NOTICE, (errmsg("option \"%s\" of sift_table \"%s\" is an option of Format 1 that Format 2.0 ignores", name, RelationGetRelationName(rel)),
						 errhint("It is kept so that scripts written for pg_sift 5.1 run; take it out of them.")));
	return true;
}

typedef struct OptionLoad
{
	SiftF2StoreOpts *opts;
	MemoryContext cx;
} OptionLoad;

static const Size str_opt_off[SIFT_TBL_F2_OPTIONS] = {
	[0] = offsetof(SiftF2StoreOpts, compression),
	[1] = offsetof(SiftF2StoreOpts, key_order),
	[2] = offsetof(SiftF2StoreOpts, paths),
	[5] = offsetof(SiftF2StoreOpts, scope),
	[6] = offsetof(SiftF2StoreOpts, connect),
	[7] = offsetof(SiftF2StoreOpts, preagg),
	[8] = offsetof(SiftF2StoreOpts, sketches),
	[9] = offsetof(SiftF2StoreOpts, time_slice),
	[10] = offsetof(SiftF2StoreOpts, skip_index),
};

static void
store_value(const char *name, const char *value, void *arg)
{
	OptionLoad *load = arg;
	SiftF2StoreOpts *o = load->opts;
	MemoryContext cx = load->cx;
	int			i = sift_find_name(sift_tbl_f2_option_names, lengthof(sift_tbl_f2_option_names), name);
	bool		b;

	if (i < 0)
		return;
	if (i == 3)
		(void) parse_int(value, &o->dead_rewrite_pct, 0, NULL);
	else if (i == 11)
		(void) parse_int(value, &o->compact_l0_threshold, 0, NULL);
	else if (i == 12)
		(void) parse_real(value, &o->dead_scale_factor, 0, NULL);
	else if (i == 4)
	{
		if (parse_bool(value, &b))
			o->auto_maint = b;
	}
	else
		*(char **) ((char *) o + str_opt_off[i]) = MemoryContextStrdup(cx, value);
}

static void
sift_tbl_f2_read_options(Relation rel, SiftF2StoreOpts *o, MemoryContext cx)
{
	o->key_order = o->paths = o->compression = o->scope = o->connect = o->preagg = o->sketches = o->skip_index = o->time_slice = MemoryContextStrdup(cx, "");
	o->compact_l0_threshold = -1;
	o->dead_scale_factor = -1;
	o->auto_maint = true;
	o->vacuum_truncate = true;
	o->track_changes = true;
	sift_tbl_read_rows(RelationGetRelid(rel), true, store_value, &(OptionLoad) {o, cx});
}

void
sift_tbl_f2_load_options(Relation rel, SiftF2Store *store, MemoryContext cx)
{
	const char *terr;

	sift_tbl_f2_read_options(rel, &store->opts, cx);
	terr = sift_epoch_parse(store->opts.time_slice, &store->epoch_kind, &store->epoch_mult);
	if (terr != NULL)
		store->epoch_kind = SIFT_EPOCH_NONE;
	sift_tbl_f2_define_leaves(rel, store);
	if (store->time_unit[0] != 0 && store->epoch_kind == SIFT_EPOCH_NONE &&
		(store->opts.time_slice == NULL || store->opts.time_slice[0] == '\0'))
		store->epoch_kind = SIFT_EPOCH_DAY;
}

/* ---- key_order ---- */

static bool
leaf_sortable(Form_pg_attribute att)
{
	return sift_f2_attr_has_leaf(att) && att->attbyval && att->atttypid != FLOAT4OID && att->atttypid != FLOAT8OID;
}

static int
auto_key_attr(Relation rel)
{
	TupleDesc	desc = RelationGetDescr(rel);
	Oid			pk;

	list_free(RelationGetIndexList(rel));
	pk = rel->rd_pkindex;
	if (OidIsValid(pk))
	{
		Relation	idx = index_open(pk, AccessShareLock);
		int			first = idx->rd_index->indkey.values[0];

		index_close(idx, AccessShareLock);
		if (first > 0 && leaf_sortable(TupleDescAttr(desc, first - 1)))
			return first;
	}
	for (int a = 1; a <= desc->natts; a++)
	{
		Oid			t = TupleDescAttr(desc, a - 1)->atttypid;

		if (sift_f2_attr_has_leaf(TupleDescAttr(desc, a - 1)) && (t == DATEOID || t == TIMESTAMPOID || t == TIMESTAMPTZOID))
			return a;
	}
	return 0;
}

static void
add_key(SiftF2Store *store, int leaf, uint8 flags)
{
	store->spec.sort_flags[store->nkey] = flags;
	store->key_cols[store->nkey++] = leaf;
}

static bool
scope_key_eligible(Relation rel, const SiftF2Store *store, int leaf)
{
	Form_pg_attribute att = TupleDescAttr(RelationGetDescr(rel), store->leaf_attno[leaf] - 1);

	return sift_f2s_pair_types(att->atttypid, INT8OID) &&
		(store->kinds[leaf] == SIFT_CELL_INT || sift_f2_attr_lossless_str(store, att));
}

void
sift_tbl_f2_apply_key_order(Relation rel, SiftF2Store *store)
{
	const char *spec = store->opts.key_order;
	SiftKeyOrderItem items[SIFT_KEY_ORDER_MAX];
	int			n;
	const char *err;

	store->nkey = 0;
	if (strcmp(spec, "off") == 0)
		return;
	if (*spec == '\0' || strcmp(spec, "auto") == 0)
	{
		const struct SiftScopeDecl *scope = store->scopes;
		int			a;

		if (store->nscopes > 0 && scope_key_eligible(rel, store, scope->member_leaf))
		{
			add_key(store, scope->member_leaf, 0);
			if (scope->time_leaf >= 0 && scope->time_leaf != scope->member_leaf)
				add_key(store, scope->time_leaf, 0);
			return;
		}
		a = auto_key_attr(rel);

		if (a > 0)
			add_key(store, store->att_first[a], 0);
		return;
	}
	err = sift_key_order_parse(spec, items, &n, true);
	if (err)
		ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("invalid value for key_order: \"%s\"", spec), errdetail("%s", err)));
	for (int i = 0; i < n; i++)
	{
		const char *name = items[i].name;
		AttrNumber	a = get_attnum(RelationGetRelid(rel), name);

		if (a > 0 && sift_f2_attr_is_virtual(TupleDescAttr(RelationGetDescr(rel), a - 1)))
			ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("key_order names the column \"%s\", a virtual generated column, which table \"%s\" does not store", name, RelationGetRelationName(rel)),
							errhint("Name a stored column in key_order.")));
		if (a <= 0 || store->att_first[a] < 0)
			ereport(ERROR, (errcode(ERRCODE_UNDEFINED_COLUMN), errmsg("key_order names the column \"%s\", which table \"%s\" does not have", name, RelationGetRelationName(rel))));
		add_key(store, store->att_first[a], items[i].flags);
		pfree(items[i].name);
	}
}
