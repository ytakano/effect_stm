"""Check the SGR1 recorder without a STAMP checkout."""
from pathlib import Path
import struct
import subprocess
import tempfile
import unittest

from . import capture


class Capture(unittest.TestCase):
    def test_worker_rotation_aliases_and_phases(self):
        # All workers share fields. Worker zero retires first in phase zero.
        source = r"""
#include <assert.h>
#include <stdlib.h>
#include "trace.h"
static _Thread_local long worker;
long thread_getId(void) { return worker; }
static int phase;
static float field;
static float *alias = &field;
static int many[1024];

static void *run(void *arg) {
    worker = (long)arg;
    TM_THREAD_ENTER();
    if (phase == 0) {
#line 386
        TM_BEGIN();
        TM_SHARED_WRITE_F(field, TM_SHARED_READ_F(*alias) + 1);
        TM_END();
        for (long j = 0; j < worker; ++j) {
#line 481
            TM_BEGIN_RO();
            TM_END();
        }
    } else {
#line 1189
        TM_BEGIN();
        assert(TM_SHARED_READ_P(alias) == &field);
        for (int i = 0; i < 1024; ++i)
            TM_SHARED_WRITE(many[i], TM_SHARED_READ(many[i]) + 1);
        assert(TM_SHARED_READ_F(*alias) == 3);
        TM_END();
    }
    TM_THREAD_EXIT();
    return NULL;
}

int main(void) {
    TM_STARTUP(3);
    for (phase = 0; phase < 2; ++phase) {
        pthread_t threads[3];
        for (long i = 2; i >= 0; --i)
            assert(!pthread_create(&threads[i], NULL, run, (void *)i));
        for (int i = 0; i < 3; ++i)
            assert(!pthread_join(threads[i], NULL));
    }
    TM_SHUTDOWN();
    assert(many[1023] == 3);
}
"""
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            (root / "thread.h").write_text("#include <pthread.h>\nlong thread_getId(void);\n")
            subprocess.run(["gcc", "-std=gnu11", "-O3", "-Wall", "-Werror", "-pthread",
                            "-I.", "-I", capture.HERE, capture.HERE / "trace.c",
                            "-Wl,--wrap=free", "-x", "c", "-"],
                           cwd=root, input=source, text=True, check=True, timeout=30)
            subprocess.run(["./a.out"], cwd=root, check=True, timeout=10)
            path = root / "trace.bin"
            stats = capture.inspect(path, "bayes-small", 3)
            self.assertEqual(stats["by_phase"], [[1, 2, 3], [1, 1, 1]])
            self.assertEqual(stats["max_ops"], 2050)
            self.assertEqual(stats["max_reads"], 1026)
            self.assertEqual(stats["max_writes"], 1024)
            self.assertEqual(stats["shared_slots"], 1026)
            self.assertEqual(stats["shared_written_slots"], 1025)
            expected = [3, 2, 1026, 9]
            for worker in range(3):
                expected.extend([0, worker, 386, 2, 0, capture.WRITE])
            for worker in (1, 2, 2):
                expected.extend([0, worker, 481, 0])
            for worker in range(3):
                expected.extend([1, worker, 1189, 2050, 1])
                for i in range(2, 1026):
                    expected.extend([i, i | capture.WRITE])
                expected.append(0)
            self.assertEqual(path.read_bytes(), b"SGR1" + struct.pack(f"<{len(expected)}I", *expected))

    def test_read_log_counts_only_reads_before_a_buffered_write(self):
        # Slot 0 is read from the write log. Slot 1 remains in the read log
        # after its update, and repeated reads of slot 2 need only one entry.
        ops = [capture.WRITE, 0, 0, 1, capture.WRITE | 1, 1, 2, 2]
        words = [1, 1, 3, 2, 0, 0, 207, len(ops), *ops, 0, 0, 215, 1, 0]
        with tempfile.TemporaryDirectory() as folder:
            path = Path(folder) / "trace.bin"
            path.write_bytes(b"SGR1" + struct.pack(f"<{len(words)}I", *words))
            stats = capture.inspect(path, "yada-small", 1)
            self.assertEqual(stats["reads"], 7)
            self.assertEqual(stats["writes"], 2)
            self.assertEqual(stats["max_reads"], 2)
            self.assertEqual(stats["max_writes"], 2)

    def test_reject_incomplete_or_invalid_trace(self):
        with tempfile.TemporaryDirectory() as folder:
            path = Path(folder) / "trace.bin"

            def encode(workers):
                words = [3, 1, 1, len(workers)]
                for worker in workers:
                    words.extend([0, worker, 207, 1, 0])
                return b"SGR1" + struct.pack(f"<{len(words)}I", *words)

            data = encode((0, 1, 2, 0))
            for broken in (data[:-1], data + b"x", data[4:], data[:-4] + struct.pack("<I", 1),
                           encode((0, 1, 2, 0, 2, 1)), encode((0, 1, 0))):
                path.write_bytes(broken)
                with self.assertRaises(ValueError):
                    capture.inspect(path, "yada-small", 3)

    def test_summary_checks(self):
        for case in capture.CASES:
            output = list(capture.BASE["cases"][case]["output"])
            capture.check_summary(case, 1, output)
            output[-2] = output[-2] + "1"
            capture.check_summary(case, 3, output)
            with self.assertRaises(ValueError):
                capture.check_summary(case, 1, output)
            with self.assertRaises(ValueError):
                capture.check_summary(case, 3, output[:-1])
