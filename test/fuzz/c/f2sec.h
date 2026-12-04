/*
 * f2sec.h - the modes of the f2granule target (f2granule.c) that read the sections of a Format 2 part and of a scope object (f2sec.c): a part image with its pre-aggregates and skipping
 * indexes, a scope object, the day blocks of a scope, and the entity-month section of a scope. Each takes the Job of one input and the seeds go to FZ_GEN.
 */
#ifndef FZ_F2SEC_H
#define FZ_F2SEC_H

#include "postgres.h"

typedef struct Job
{
	uint8	   *p;
	uint32		len;
	uint32		arg;
} Job;

extern void fz_emit(const char *dir, const char *name, int mode, uint32 arg, const void *p, size_t len);

extern void part_run(void *a);
extern void scope_obj_run(void *a);
extern void dayblock_run(void *a);
extern void ent_month_run(void *a);

/* The seeds of the modes from MODE_PART on, written with the writers of the format */
extern void f2sec_gen(const char *dir, int mode_part);

#endif							/* FZ_F2SEC_H */
