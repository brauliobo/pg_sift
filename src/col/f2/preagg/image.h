#ifndef SIFT_PREAGG_IMAGE_H
#define SIFT_PREAGG_IMAGE_H

#include "col/f2/preagg/v2.h"

typedef struct SiftPreaggImage SiftPreaggImage;

typedef struct SiftPreaggPriorImageRemap
{
	SiftPreaggImage *images;
	const SiftDictEnc *const *prior_dicts;
	const Bitmapset *local;
	int			ncols;
} SiftPreaggPriorImageRemap;

extern SiftPreaggImage *sift_preagg_images_begin(const Bitmapset *leaves, int ncols, const SiftDictEnc **dicts);
extern bool sift_preagg_image_intern(SiftPreaggImage *images, int leaf, const char *bytes, uint32 len, uint32 *code_out);
extern bool sift_preagg_image_add_dict(SiftPreaggImage *images, int leaf, const SiftDictEnc *src, uint32 *remap_out);
extern bool sift_preagg_image_codes(SiftPreaggImage *images, int leaf, SiftColIn *col, int nrows,
								   const bool *selected, bool strip_header, const SiftDictEnc *dict);
extern bool sift_preagg_images_finish(SiftPreaggImage *images, const Bitmapset *leaves, const SiftDictEnc **dicts);
extern bool sift_preagg_v2_remap_images(SiftPreaggBuild *b, uint32 ng, const SiftDictEnc *const *dicts, int ndicts);
extern bool sift_preagg_remap_prior_image_key(void *arg, int leaf, int64 *key);

#endif
