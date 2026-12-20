"""Remove the known persistent HX90 experiment settings after measurements."""

import argparse
import difflib
import fcntl
import os
from pathlib import Path
import re
import shutil
import signal
import stat
import subprocess
import sys
import tempfile

ROOT = Path("/")
GRUB = "etc/default/grub"
FREQ = "etc/default/cpufrequtils"
MENU = "boot/grub/grub.cfg"
OLD_ARGS = "isolcpus=2 nohz_full=2 rcu_nocbs=2 irqaffinity=0-1,3-15"
CHANGES = {
    GRUB: {
        "GRUB_CMDLINE_LINUX_DEFAULT": (f'"quiet splash {OLD_ARGS}"', '"quiet splash"'),
    },
    FREQ: {
        "ENABLE": ('"true"', '"false"'),
        "GOVERNOR": ('"performance"', '"ondemand"'),
        "MAX_SPEED": ("3.2GHz", "0"),
        "MIN_SPEED": ("3.2GHz", "0"),
    },
}


def check_host():
    if os.geteuid() != 0:
        raise PermissionError("apply requires root")
    if (ROOT / "sys/devices/virtual/dmi/id/product_name").read_text().strip() != "HX90":
        raise ValueError("expected HX90")


def defaults(name, text):
    """Recognize complete old or restored assignments without evaluating shell code."""
    changes = CHANGES[name]
    seen = {}
    lines = text.splitlines(keepends=True)
    for i, line in enumerate(lines):
        code = line.partition("#")[0].strip()
        for key, (old, new) in changes.items():
            if not re.search(rf"\b{key}\b", code):
                continue
            if key in seen or code not in (f"{key}={old}", f"{key}={new}"):
                raise ValueError(f"/{name}: unexpected or duplicate {key}")
            seen[key] = code == f"{key}={old}"
            lines[i] = line.replace(code, f"{key}={new}", 1)
    if seen.keys() != changes.keys() or len(set(seen.values())) != 1:
        raise ValueError(f"/{name}: missing or inconsistent settings")
    return "".join(lines)


def read_file(name, privileged):
    path = ROOT / name
    info = path.lstat()
    if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1:
        raise ValueError(f"{path}: expected a regular file without links")
    if privileged and (info.st_uid != os.getuid() or info.st_mode & 0o022):
        raise ValueError(f"{path}: unexpected owner or write permissions")
    return path.read_bytes().decode()


def plan(privileged=False):
    originals = {name: read_file(name, privileged) for name in CHANGES}
    replacements = {name: defaults(name, text) for name, text in originals.items()}
    originals[MENU] = read_file(MENU, privileged)
    expected, language = restored_menu(originals[MENU])
    update = expected != originals[MENU] or originals[GRUB] != replacements[GRUB]
    for name, text in replacements.items():
        print("".join(difflib.unified_diff(
            originals[name].splitlines(True), text.splitlines(True),
            f"/{name}", f"/{name} (restored)", n=0,
        )), end="")
    if update:
        print("Generate and validate a grub-mkconfig candidate, then replace /boot/grub/grub.cfg.")
    elif originals[FREQ] == replacements[FREQ]:
        print("Settings already restored.")
    return originals, replacements, expected, language, update


def restored_menu(menu):
    """Expect the entire menu to survive except for the known Ubuntu kernel arguments."""
    lines = menu.splitlines(keepends=True)
    language = None
    normal = initrd = False
    for i, line in enumerate(lines):
        code, marker, comment = line.partition("#")
        fields = code.split()
        if len(fields) < 2:
            continue
        if fields[0] == "set" and fields[1].startswith("lang="):
            value = fields[1].removeprefix("lang=")
            if (language is not None or len(fields) != 2
                    or not re.fullmatch(r"[a-z]{2,3}(_[A-Z]{2})?", value)):
                raise ValueError("unexpected or duplicate GRUB language")
            language = value
        elif fields[0] == "initrd":
            initrd = True
        elif fields[0] == "linux" and "/vmlinuz" in fields[1]:
            if "recovery" not in fields:
                if "quiet" not in fields or "splash" not in fields:
                    raise ValueError("missing quiet splash in Ubuntu boot entry")
                normal = True
            flags = [arg for arg in fields if arg.partition("=")[0].replace("-", "_") in
                     ("isolcpus", "nohz_full", "rcu_nocbs", "irqaffinity", "nosmt")]
            if flags:
                if flags != OLD_ARGS.split() or " " + OLD_ARGS not in code:
                    raise ValueError("unexpected persistent CPU arguments")
                lines[i] = code.replace(" " + OLD_ARGS, "", 1) + marker + comment
    if not normal or not initrd:
        raise ValueError("missing Ubuntu kernel or initrd commands")
    return "".join(lines), language


def replace(name, text, backup, expected):
    path = ROOT / name
    with tempfile.NamedTemporaryFile(dir=path.parent, delete=False) as file:
        temp = Path(file.name)
        try:
            file.write(text.encode())
            file.flush()
            shutil.copystat(backup / path.name, temp)
            os.fsync(file.fileno())
            for other, data in expected.items():
                if read_file(other, True) != data:
                    raise ValueError(f"/{other} changed concurrently")
            temp.replace(path)
        finally:
            temp.unlink(missing_ok=True)


def run(program, *args, language=None):
    env = {"PATH": "/usr/sbin:/usr/bin:/sbin:/bin", "LC_ALL": "C"}
    if language is not None:
        # Ubuntu's 00_header reads LANG directly to select the GRUB menu language.
        env["LANG"] = language
    subprocess.run([program, *args], check=True, cwd="/", env=env)


def generate(backup, expected, language):
    # grub-mkconfig can truncate its output before finishing the copy.
    with tempfile.TemporaryDirectory(dir=backup) as directory:
        candidate = Path(directory) / "grub.cfg"
        run("/usr/sbin/grub-mkconfig", "-o", candidate, language=language)
        run("/usr/bin/grub-script-check", candidate)
        text = read_file(candidate, True)
        if text != expected:
            raise ValueError("unexpected changes in generated grub.cfg")
        return text


def restore():
    originals, replacements, expected, language, update = plan(privileged=True)
    changes = [name for name in replacements if originals[name] != replacements[name]]
    run("/usr/bin/grub-script-check", ROOT / MENU)
    if not changes and not update:
        return

    backup = Path(tempfile.mkdtemp(prefix="hx90-", dir=ROOT / "var/backups"))
    print(f"Backup: {backup}", flush=True)
    for name, text in originals.items():
        saved = backup / Path(name).name
        shutil.copy2(ROOT / name, saved)
        if saved.read_bytes() != text.encode():
            raise ValueError(f"/{name} changed during backup")

    current = originals.copy()
    if update:
        changes.append(MENU)
    touched = []
    try:
        for name in changes:
            if name == MENU:
                replacements[name] = generate(backup, expected, language)
            replace(name, replacements[name], backup, current)
            current[name] = replacements[name]
            touched.append(name)
        for name, text in current.items():
            if read_file(name, True) != text:
                raise ValueError(f"/{name}: verification failed")
    except Exception as error:
        failures = []
        for name in reversed(touched):
            try:
                replace(name, originals[name], backup, {name: current[name]})
                if read_file(name, True) != originals[name]:
                    raise ValueError("readback failed")
            except (OSError, ValueError) as rollback:
                failures.append(f"/{name}: {rollback}")
        if failures:
            raise RuntimeError(f"{error}. Do not reboot! Restore from {backup}: {failures}") from error
        raise RuntimeError(f"{error}. Previous files restored from {backup}") from error
    print("Verified. Reboot manually to use the restored settings.")


def apply():
    check_host()
    lock = os.open(ROOT / "etc/default", os.O_DIRECTORY)
    # Avoid restoring files while grub-mkconfig or one of its children is still running.
    old = signal.pthread_sigmask(signal.SIG_BLOCK, {signal.SIGINT, signal.SIGTERM, signal.SIGHUP})
    try:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        restore()
    finally:
        os.close(lock)
        signal.pthread_sigmask(signal.SIG_SETMASK, old)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=("plan", "apply"))
    try:
        if parser.parse_args().action == "plan":
            plan()
        else:
            apply()
    except (OSError, ValueError, RuntimeError, subprocess.CalledProcessError) as exc:
        sys.exit(str(exc))
