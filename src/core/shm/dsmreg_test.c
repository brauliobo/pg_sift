/*
 * core/shm/dsmreg_test.c - SQL test helpers for the dynamic shared memory registry
 * (core/shm/dsmreg.h), compiled only with SIFT_TESTING.
 */
#include "postgres.h"

#ifdef SIFT_TESTING

#include "funcapi.h"
#include "storage/dsm.h"
#include "utils/builtins.h"

#include "core/shm/dsmreg.h"

PG_FUNCTION_INFO_V1(sift_test_dsm_deferred);
PG_FUNCTION_INFO_V1(sift_test_dsm_register);
PG_FUNCTION_INFO_V1(sift_test_dsm_join);
PG_FUNCTION_INFO_V1(sift_test_dsm_layout);
PG_FUNCTION_INFO_V1(sift_test_dsm_attach);
PG_FUNCTION_INFO_V1(sift_test_dsm_magic);
PG_FUNCTION_INFO_V1(sift_test_dsm_entries);
PG_FUNCTION_INFO_V1(sift_test_dsm_alive);

Datum
sift_test_dsm_deferred(PG_FUNCTION_ARGS)
{
	ReturnSetInfo *rsi = (ReturnSetInfo *) fcinfo->resultinfo;

	InitMaterializedSRF(fcinfo, 0);
	for (int i = 0; i < SIFT_DSM_DEFERRED_MAX && sift_dsm_deferred[i].n > 0; i++)
	{
		Datum		v[2] = {CStringGetTextDatum(sift_dsm_deferred[i].name), Int64GetDatum(sift_dsm_deferred[i].n)};
		bool		nulls[2] = {false, false};

		tuplestore_putvalues(rsi->setResult, rsi->setDesc, v, nulls);
	}
	return (Datum) 0;
}

static void
dsm_test_init(SIFT_DSM_INIT_ARGS)
{
}

Datum
sift_test_dsm_register(PG_FUNCTION_ARGS)
{
	sift_dsm_test_register(text_to_cstring(PG_GETARG_TEXT_PP(0)), PG_GETARG_INT64(1), dsm_test_init);
	PG_RETURN_VOID();
}

Datum
sift_test_dsm_join(PG_FUNCTION_ARGS)
{
	sift_dsm_join(text_to_cstring(PG_GETARG_TEXT_PP(0)), PG_GETARG_INT64(1), dsm_test_init);
	PG_RETURN_VOID();
}

typedef struct LayoutProbe
{
	int32		stamp;
	int32		pad;
	int64		calls;
} LayoutProbe;

static int32 layout_probe_stamp;

static void
layout_probe_init(SIFT_DSM_INIT_ARGS)
{
	LayoutProbe *p = ptr;

	memset(p, 0, sizeof(LayoutProbe));
	p->stamp = layout_probe_stamp;
}

Datum
sift_test_dsm_layout(PG_FUNCTION_ARGS)
{
	LayoutProbe *p;

	layout_probe_stamp = PG_GETARG_INT32(0);
	snprintf(sift_dsm_test_build, sizeof(sift_dsm_test_build), "layout%d", layout_probe_stamp);
	p = sift_dsm_join(text_to_cstring(PG_GETARG_TEXT_PP(1)), PG_GETARG_INT64(2), layout_probe_init);
	sift_dsm_test_build[0] = '\0';
	PG_RETURN_INT64((int64) p->stamp * 1000000 + ++p->calls);
}

Datum
sift_test_dsm_attach(PG_FUNCTION_ARGS)
{
	bool		failed = false;

	PG_RETURN_BOOL(sift_dsm_attach(text_to_cstring(PG_GETARG_TEXT_PP(0)), PG_GETARG_INT64(1), dsm_test_init, &failed, "the test tables", NULL, false) != NULL);
}

Datum
sift_test_dsm_magic(PG_FUNCTION_ARGS)
{
	PG_RETURN_INT64(sift_dsm_test_magic((uint32) PG_GETARG_INT64(0)));
}

Datum
sift_test_dsm_entries(PG_FUNCTION_ARGS)
{
	ReturnSetInfo *rsinfo = (ReturnSetInfo *) fcinfo->resultinfo;
	const char *name,
			   *build;
	uint64		size;
	dsm_handle	handle;
	uint32		users;
	const bool	exclude_self = PG_NARGS() > 0 && PG_GETARG_BOOL(0);

	InitMaterializedSRF(fcinfo, 0);
	for (int i = 0; sift_dsm_entry(i, exclude_self, &name, &build, &size, &handle, &users); i++)
	{
		Datum		v[5] = {CStringGetTextDatum(name), CStringGetTextDatum(build), Int64GetDatum(size), Int64GetDatum(handle), Int32GetDatum(users)};
		bool		n[5] = {false};

		if (handle != DSM_HANDLE_INVALID)
			tuplestore_putvalues(rsinfo->setResult, rsinfo->setDesc, v, n);
	}
	return (Datum) 0;
}

Datum
sift_test_dsm_alive(PG_FUNCTION_ARGS)
{
	dsm_segment *seg = dsm_attach((dsm_handle) PG_GETARG_INT64(0));

	if (seg != NULL)
		dsm_detach(seg);
	PG_RETURN_BOOL(seg != NULL);
}

#endif							/* SIFT_TESTING */
