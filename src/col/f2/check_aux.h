/*
 * col/f2/check_aux.h - the auxiliary sections of a part of format major 2 checked whole, as sift.check() reads them: each validator takes the bytes of one section (its checksum already
 * verified by sift_part_read_section) and says what is wrong with them, NULL when nothing is. No validator reads past the bytes it is given, whatever they hold.
 */
#ifndef SIFT_F2_CHECK_AUX_H
#define SIFT_F2_CHECK_AUX_H

#include "core/host.h"

#include "col/f2/key/marks.h"
#include "col/granule/granule.h"

/* The part the sections are of: its granules (the directory, already checked by the reader) and its columns */
typedef struct SiftAuxPart
{
	uint32		ngranules;
	uint16		ncols;
	const SiftGranuleDesc *dir;
	const SiftKeySpec *km_spec;	/* the key of the marks, of the sort order of the part; NULL: it sorts by no such key */
} SiftAuxPart;

/* What is wrong with section tag of the part, NULL when nothing is or the tag is not one checked here */
extern const char *sift_aux_check(const SiftAuxPart *p, uint16 tag, const void *sec, uint64 len);

/* What is wrong with the part having no section tag, NULL when nothing is: granules that keep row versions need SEC_VERS */
extern const char *sift_aux_check_absent(const SiftAuxPart *p, uint16 tag);

/* Whether sift_aux_check validates section tag, for its caller to read it */
extern bool sift_aux_checked(uint16 tag);

#endif							/* SIFT_F2_CHECK_AUX_H */
