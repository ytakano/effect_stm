# Run from this directory or with make -C paper/ja.
PYTHON ?= python3
UPLATEX ?= uplatex
DVIPDF ?= dvipdfmx
OUT := ../../target/paper-ja
ROOT := ../..
export MPLCONFIGDIR ?= $(abspath ../../target/paper-mpl)
export TZ := UTC
export SOURCE_DATE_EPOCH ?= $(shell cat data/SOURCE_DATE_EPOCH)
TEXFLAGS := -interaction=nonstopmode -halt-on-error -file-line-error -output-directory=$(OUT)
PLOT := $(PYTHON) -B -m bench.paper.plot --publication paper/ja/data
TABLES := $(PYTHON) -B -m bench.paper.tables --publication paper/ja/data paper/ja/tables

.PHONY: all pdf compile regenerate figures tables check check-pdf
all: pdf

pdf: compile
	cp $(OUT)/main.pdf main.pdf

check-pdf: compile
	cmp main.pdf $(OUT)/main.pdf

compile:
	mkdir -p $(OUT)
	$(UPLATEX) $(TEXFLAGS) main.tex
	$(UPLATEX) $(TEXFLAGS) main.tex
	$(UPLATEX) $(TEXFLAGS) main.tex
	! grep -E 'Overfull|undefined (references|citations)|Rerun to get' $(OUT)/main.log
	$(DVIPDF) -q -f uptex-haranoaji.map -o $(OUT)/main.pdf $(OUT)/main.dvi

regenerate: figures tables
	$(MAKE) pdf

figures:
	cd $(ROOT) && $(PLOT) paper/ja/figures --layout paper/ja/layout.json

tables:
	cd $(ROOT) && $(TABLES)

check:
	cd data && sha256sum -c SHA256SUMS
	cd $(ROOT) && $(TABLES) --check
	cd $(ROOT) && $(PLOT) target/paper-ja/replot --layout paper/ja/layout.json
	for name in axes.json figure1.pdf figure2.pdf figure3.pdf figure4.pdf figure5.pdf figure6.pdf figure7.pdf ordering.pdf; do \
		cmp "figures/$$name" "$(OUT)/replot/$$name" || exit 1; \
	done
