"""Check and prepare a one-boot HX90 benchmark session on Linux."""

import argparse
import json
import os
from pathlib import Path
import re
import shlex
import subprocess
import sys
import time

ROOT = Path("/")
SYSTEM = "sys/devices/system"
CPU = f"{SYSTEM}/cpu"
CPUS = range(0, 16, 2)
WORKERS = ",".join(map(str, CPUS[1:]))
BOOT_ARGS = (
    "nosmt", f"isolcpus=domain,managed_irq,{WORKERS}", f"nohz_full={WORKERS}",
    "irqaffinity=0", "systemd.unit=multi-user.target",
    "systemd.mask=irqbalance.service", "systemd.mask=power-profiles-daemon.service",
)
GOV = "scaling_governor"
EPP = "energy_performance_preference"
LOW = "scaling_min_freq"
HIGH = "scaling_max_freq"
KHZ = 3_200_000
READBACK_RETRIES = 50
TARGET = {GOV: "performance", EPP: "performance", LOW: str(KHZ), HIGH: str(KHZ)}


def kernel_args(cmdline, errors):
    lexer = shlex.shlex(cmdline, posix=True)
    lexer.whitespace_split = True
    lexer.commenters = ""
    args = []
    try:
        for arg in lexer:
            if arg == "--":
                break
            args.append(arg)
    except ValueError:
        errors.append("invalid kernel command line")
    return args


def parameter_name(arg):
    # Kernel parameter names also accept '-' in place of '_'.
    return arg.partition("=")[0].replace("-", "_")


def boot_parameters(cmdline, errors):
    args = kernel_args(cmdline, errors)
    relevant = {parameter_name(arg) for arg in BOOT_ARGS} | {
        "rcu_nocbs", "nohz", "amd_pstate", "clocksource", "preempt",
    }
    for arg in BOOT_ARGS:
        matches = [a for a in args if parameter_name(a) == parameter_name(arg)]
        if parameter_name(arg) == "systemd.mask":
            matches = [a for a in matches if a == arg]
        if matches != [arg]:
            errors.append(f"cmdline: require exactly one {arg}")
    for arg in args:
        if parameter_name(arg) == "rcu_nocbs" or arg == "nohz=off":
            errors.append(f"cmdline: remove {arg}")
    return " ".join(a for a in args if parameter_name(a) in relevant)


def policy_path(cpu):
    return ROOT / CPU / "cpufreq" / f"policy{cpu}"


def read_value(errors, path, expected=None):
    try:
        value = (ROOT / path).read_text().strip()
    except (OSError, UnicodeError) as error:
        errors.append(str(error))
        return ""
    if expected is not None and value != expected:
        errors.append(f"{path}: expected {expected!r}, got {value!r}")
    return value


def check_ubuntu():
    """Check the running HX90 after reboot, independent of the saved GRUB file."""
    errors = []
    args = kernel_args(read_value(errors, "proc/cmdline"), errors)
    overrides = [arg for arg in args if arg in BOOT_ARGS or parameter_name(arg) in {
        "nosmt", "isolcpus", "nohz_full", "rcu_nocbs", "irqaffinity",
    }]
    if overrides:
        errors.append("experiment boot arguments are still active")
    report = dict(
        errors=errors, overrides=overrides,
        product=read_value(errors, "sys/devices/virtual/dmi/id/product_name", "HX90"),
        online=read_value(errors, f"{CPU}/online", "0-15"),
        smt_active=read_value(errors, f"{CPU}/smt/active", "1"),
        isolated=read_value(errors, f"{CPU}/isolated", ""),
        nohz_full=read_value(errors, f"{CPU}/nohz_full"),
        default_smp_affinity=read_value(errors, "proc/irq/default_smp_affinity"),
        policies={}, power_profile=None,
    )
    if report["nohz_full"] not in ("", "(null)"):
        errors.append("nohz_full CPUs are still configured")
    if not re.fullmatch(r"(?:00000000,)*0*ffff", report["default_smp_affinity"], re.I):
        errors.append("default IRQ affinity must allow all 16 CPUs")
    for cpu in range(16):
        policy = {field: read_value(errors, policy_path(cpu) / field) for field in TARGET}
        report["policies"][str(cpu)] = policy
        if not (policy[LOW].isdecimal() and policy[HIGH].isdecimal()
                and 0 < int(policy[LOW]) < int(policy[HIGH])):
            errors.append(f"policy{cpu}: expected dynamic frequency limits")
        if policy[GOV] == policy[EPP] == "performance":
            errors.append(f"policy{cpu}: benchmark governor and EPP are still active")
    # Do not try to activate the power daemon during a dedicated boot.
    if not overrides:
        try:
            profile = subprocess.check_output(
                ["/usr/bin/powerprofilesctl", "get"], text=True, timeout=10
            ).strip()
            report["power_profile"] = profile
            if profile != "balanced":
                errors.append("expected the Ubuntu balanced power profile")
        except (OSError, subprocess.SubprocessError) as error:
            errors.append(str(error))
    report["ok"] = not errors
    return report


def check(*, require_settings=True, clocksource="tsc"):
    errors = []

    def read(path, expected=None):
        return read_value(errors, path, expected)

    cmdline = boot_parameters(read("proc/cmdline"), errors)
    models = re.findall(r"^model name\s*:\s*(.+)$", read("proc/cpuinfo"), re.M)
    if not models or any(not re.match(r"AMD Ryzen 9 5900HX\b", m) for m in models):
        errors.append("expected AMD Ryzen 9 5900HX")
    try:
        affinity = sorted(os.sched_getaffinity(0))
    except OSError as error:
        errors.append(str(error))
        affinity = []
    if affinity != [0]:
        errors.append("caller must be pinned to CPU 0")
    irq = read("proc/irq/default_smp_affinity")
    if not re.fullmatch(r"(?:00000000,)*0*1", irq):
        errors.append("default IRQ affinity must be CPU 0")
    report = dict(
        errors=errors, cmdline=cmdline, affinity=affinity, default_smp_affinity=irq,
        product=read("sys/devices/virtual/dmi/id/product_name", "HX90"),
        model=models[0] if models else "",
        online=read(f"{CPU}/online", f"0,{WORKERS}"),
        isolated=read(f"{CPU}/isolated", WORKERS),
        nohz_full=read(f"{CPU}/nohz_full", WORKERS),
        smt_active=read(f"{CPU}/smt/active", "0"),
        smt_control=read(f"{CPU}/smt/control", "off"),
        numa_online=read(f"{SYSTEM}/node/online", "0"),
        clocksource=read(f"{SYSTEM}/clocksource/clocksource0/current_clocksource", clocksource),
        amd_pstate=read(f"{CPU}/amd_pstate/status", "active"),
        topology={}, policies={},
    )
    for cpu in CPUS:
        base = f"{CPU}/cpu{cpu}/topology"
        report["topology"][str(cpu)] = dict(
            physical_package_id=read(f"{base}/physical_package_id", "0"),
            core_id=read(f"{base}/core_id"),
        )
        path = policy_path(cpu)
        policy = report["policies"][str(cpu)] = dict(
            affected_cpus=read(path / "affected_cpus", str(cpu)),
            scaling_driver=read(path / "scaling_driver", "amd-pstate-epp"),
        )
        for key, target in TARGET.items():
            policy[key] = read(path / key, target if require_settings else None)
        for key, choices in [(GOV, "scaling_available_governors"),
                             (EPP, "energy_performance_available_preferences")]:
            allowed = read(path / choices).split()
            if policy[key] not in allowed or TARGET[key] not in allowed:
                errors.append(f"policy{cpu}: unsupported {key}")
        try:
            low = int(read(path / "cpuinfo_min_freq"))
            high = int(read(path / "cpuinfo_max_freq"))
            if not (low <= KHZ <= high and low <= int(policy[LOW]) <= int(policy[HIGH]) <= high):
                raise ValueError
        except ValueError:
            errors.append(f"policy{cpu}: invalid or unsupported frequency limits")
    cores = {t["core_id"] for t in report["topology"].values()}
    if len(cores) != len(CPUS) or not all(core.isdecimal() for core in cores):
        errors.append("expected eight distinct physical cores")
    report["ok"] = not errors
    return report


def configure(cpu, settings, attempted, rollback_errors=None):
    path = policy_path(cpu)
    restoring = rollback_errors is not None

    def update(key):
        file = path / key
        frequency = key in (LOW, HIGH)
        try:
            # A pending frequency request may still display the previous value.
            if not (restoring and frequency) and file.read_text().strip() == settings[key]:
                return
            if not restoring:
                attempted.append(key)
            file.write_text(settings[key] + "\n")
            # CPUFreq can defer the policy update to a workqueue.
            for attempt in range(1 + (READBACK_RETRIES if frequency else 0)):
                if attempt:
                    time.sleep(0.01)
                if file.read_text().strip() == settings[key]:
                    return
            raise ValueError("readback timed out")
        except (OSError, ValueError) as error:
            if rollback_errors is None:
                raise ValueError(f"{file}: {error}") from error
            rollback_errors.append(f"rollback {file}: {error}")

    update(GOV)
    # Changing the governor can also change EPP.
    update(EPP)
    if restoring:
        # Undo in reverse order without relying on a possibly stale limit.
        for key in reversed(attempted):
            if key in (LOW, HIGH):
                update(key)
    elif int(settings[LOW]) > int((path / HIGH).read_text()):
        # Keep min <= max even when the old and new ranges are disjoint.
        update(HIGH)
        update(LOW)
    else:
        update(LOW)
        update(HIGH)


def apply(*, clocksource="tsc"):
    if os.geteuid() != 0:
        return dict(ok=False, errors=["apply requires root"])
    before = check(require_settings=False, clocksource=clocksource)
    if not before["ok"]:
        return before
    touched = {}
    try:
        for cpu in CPUS:
            touched[cpu] = []
            configure(cpu, TARGET, touched[cpu])
        after = check(clocksource=clocksource)
        if after["ok"]:
            return after
        errors = after["errors"]
    except (OSError, ValueError, KeyboardInterrupt) as error:
        errors = [str(error) or "interrupted"]

    rollback_errors = []
    for cpu, attempted in reversed(touched.items()):
        if attempted:
            configure(cpu, before["policies"][str(cpu)], attempted, rollback_errors)
    restored = check(require_settings=False, clocksource=clocksource)
    errors.extend(rollback_errors)
    if rollback_errors or restored["policies"] != before["policies"] or not restored["ok"]:
        errors.append("rollback could not be verified; reboot normally")
    restored["errors"].extend(errors)
    restored["ok"] = False
    return restored


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    actions = parser.add_subparsers(required=True, dest="action")
    actions.add_parser("boot-args", help="print the dedicated boot parameters")
    verify = actions.add_parser("check", help="check the running system without writing")
    actions.add_parser("check-ubuntu", help="verify the Ubuntu session after restoration and reboot")
    configure_cpu = actions.add_parser("apply", help="temporarily set CPU policies as root")
    for action in (verify, configure_cpu):
        action.add_argument("--expect-clocksource", choices=("tsc", "hpet", "acpi_pm"), default="tsc",
                            help="verify the active clocksource without changing it")
    control = actions.add_parser("control", help="run a command pinned to CPU 0")
    control.add_argument("command", nargs=argparse.REMAINDER)
    args = parser.parse_args(argv)
    if args.action == "boot-args":
        print(*BOOT_ARGS)
        return 0
    if args.action == "control":
        if len(args.command) < 2 or args.command[0] != "--":
            parser.error("expected control -- COMMAND [ARG ...]")
        if os.geteuid() == 0:
            parser.error("control requires a non-root user")
        try:
            os.sched_setaffinity(0, {0})
            if os.sched_getaffinity(0) != {0}:
                parser.error("failed to pin to CPU 0")
            os.execvp(args.command[1], args.command[1:])
        except OSError as error:
            parser.error(str(error))
    if args.action == "check-ubuntu":
        report = check_ubuntu()
    else:
        report = {"apply": apply, "check": check}[args.action](clocksource=args.expect_clocksource)
    print(json.dumps(report, indent=2))
    return 0 if report["ok"] else 1


if __name__ == "__main__":
    sys.exit(main())
