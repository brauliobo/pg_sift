# Standalone analyzer harness. `make` builds an optimized binary, `make
# SANITIZE=1` an ASan/UBSan one; `make fetch` downloads the Unicode 16.0 and
# Snowball reference data into $(DATA); `make check` runs the stemmer
# vocabulary, the exhaustive analyze(t) == [t] check, the invariant fuzzer
# and the differential reference test;
# `./harness bench FILE [MODE [STEM]]` measures throughput (one doc per line).
include ../../test/common/rules.mk
PGLIB += -L$(shell $(PG_CONFIG) --pkglibdir)
CFLAGS = -I../.. -O2 -g $(SIFT_BASE_ISA) $(SIFT_PREFIX_MAP) -Wall -Werror -Wno-unused-function $(SIFT_INC) $(SIFT_TEST_INC) -I$(PGINC) $(SIFT_PGCPP)
ifdef SANITIZE
CFLAGS += -O1 -fsanitize=address,undefined -fno-sanitize-recover=all -fno-omit-frame-pointer
endif
LIBS = $(PGLIB) -lpgcommon -lpgport $(SIFT_PGLIBS) -lm
DATA ?= data
# LeakSanitizer is on: the stub frees its palloc arena at exit (test/common/mcxtshim.c), so what it reports is a real malloc leak

HARNESS ?= harness
MODULE   = $(SRC)/bm25/analyze
OBJDIR   = $(HARNESS).$(if $(SANITIZE),asan,plain).obj
OBJS     = $(addprefix $(OBJDIR)/,harness.o cpushim.o pgshim.o mcxtshim.o xactshim.o analyze.o config.o stem.o)
vpath %.c $(MODULE) $(COMMON)

$(OBJDIR)/cpushim.o: CFLAGS += -DSIFT_CPUSHIM_DETECT_ONLY -DSIFT_CPUSHIM_NO_SIFT_K

$(HARNESS): $(OBJS)
	$(CC) $(CFLAGS) -o $@ $(OBJS) $(LIBS)

$(OBJDIR)/%.o: %.c Makefile $(COMMON)/rules.mk
	@mkdir -p $(@D)
	$(CCACHE) $(CC) $(CFLAGS) -MMD -MP -c -o $@ $<

-include $(OBJS:.o=.d)

check: $(HARNESS)
	$(abspath $(HARNESS)) stem $(DATA)/en_voc.txt $(DATA)/en_output.txt
	$(abspath $(HARNESS)) invariant $(DATA)/en_voc.txt
	$(abspath $(HARNESS)) fuzz 200000 1
	python3 -I reference.py $(DATA)/ucd $(abspath $(HARNESS)) 3000

UCD = https://www.unicode.org/Public/16.0.0/ucd
SNOWBALL = https://raw.githubusercontent.com/snowballstem/snowball-data/master/english
fetch:
	mkdir -p $(DATA)/ucd/emoji
	curl -sSf -o $(DATA)/ucd/Scripts.txt $(UCD)/Scripts.txt
	curl -sSf -o $(DATA)/ucd/DerivedCoreProperties.txt $(UCD)/DerivedCoreProperties.txt
	curl -sSf -o $(DATA)/ucd/emoji/emoji-data.txt $(UCD)/emoji/emoji-data.txt
	curl -sSf -o $(DATA)/en_voc.txt $(SNOWBALL)/voc.txt
	curl -sSf -o $(DATA)/en_output.txt $(SNOWBALL)/output.txt

clean:
	rm -rf $(HARNESS) $(HARNESS).plain.obj $(HARNESS).asan.obj

.PHONY: check fetch clean
