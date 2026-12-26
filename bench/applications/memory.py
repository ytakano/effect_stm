"""Optional group RSS sampling. Used only in separate memory runs."""
from pathlib import Path
from threading import Event, Thread
from time import monotonic_ns


class GroupSampler:
    def __init__(self, pid):
        self.pid = pid
        self.stop = Event()
        self.thread = Thread(target=self.sample)
        self.samples = self.max_sum_kib = self.max_processes = self.max_gap_ns = 0
        self.cpus = set()

    def sample(self):
        last = monotonic_ns()
        while not self.stop.is_set():
            # The meter creates its children on the main thread. KaSim is
            # launched by the Python adapter's main thread as well.
            pending = [self.pid]
            rss = count = 0
            while pending:
                pid = pending.pop()
                path = Path("/proc") / str(pid)
                try:
                    pending.extend(map(int, (path/"task"/str(pid)/"children").read_text().split()))
                    if pid == self.pid:
                        continue
                    info = (path/"status").read_text().splitlines()
                    rss += sum(int(s.split()[1]) for s in info if s.startswith("VmRSS:"))
                    self.cpus.add(int((path/"stat").read_text().rsplit(")", 1)[1].split()[36]))
                    count += 1
                except (FileNotFoundError, ProcessLookupError):
                    continue
            now = monotonic_ns()
            self.max_gap_ns = max(self.max_gap_ns, now-last)
            last = now
            if count:
                self.samples += 1
                self.max_sum_kib = max(self.max_sum_kib, rss)
                self.max_processes = max(self.max_processes, count)
            self.stop.wait(0.001)

    def __enter__(self):
        self.thread.start()
        return self

    def __exit__(self, *_):
        self.stop.set()
        self.thread.join()

    def result(self):
        return dict(samples=self.samples, max_sum_kib=self.max_sum_kib or None,
                    max_processes=self.max_processes, max_gap_ns=self.max_gap_ns, cpus=sorted(self.cpus))
