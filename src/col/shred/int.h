/*
 * col/shred/int.h - shared between col/shred/shred.c (the shredder) and col/shred/spec.c (the spec parser): the node tree the parser builds and the
 * shredder walks; and the decimal numbers of col/shred/dec.c.
 */
#ifndef SIFT_SHRED_INT_H
#define SIFT_SHRED_INT_H

#include "col/shred/shred.h"

typedef enum NodeKind
{
	N_OBJ,
	N_LEAF,
	N_LIST,
	N_MAP
} NodeKind;

typedef struct Member
{
	char	   *key;
	int			len;
	SiftShredNode *node;
} Member;

struct SiftShredNode
{
	NodeKind	kind;
	int			col;			/* LEAF */
	SiftShredType type;			/* LEAF */
	uint32		maxlen;			/* LEAF text */
	int			group;			/* OBJ, LEAF: the group whose element they sit in; LIST, MAP: their own group */
	int			pgroup;			/* LIST, MAP: the group of the element the list hangs from */
	SiftShredNode *elem;	/* LIST, MAP: what each element is */
	int			nmembers;		/* OBJ, sorted by (len, bytes) like the keys of a jsonb */
	int			capmembers;
	Member	   *members;
};

extern Member *find_member(const SiftShredNode *n, const char *key, int len, int *pos);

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
extern bool sift_shred_dec_integral(const SiftShredDec *d, uint64 *mag);
extern bool sift_shred_dec_float(const SiftShredDec *d, const char *text, int len, bool is4, double *out);

#endif							/* SIFT_SHRED_INT_H */
