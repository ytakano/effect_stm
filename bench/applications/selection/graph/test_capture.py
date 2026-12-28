"""Exercise the sequential tracer with a mock workload, without a STAMP checkout."""
import json
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory
from unittest import TestCase
from unittest.mock import patch

from . import capture


class Capture(TestCase):
    def test_macro_order_aliases_split_and_lifetime(self):
        # Observe deferred free without reading through an invalidated pointer.
        source = r"""
#include <stdlib.h>
#include <assert.h>
#include "trace.h"
static void *watched;
static int released;
void __real_free(void *);
void __wrap_free(void *p) {
    if (p == watched) {
        released++;
        watched = NULL;
    }
    __real_free(p);
}

static int read_field(int *p) { return TM_SHARED_READ(*p); }
int main(void) {
    int a = 7, b = 3, *p = &a;
    float x = 1.0f;
    watched = malloc(64);
    assert(watched);
    TM_STARTUP(1);
#line 100
    TM_BEGIN();
    TM_SHARED_WRITE(b, read_field(p) + 1);
    trace_split();
    float old = TM_SHARED_READ_F(x);
    TM_SHARED_WRITE_F(x, old + TM_SHARED_READ(a));
    trace_split();
    TM_FREE(watched);
    assert(!released);
    TM_END();
    assert(released == 1 && b == 8 && x == 8);
#line 200
    TM_BEGIN_RO();
    assert(TM_SHARED_READ_P(p) == &a && read_field(p) == 7);
    TM_END();
    TM_BEGIN();
    TM_END();
    TM_SHUTDOWN();
}
"""
        with TemporaryDirectory() as folder:
            subprocess.run(["gcc", "-std=gnu11", "-O3", "-Wall", "-Werror",
                            "-I", capture.HERE, capture.HERE/"trace.c",
                            "-Wl,--wrap=free", "-x", "c", "-"],
                           input=source, cwd=folder, text=True, check=True)
            result = subprocess.run(["./a.out"], cwd=folder, check=True, text=True,
                                    capture_output=True)
            self.assertEqual(result.stderr.split(), ["3", "5", "2"])
            rows = [json.loads(line) for line in (Path(folder)/"trace.jsonl").read_text().splitlines()]
        self.assertEqual(rows, [
            dict(site=100, ops=[["R", 0, "read_field"], ["W", 1, "main"], ["R", 2, "main"],
                                ["R", 0, "main"], ["W", 2, "main"]], split=2),
            dict(site=200, ops=[["R", 0, "main"], ["R", 1, "read_field"]], split=None),
            dict(site=203, ops=[], split=None),
        ])

    def test_reject_incomplete_or_different_results(self):
        with self.assertRaises(ValueError):
            capture.checked_output("yada", "Final mesh is valid.\n")
        output = "Learn score = -12.5\nActual score = -13.0\n"
        self.assertEqual(capture.checked_output("bayes", "Learn time = 0.1\n" + output),
                         output.splitlines())
        with patch.object(subprocess, "run", side_effect=[
            subprocess.CompletedProcess([], 0, output),
            subprocess.CompletedProcess([], 0, output.replace("-12.5", "-12.4")),
        ]):
            with self.assertRaisesRegex(ValueError, "mismatch"):
                capture.capture(Path("bayes"), ["-t1"], Path("unused.jsonl"))
