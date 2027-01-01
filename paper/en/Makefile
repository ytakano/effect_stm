# Only figures, tables, regenerate, and check need the rest of the repository.
PYTHON ?= python3
PDFLATEX ?= pdflatex
OUT := .build
export TZ := UTC
export SOURCE_DATE_EPOCH ?= 1798780844
TEXFLAGS := -no-shell-escape -interaction=nonstopmode -halt-on-error -file-line-error -output-directory=$(OUT)
TEX := main.tex preamble.tex introduction.tex design.tex implementation.tex \
       evaluation.tex performance.tex optimizations.tex discussion.tex \
       related.tex conclusion.tex references.tex
TABLES := $(addprefix tables/,$(addsuffix .tex,traits relative latency completion versions vgtimes vgpairs vgcosts work))
FIGURES := $(addprefix figures/figure,$(addsuffix .pdf,1 2 3 4 5 6))
SOURCES := $(TEX) $(TABLES) $(FIGURES)
ARCHIVE := effectstm-arxiv.tar.gz
GENERATE := $(PYTHON) -B -m bench.paper.tables --publication --language en paper/ja/data paper/en/tables

.PHONY: all pdf compile check-pdf arxiv regenerate figures tables check
all: pdf

pdf: compile
	cp $(OUT)/main.pdf main.pdf

check-pdf: compile
	cmp main.pdf $(OUT)/main.pdf

compile: $(SOURCES)
	mkdir -p $(OUT)
	$(PDFLATEX) $(TEXFLAGS) main.tex
	$(PDFLATEX) $(TEXFLAGS) main.tex
	$(PDFLATEX) $(TEXFLAGS) main.tex
	! grep -E 'Overfull|undefined (references|citations)|Rerun to get|multiply defined|Float too large' $(OUT)/main.log

# Keep main.tex at the archive root and omit the compiled article and build files.
arxiv: $(SOURCES)
	tar --owner=0 --group=0 --numeric-owner --mtime=@$(SOURCE_DATE_EPOCH) -czf $(ARCHIVE) $(SOURCES)

regenerate: figures tables
	$(MAKE) pdf

# The plot generator uses experiment IDs. The English sources use figure numbers.
PLOTS := 1:figure1 2:figure2 3:figure3 4:figure6 5:figure7 6:ordering
figures:
	mkdir -p figures
	for plot in $(PLOTS); do \
		cp "../ja/figures/$${plot#*:}.pdf" "figures/figure$${plot%:*}.pdf" || exit 1; \
	done

tables:
	cd ../.. && $(GENERATE)

check:
	cd ../.. && $(GENERATE) --check
	for plot in $(PLOTS); do \
		cmp "../ja/figures/$${plot#*:}.pdf" "figures/figure$${plot%:*}.pdf" || exit 1; \
	done
