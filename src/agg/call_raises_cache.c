/*
 * agg/call_raises_cache.c - funcid-keyed cache for builtin raising classification (agg/call_raises.h).
 */
#include "postgres.h"

#include "access/htup_details.h"
#include "catalog/pg_proc.h"
#include "catalog/pg_type_d.h"
#include "nodes/nodeFuncs.h"
#include "utils/builtins.h"
#include "utils/syscache.h"

#include "agg/call_raises.h"
#include "core/catmemo.h"
#include "core/damage.h"
#include "core/dispatch.h"

enum
{
	BUILTIN_NEVER_RAISES = 1,
	BUILTIN_ALWAYS_RAISES = 2,
	BUILTIN_CHECK_ARGS = 3
};

static uint8
classify_builtin_name(const char *name)
{
	static const char *const arg_checked[] = {
		"numeric", "substring", "split_part", "generate_series", "current_setting",
		"jsonb_build_object", "json_build_object", "jsonb_build_array", "json_build_array",
		"timestamp_trunc", "timestamptz_trunc", "timestamptz_trunc_zone", "interval_trunc",
		"timestamp_part", "timestamptz_part", "interval_part", "time_part", "timetz_part",
		"text_substr", "bytea_substr",
		"textregexeq", "textregexne", "nameregexeq", "nameregexne",
		"texticregexeq", "texticregexne", "nameicregexeq", "nameicregexne"
	};

	if (strncmp(name, "pg_advisory_", 12) == 0 || strncmp(name, "pg_try_advisory_", 16) == 0)
		return BUILTIN_ALWAYS_RAISES;
	if (strncmp(name, "jsonb_path_", 11) == 0)
	{
		if (strstr(name, "_opr") != NULL)
			return BUILTIN_NEVER_RAISES;
		return strncmp(name + 11, "match", 5) == 0 ? BUILTIN_ALWAYS_RAISES : BUILTIN_CHECK_ARGS;
	}
	if (strcmp(name, "numeric_int4") == 0)
		return BUILTIN_CHECK_ARGS;
	for (int i = 0; i < lengthof(arg_checked); i++)
		if (strcmp(name, arg_checked[i]) == 0)
			return BUILTIN_CHECK_ARGS;
	if (agg_call_is_raising_name(name))
	{
		if ((strncmp(name, "int", 3) == 0 && (strstr(name, "div") != NULL || strstr(name, "mod") != NULL)) ||
			strncmp(name, "date", 4) == 0 || strncmp(name, "time", 4) == 0 ||
			strncmp(name, "interval", 8) == 0 || strcmp(name, "integer_pl_date") == 0 ||
			strcmp(name, "overlaps_timestamp") == 0 || strcmp(name, "mul_d_interval") == 0 ||
			strncmp(name, "justify_", 8) == 0 || strcmp(name, "float8_timestamptz") == 0)
			return BUILTIN_CHECK_ARGS;
		return BUILTIN_ALWAYS_RAISES;
	}
	if (strncmp(name, "int", 3) == 0)
	{
		const size_t w = strspn(name + 3, "248");

		if (w >= 1 && w <= 2)
		{
			const char *op = name + 3 + w;

			if (strcmp(op, "pl") == 0 || strcmp(op, "mi") == 0 || strcmp(op, "mul") == 0 ||
				strcmp(op, "um") == 0 || strcmp(op, "abs") == 0)
				return BUILTIN_CHECK_ARGS;
		}
	}
	return BUILTIN_NEVER_RAISES;
}

typedef struct BuiltinProcCacheEntry
{
	Oid			fid;
	uint64		gen;
	Oid			prorettype;
	uint8		cls;
	char		provolatile;
	bool		proretset;
	bool		vol_quiet_noargs;
} BuiltinProcCacheEntry;

#define BUILTIN_PROC_CACHE_N 512
#define BUILTIN_PROC_CACHE_MASK (BUILTIN_PROC_CACHE_N - 1)
#define BUILTIN_PROC_CACHE_PROBES 8

static const BuiltinProcCacheEntry *
lookup_builtin_proc(Oid fid)
{
	static BuiltinProcCacheEntry cache[BUILTIN_PROC_CACHE_N];
	static SiftCatMemo proc_memo_ring = {.syscache = true};
	static bool hooked;
	uint64		gen;
	uint32		h;
	BuiltinProcCacheEntry *slot = NULL;
	HeapTuple	tup;
	Form_pg_proc p;
	char	   *src;
	uint8		c1,
				c2,
				cls;

	if (!hooked)
	{
		sift_syscache_register(PROCOID, sift_catmemo_inval, PointerGetDatum(&proc_memo_ring));
		hooked = true;
	}
	gen = sift_catmemo_gen(&proc_memo_ring);
	h = (uint32) ((fid * 2654435761U) & BUILTIN_PROC_CACHE_MASK);
	for (int i = 0; i < BUILTIN_PROC_CACHE_PROBES; i++)
	{
		BuiltinProcCacheEntry *e = &cache[(h + i) & BUILTIN_PROC_CACHE_MASK];

		if (e->gen == gen && e->fid == fid)
			return e;
		if (slot == NULL && (e->gen != gen || e->fid == InvalidOid))
			slot = e;
	}
	if (slot == NULL)
		slot = &cache[h];
	tup = SearchSysCache1(PROCOID, ObjectIdGetDatum(fid));
	SIFT_INVARIANT(HeapTupleIsValid(tup), "function %u of an expression is in pg_proc", fid);
	p = (Form_pg_proc) GETSTRUCT(tup);
	src = TextDatumGetCString(SysCacheGetAttrNotNull(PROCOID, tup, Anum_pg_proc_prosrc));
	c1 = classify_builtin_name(NameStr(p->proname));
	c2 = strcmp(NameStr(p->proname), src) == 0 ? c1 : classify_builtin_name(src);
	if (c1 == BUILTIN_CHECK_ARGS || c2 == BUILTIN_CHECK_ARGS)
		cls = BUILTIN_CHECK_ARGS;
	else if (c1 == BUILTIN_ALWAYS_RAISES || c2 == BUILTIN_ALWAYS_RAISES)
		cls = BUILTIN_ALWAYS_RAISES;
	else
		cls = BUILTIN_NEVER_RAISES;
	*slot = (BuiltinProcCacheEntry) {
		.fid = fid,
		.gen = gen,
		.prorettype = p->prorettype,
		.cls = cls,
		.provolatile = p->provolatile,
		.proretset = p->proretset,
		.vol_quiet_noargs = p->provolatile == PROVOLATILE_VOLATILE && agg_volatile_call_quiet(src, NIL)
	};
	pfree(src);
	ReleaseSysCache(tup);
	return slot;
}

static bool
builtin_planned_constant(const BuiltinProcCacheEntry *e, List *args, Oid result, bool unfolded, int in_body, bool unplanned)
{
	if (unfolded || in_body > 0 || unplanned || e->provolatile != PROVOLATILE_IMMUTABLE ||
		e->proretset || result == RECORDOID || e->prorettype == RECORDOID)
		return false;
	foreach_ptr(Node, a, args)
		if (!IsA(a, Const))
			return false;
	return true;
}

bool
agg_builtin_fid_raises(Oid fid, List *args, Oid result, Oid inputcollid,
					   bool unfolded, int in_body, bool unrun, bool unplanned,
					   Node *quals, List *rtable, List *queries, bool ignore_bc_trunc)
{
	const BuiltinProcCacheEntry *e = lookup_builtin_proc(fid);

	if (unrun && ((e->provolatile == PROVOLATILE_VOLATILE && !(e->vol_quiet_noargs && args == NIL)) ||
				  (unplanned && agg_unplanned_const_call(fid, args))))
		return true;
	if (builtin_planned_constant(e, args, result, unfolded, in_body, unplanned))
		return false;
	if (e->cls == BUILTIN_NEVER_RAISES)
	{
		if (agg_type_user_range(result))
			return true;
		foreach_ptr(Node, a, args)
			if (agg_type_user_compared(exprType(a)))
				return true;
		return false;
	}
	if (e->cls == BUILTIN_ALWAYS_RAISES)
		return true;
	{
		HeapTuple	tup = SearchSysCache1(PROCOID, ObjectIdGetDatum(fid));
		char	   *src;
		bool		r;

		SIFT_INVARIANT(HeapTupleIsValid(tup), "function %u of an expression is in pg_proc", fid);
		src = TextDatumGetCString(SysCacheGetAttrNotNull(PROCOID, tup, Anum_pg_proc_prosrc));
		r = agg_builtin_call_raises_queries(NameStr(((Form_pg_proc) GETSTRUCT(tup))->proname), src, args, result, inputcollid, quals, rtable, queries, ignore_bc_trunc);
		pfree(src);
		ReleaseSysCache(tup);
		return r;
	}
}
