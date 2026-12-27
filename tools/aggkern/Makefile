# Standalone equivalence tests for the 2048-row operators.
OUT ?= /tmp/sift-aggkern-tools
N   ?= 20

ifdef SANITIZE
OUT := $(OUT)-san
endif

.PHONY: test clean

test:
	$(MAKE) -C ../../test/unit B=$(abspath $(OUT)) MODE=$(if $(SANITIZE),asan,plain) VPATH=$(CURDIR) $(abspath $(OUT))/test
	$(OUT)/test $(N)

clean:
	rm -rf $(OUT) $(OUT)-san
