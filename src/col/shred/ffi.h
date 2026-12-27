#ifndef SIFT_COL_SHRED_FFI_H
#define SIFT_COL_SHRED_FFI_H

#include "col/shred/shred.h"
#include "utils/array.h"
#include "utils/jsonb.h"

/* A decimal number as its text spells it (col/shred/dec.c) */
typedef struct SiftShredDec
{
	bool		neg;
	const char *ip;				/* integer digits */
	int			nint;
	const char *fp;				/* fraction digits */
	int			nfrac;
	long		ex;				/* exponent, clamped to +-100000 */
} SiftShredDec;

extern bool sift_shred_dec_parse(const char *s, int len, SiftShredDec *d);
extern bool sift_shred_dec_float(const SiftShredDec *d, const char *text, int len, bool is4, double *out);

extern bool sift_shred_array_elem_ok(Oid elem);

typedef struct SiftShredRecheck
{
	const SiftShredSpec *spec;
	uint8	   *col;			/* [spec->ncols] SiftRecheckCol */
	uint8	   *grp;			/* [spec->ngroups] SiftRecheckGroup */
	FmgrInfo   *in;				/* [spec->ncols] the input function of a bool, integer or float column */
	ErrorData  *err;			/* the first error SQL raises for the document being walked (NULL: none) */
	int			poison_grp;		/* the value just read raised in a group read as a whole (SRG_RECORDSET): its list is OVERFLOW; -1: none */
	MemoryContext err_cx;
} SiftShredRecheck;

/* SiftShred.pay_fn of a jsonb walk: the value (a JsonbValue) as a palloc'd jsonb datum */
extern const char *sift_shred_pay_jsonb(const void *ev, uint32 *len);

/* The integer the jsonb payload of a value an integer leaf kept aside equals (3.0 is 3); false: none (a fraction, a value out of int8, no number) */
extern bool sift_shred_held_int(const char *payload, uint32 len, int64 *out);

#endif
