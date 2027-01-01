# The chunk codec of col/codec on pool threads (the cpu module is test/common/cpushim.c) and the decoders under it.
CODEC_SRC = \
            bm25/kernels/kernels.c bm25/kernels/avx2.c bm25/kernels/avx512.c bm25/kernels/neon.c bm25/analyze/analyze.c bm25/analyze/config.c \
            bm25/analyze/stem.c bm25/bitmap/scalar.c
CPU       = $(B)/cpushim.o

TESTS += col/codec/chunk col/codec/decoders
LIB_col/codec/chunk = $(CODEC_SRC)
FX_col/codec/chunk     = $(CPU)
LIB_col/codec/decoders =
TESTS += col/fsst
LIB_col/fsst =

TESTS += col/codec/basic
LIB_col/codec/basic = $(CODEC_SRC)
FX_col/codec/basic = $(CPU)
TESTS += col/codec/range
LIB_col/codec/range = $(LIB_col/codec/basic)
FX_col/codec/range = $(CPU)
TESTS += col/codec/simd
LIB_col/codec/simd = $(LIB_col/codec/basic)
FX_col/codec/simd = $(CPU)

ENC_SRC = col/schema.c \
 $(wildcard $(SRC)/col/f1/dict/*.c)
ENC_LIB = $(LIB_col/codec/basic) $(patsubst $(SRC)/%,%,$(ENC_SRC))
ENC_TEST = $(B)/col/codec/enc/gen.o

$(foreach t,batch chunk gen record roundtrip schema sizes wide,$(eval XFLAGS_col/codec/enc/$(t) = -DSIFT_TESTING))
TESTS += col/codec/enc/roundtrip col/codec/enc/sizes
AUTOSTUB += col/codec/enc/roundtrip col/codec/enc/sizes
LIB_col/codec/enc/roundtrip = $(ENC_LIB)
LIB_col/codec/enc/sizes = $(ENC_LIB)
FX_col/codec/enc/roundtrip = $(CPU) $(ENC_TEST) $(addprefix $(B)/col/codec/enc/,schema.o batch.o chunk.o record.o)
FX_col/codec/enc/sizes = $(CPU) $(ENC_TEST)
TESTS += col/codec/enc/wide
AUTOSTUB += col/codec/enc/wide
LIB_col/codec/enc/wide = $(ENC_LIB)
FX_col/codec/enc/wide = $(CPU)

TESTS += col/f1/setsum
AUTOSTUB += col/f1/setsum
LIB_col/f1/setsum = col/f1/setsum.c col/f1/point.c
