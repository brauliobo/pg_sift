# The tests that decode real granules: the granule writer (col/granule/fixture.c) and the decoders on the column codec, linked on the cpu stand-in of test/common.
# A test of this kind adds the sources it needs in LIB_PATH (src paths) and links GRANULE_LIB and GRANULE_FX (FX_PATH). col/granule/stubs.c holds the
# storage-layer symbols the writer and the reader reach and a test does not.
GRANULE_WRITE = col/granule/enc.c col/granule/enc_alp.c col/granule/enc_frame.c col/granule/put.c col/granule/enc_str.c col/granule/promo.c col/granule/promo_prefix.c col/granule/tid.c
GRANULE_READ  = col/granule/granule.c col/granule/dec.c col/granule/dec_alprd.c col/granule/dec_alp.c col/granule/dec_fsst.c col/granule/dec_a.c col/granule/codes.c col/granule/point_decode.c \
                col/granule/vec.c col/f2/view.c col/granule/cfilt/str_simd.c col/like/simd.c col/like/x86.c col/like/neon.c
GRANULE_LIB   = core/par/arena.c $(CODEC_SRC) $(GRANULE_WRITE) $(GRANULE_READ) \
                col/f1/kern/kern.c col/f1/kern/avx2.c col/f1/kern/avx512.c col/f1/kern/neon.c \
                bm25/bitmap/avx2.c bm25/bitmap/avx512.c bm25/bitmap/neon.c
GRANULE_FX    = $(B)/col/granule/fixture.o $(B)/col/granule/stubs.o $(CPU)

TESTS    += col/granule/decode
AUTOSTUB += col/granule/decode
LIB_col/granule/decode = $(GRANULE_LIB)
FX_col/granule/decode  = $(GRANULE_FX)

TESTS    += col/granule/bounds
AUTOSTUB += col/granule/bounds
LIB_col/granule/bounds = $(GRANULE_LIB)
FX_col/granule/bounds  = $(GRANULE_FX)

TESTS    += col/granule/part/codecs
AUTOSTUB += col/granule/part/codecs
LIB_col/granule/part/codecs = core/par/arena.c $(CODEC_SRC) $(GRANULE_WRITE) col/granule/part/codecs.c
FX_col/granule/part/codecs  = $(CPU)

TESTS    += col/granule/dict_guard
AUTOSTUB += col/granule/dict_guard
LIB_col/granule/dict_guard = $(GRANULE_LIB)
FX_col/granule/dict_guard  = $(GRANULE_FX)

TESTS    += col/granule/fsst_range
AUTOSTUB += col/granule/fsst_range
LIB_col/granule/fsst_range = $(GRANULE_LIB)
FX_col/granule/fsst_range  = $(GRANULE_FX)

TESTS    += col/granule/sparse_guard
AUTOSTUB += col/granule/sparse_guard
LIB_col/granule/sparse_guard = $(GRANULE_LIB)
FX_col/granule/sparse_guard  = $(CPU)

TESTS    += col/granule/str_corrupt
AUTOSTUB += col/granule/str_corrupt
LIB_col/granule/str_corrupt = $(GRANULE_LIB)
FX_col/granule/str_corrupt  = $(GRANULE_FX)

TESTS    += col/granule/key_present
AUTOSTUB += col/granule/key_present
LIB_col/granule/key_present = $(GRANULE_LIB)
FX_col/granule/key_present  = $(GRANULE_FX)
