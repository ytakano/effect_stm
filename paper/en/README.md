# EffectSTM: Co-Designing an Effect-Aware Transaction DSL and a Software Transactional Memory Algorithm

*Version Prefetching and Automatic Version Grouping via Static Analysis*

Yuuki Takano · ytakanoster@gmail.com

[English PDF](main.pdf) · [LaTeX source](main.tex) · [Japanese PDF](../ja/main.pdf)

## Build the English paper

Run the following command in this directory or in a standalone copy.

```sh
make pdf
```

The build uses pdfLaTeX, the IEEEtran conference class, and the packages in
[preamble.tex](preamble.tex). A TeX Live installation with these packages
is sufficient. The six vector figures, nine generated tables, and
[references](references.tex) are included. The other five tables are part of
the text. The build needs no benchmark data, Python, BibTeX, or shell escape.
`make check-pdf` rebuilds the paper and compares it byte for byte with
[main.pdf](main.pdf). This comparison requires the same TeX and font versions.

## Prepare the arXiv source archive

Run `make arxiv` in this directory to create `effectstm-arxiv.tar.gz`.
The archive contains `main.tex` at the top level, its TeX inputs, and the
six figure PDFs. It omits the compiled article, build files, and auxiliary
files. The archive is a local build artifact.

To check the submission independently, extract the archive into an empty
directory and run pdfLaTeX there. The same commands work in this directory
without Make.

```sh
pdflatex -no-shell-escape -halt-on-error main.tex
pdflatex -no-shell-escape -halt-on-error main.tex
pdflatex -no-shell-escape -halt-on-error main.tex
```

## Refresh the figures and tables from the repository

These maintenance commands run from the repository root. They use Python 3
and the [publication data](../ja/README.md#再現用資料). The English build
copies the existing plots. Only [redrawing the plots](../ja/README.md#図表の再生成)
requires Matplotlib.

```sh
make -C paper/en check
make -C paper/en regenerate
```

`check` compares all nine generated tables with the selected measurements
and all six figures with the published plots. `regenerate` refreshes these
files and rebuilds the PDF. Use `PYTHON=/path/to/python3` to select a Python
environment. Both targets use the existing measurements.

Figures 1–6 correspond to the source plots `figure1`, `figure2`, `figure3`,
`figure6`, `figure7`, and `ordering` in the [Japanese edition](../ja/figures/).
The English filenames follow the order in which the figures appear in the paper.
