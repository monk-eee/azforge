"""Helpers shared by the benchmark scripts."""

import os
from pathlib import Path
import shutil
import stat
import subprocess
import sys

WINDOWS = sys.platform == "win32"


def client_env(token=None, settings=None, **extra):
    """An environment where Git ignores the user's own configuration."""
    env = {key: os.environ[key] for key in
           ("PATH", "SYSTEMROOT", "WINDIR", "COMSPEC", "PATHEXT", "TEMP", "TMP", "HOME", "USERPROFILE")
           if key in os.environ}
    settings = {**(settings or {}), "gc.auto": "0", "maintenance.auto": "false", "safe.directory": "*",
                "user.name": "Fixture", "user.email": "fixture@example.invalid"}
    if token:
        settings["http.extraHeader"] = f"Authorization: Bearer {token}"
    env.update(GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull, GIT_TERMINAL_PROMPT="0",
               GIT_CONFIG_COUNT=str(len(settings)), LC_ALL="C")
    for index, (key, value) in enumerate(settings.items()):
        env[f"GIT_CONFIG_KEY_{index}"] = key
        env[f"GIT_CONFIG_VALUE_{index}"] = value
    env.update(extra)
    return env


def git(args, cwd=None, data=None):
    result = subprocess.run(["git", *args], cwd=cwd, env=client_env(), input=data, capture_output=True)
    if result.returncode:
        raise RuntimeError(f"git {args[0]} failed: {result.stderr.decode(errors='replace')[-400:]}")
    return result.stdout.decode(errors="replace").strip()


def remove(path: Path):
    """Delete a tree, including the read-only files Git leaves behind."""
    def retry(function, name, _error):
        os.chmod(name, stat.S_IWRITE)
        function(name)
    if path.exists():
        shutil.rmtree(path, onexc=retry)


def link_tree(source: Path, target: Path):
    """Copy a repository, sharing the immutable object files."""
    def copy(src, dst):
        if f"{os.sep}objects{os.sep}" in src:
            os.link(src, dst)
        else:
            shutil.copyfile(src, dst)
    shutil.copytree(source, target, copy_function=copy)


def drop_cache(path: Path):
    """Ask the OS to forget cached contents, so the next read hits the disk."""
    for file in path.rglob("*"):
        if not file.is_file():
            continue
        if WINDOWS:
            import ctypes
            from ctypes import wintypes
            kernel = ctypes.WinDLL("kernel32")
            kernel.CreateFileW.restype = wintypes.HANDLE
            # Opening a file unbuffered makes Windows purge its cached pages.
            handle = kernel.CreateFileW(str(file), 0x80000000, 7, None, 3, 0x20000000, None)
            if handle not in (None, wintypes.HANDLE(-1).value):
                kernel.CloseHandle(wintypes.HANDLE(handle))
        else:
            descriptor = os.open(file, os.O_RDONLY)
            os.posix_fadvise(descriptor, 0, 0, os.POSIX_FADV_DONTNEED)
            os.close(descriptor)
