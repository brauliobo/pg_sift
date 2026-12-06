/*
 * core/test_guc.h - table-driven registration of SIFT_TESTING GUCs
 */
#ifndef SIFT_TEST_GUC_H
#define SIFT_TEST_GUC_H

#include <limits.h>

#include "utils/guc.h"

typedef struct SiftTestBoolGuc
{
	const char *name;
	const char *desc;
	bool	   *var;
	bool		boot;
} SiftTestBoolGuc;

typedef struct SiftTestIntGuc
{
	const char *name;
	const char *desc;
	int		   *var;
	int			boot;
	int			min;
	int			max;
	int			flags;
	GucIntAssignHook assign;
	bool		sighup;
} SiftTestIntGuc;

typedef struct SiftTestRealGuc
{
	const char *name;
	const char *desc;
	double	   *var;
	double		boot;
	double		min;
	double		max;
} SiftTestRealGuc;

typedef struct SiftTestStringGuc
{
	const char *name;
	const char *desc;
	char	  **var;
	const char *boot;
	GucStringCheckHook check;
	GucStringAssignHook assign;
	GucShowHook show;
} SiftTestStringGuc;

static inline void
sift_test_register_bools(const SiftTestBoolGuc *gucs, int n)
{
	for (int i = 0; i < n; i++)
		DefineCustomBoolVariable(gucs[i].name, gucs[i].desc, NULL,
								 gucs[i].var, gucs[i].boot,
								 PGC_USERSET, GUC_NOT_IN_SAMPLE, NULL, NULL, NULL);
}

static inline void
sift_test_register_ints(const SiftTestIntGuc *gucs, int n)
{
	for (int i = 0; i < n; i++)
		DefineCustomIntVariable(gucs[i].name, gucs[i].desc, NULL,
								gucs[i].var, gucs[i].boot, gucs[i].min,
								gucs[i].max ? gucs[i].max : INT_MAX,
								gucs[i].sighup ? PGC_SIGHUP : PGC_USERSET,
								gucs[i].flags | GUC_NOT_IN_SAMPLE,
								NULL, gucs[i].assign, NULL);
}

static inline void
sift_test_register_reals(const SiftTestRealGuc *gucs, int n)
{
	for (int i = 0; i < n; i++)
		DefineCustomRealVariable(gucs[i].name, gucs[i].desc, NULL,
								 gucs[i].var, gucs[i].boot, gucs[i].min, gucs[i].max,
								 PGC_USERSET, GUC_NOT_IN_SAMPLE, NULL, NULL, NULL);
}

static inline void
sift_test_register_strings(const SiftTestStringGuc *gucs, int n)
{
	for (int i = 0; i < n; i++)
		DefineCustomStringVariable(gucs[i].name, gucs[i].desc, NULL,
								   gucs[i].var, gucs[i].boot ? gucs[i].boot : "",
								   PGC_USERSET, GUC_NOT_IN_SAMPLE,
								   gucs[i].check, gucs[i].assign, gucs[i].show);
}

#define SIFT_TEST_REG_BOOLS(a)		sift_test_register_bools((a), lengthof(a))
#define SIFT_TEST_REG_INTS(a)		sift_test_register_ints((a), lengthof(a))
#define SIFT_TEST_REG_REALS(a)		sift_test_register_reals((a), lengthof(a))
#define SIFT_TEST_REG_STRINGS(a)	sift_test_register_strings((a), lengthof(a))

#endif							/* SIFT_TEST_GUC_H */
