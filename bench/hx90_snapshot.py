"""Record the HX90 environment once, outside the timed interval."""
import json
import platform
from datetime import datetime, timezone
from pathlib import Path

if __package__:
    from . import hx90
else:
    import hx90


def optional(path):
    try:
        return path.read_text().strip()
    except OSError:
        return None


def cgroup_limits(group, errors):
    """Walk towards the cgroup v2 root. A child can inherit tighter limits."""
    if not group.startswith("/") or ".." in Path(group).parts:
        raise ValueError("expected a host cgroup v2 path")
    root = hx90.ROOT / "sys/fs/cgroup"
    current = root / group.lstrip("/")
    if not current.is_dir():
        raise ValueError("cannot locate the benchmark cgroup")
    limits = []
    while True:
        entry = {}
        for name in ("cpuset.cpus.effective", "cpu.max"):
            try:
                entry[name] = (current / name).read_text().strip()
            except FileNotFoundError:
                # Controllers may only be enabled higher up the tree.
                continue
        if entry:
            limits.append(entry)
        if current == root:
            break
        current = current.parent
    if any("cpu.max" in item and not item["cpu.max"].startswith("max ") for item in limits):
        errors.append("CPU time quota in the benchmark cgroup or an ancestor")
    cpus = next((item["cpuset.cpus.effective"] for item in limits
                 if "cpuset.cpus.effective" in item), None)
    if cpus != f"0,{hx90.WORKERS}":
        errors.append(f"expected the control CPU and all seven workers in cpuset, got {cpus}")
    return limits


def snapshot(*, clocksource="tsc"):
    report = hx90.check(clocksource=clocksource)
    errors = report["errors"]
    proc = hx90.ROOT / "proc"
    devices = hx90.ROOT / "sys"
    report.update(
        utc=datetime.now(timezone.utc).isoformat(),
        kernel=platform.release(),
        os=platform.freedesktop_os_release()["PRETTY_NAME"],
        bios=optional(devices / "class/dmi/id/bios_version"),
        microcode=optional(devices / "devices/system/cpu/cpu0/microcode/version"),
        mem_total=next((line for line in (proc / "meminfo").read_text().splitlines()
                        if line.startswith("MemTotal:")), None),
    )
    group = next((line[3:] for line in (proc / "self/cgroup").read_text().splitlines()
                  if line.startswith("0::")), "")
    report["cgroup_limits"] = cgroup_limits(group, errors)
    report["tctl_millidegrees_c"] = next((
        optional(label.with_name(label.name.replace("_label", "_input")))
        for label in (devices / "class/hwmon").glob("hwmon*/temp*_label")
        if optional(label.parent / "name") == "k10temp" and optional(label) == "Tctl"
    ), None)
    report["swap_pages"] = {
        name: int(count) for name, count in map(str.split, (proc / "vmstat").read_text().splitlines())
        if name in ("pswpin", "pswpout")
    }
    if len(report["swap_pages"]) != 2:
        errors.append("missing swap counters")
    expected = {f"CPU{cpu}" for cpu in hx90.CPUS}
    for name in ("interrupts", "softirqs"):
        lines = (proc / name).read_text().splitlines()
        # /proc/softirqs can also include the offline SMT siblings.
        if len(lines) < 2 or not expected.issubset(lines[0].split()):
            errors.append(f"missing counters or CPUs in /proc/{name}")
        report[name] = lines
    # Unused IRQ directories may legitimately report an empty affinity list.
    irqs = [row.partition(":")[0].strip() for row in report["interrupts"][1:]]
    affinity = report["effective_irq_cpus"] = {
        irq: optional(proc / "irq" / irq / "effective_affinity_list")
        for irq in irqs if irq.isdecimal()
    }
    if not any(affinity.values()):
        errors.append("no effective IRQ assignments")
    for irq, cpus in affinity.items():
        if cpus is None:
            errors.append(f"cannot read effective assignment of IRQ {irq}")
    report["ok"] = not errors
    return report


if __name__ == "__main__":
    import argparse

    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--expect-clocksource", choices=("tsc", "hpet", "acpi_pm"), default="tsc")
    args = parser.parse_args()
    try:
        result = snapshot(clocksource=args.expect_clocksource)
    except (OSError, ValueError) as exc:
        result = {"ok": False, "errors": [str(exc)]}
    print(json.dumps(result, indent=2, sort_keys=True))
    raise SystemExit(0 if result["ok"] else 1)
