#include "postgres.h"

#include "fmgr.h"

#include "col/f2/derived/derived.h"

PG_FUNCTION_INFO_V1(sift_scope_handler);

typedef struct ScopeReloptions
{
	SiftDerivedOptions common;
	int         pairs;
} ScopeReloptions;

static bytea *
scope_options(Datum opts, bool validate)
{
	static relopt_kind stub_relopt_kind;
	static const relopt_parse_elt tab[] = {
		SIFT_DERIVED_RELOPTS(ScopeReloptions, common),
		{"pairs", RELOPT_TYPE_STRING, offsetof(ScopeReloptions, pairs)}
	};

	if (stub_relopt_kind == 0)
	{
		stub_relopt_kind = sift_derived_register_options();
		add_string_reloption(stub_relopt_kind, "pairs", "Relations that define the scope", NULL, NULL, ShareUpdateExclusiveLock);
	}
	return (bytea *) build_reloptions(opts, validate, stub_relopt_kind, sizeof(ScopeReloptions), tab, lengthof(tab));
}

const SiftDerivedOps sift_scope_derived_ops = {
	.kind = SIFT_AM_SCOPE,
	.options = scope_options
};

static IndexBuildResult *
unavailable(Relation table, Relation index, IndexInfo *info)
{
	ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("this derived access method is not available yet"),
					errhint("Install a release that implements this access method.")));
	return NULL;
}

Datum
sift_scope_handler(PG_FUNCTION_ARGS)
{
	IndexAmRoutine *am = sift_derived_routine(&sift_scope_derived_ops);

	am->ambuild = unavailable;
	PG_RETURN_POINTER(am);
}
