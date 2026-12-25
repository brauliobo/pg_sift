/*
 * host_pg/f2_agg_pg.h - Shared PG-API try/catch macros and prototypes for host_pg/f2_agg_pg*.c.
 */
#ifndef SIFT_HOST_PG_F2_AGG_PG_H
#define SIFT_HOST_PG_F2_AGG_PG_H

#include "host_pg/ffi_pg.h"

#define F2AGG_TRY(err, stmt) \
	do { \
		SiftStatus _st = SIFT_STATUS_OK; \
		SIFT_HOST_TRY((err), _st) { stmt; } \
		SIFT_HOST_CATCH(); \
		return _st; \
	} while (0)

#define F2AGG_TRY_VOID(err, stmt) \
	do { \
		SiftStatus _st = SIFT_STATUS_OK; \
		SIFT_HOST_TRY((err), _st) { stmt; } \
		SIFT_HOST_CATCH(); \
		(void) _st; \
	} while (0)

#define F2AGG_TRY_RET(err, ty, defval, stmt) \
	do { \
		ty volatile _res = (defval); \
		SiftStatus _st = SIFT_STATUS_OK; \
		SIFT_HOST_TRY((err), _st) { _res = (stmt); } \
		SIFT_HOST_CATCH(); \
		if (_st != SIFT_STATUS_OK) \
			_res = (defval); \
		return _res; \
	} while (0)

extern void sift_f2agg_phase_visit(uint32_t id);

#endif /* SIFT_HOST_PG_F2_AGG_PG_H */
