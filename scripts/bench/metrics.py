"""CPU, memory and process accounting for a server and all its Git children."""

import ctypes
import os
from pathlib import Path
import struct
import subprocess
from threading import Event, Thread
from time import monotonic

from common import WINDOWS

if WINDOWS:
    from ctypes import wintypes

    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    kernel.CreateJobObjectW.restype = wintypes.HANDLE

    class Accounting(ctypes.Structure):
        _fields_ = [("user", ctypes.c_int64), ("system", ctypes.c_int64), ("period_user", ctypes.c_int64),
                    ("period_system", ctypes.c_int64), ("faults", wintypes.DWORD),
                    ("total", wintypes.DWORD), ("active", wintypes.DWORD), ("killed", wintypes.DWORD)]

    class Limits(ctypes.Structure):
        _fields_ = [("process_time", ctypes.c_int64), ("job_time", ctypes.c_int64),
                    ("flags", wintypes.DWORD), ("min_ws", ctypes.c_size_t), ("max_ws", ctypes.c_size_t),
                    ("active", wintypes.DWORD), ("affinity", ctypes.c_size_t),
                    ("priority", wintypes.DWORD), ("scheduling", wintypes.DWORD),
                    ("io", ctypes.c_uint64 * 6), ("process_limit", ctypes.c_size_t),
                    ("job_limit", ctypes.c_size_t), ("peak_process", ctypes.c_size_t),
                    ("peak_job", ctypes.c_size_t)]

    class Memory(ctypes.Structure):
        _fields_ = [("job", ctypes.c_uint64), ("peak", ctypes.c_uint64)]

    class Tree:
        """A job object: exact totals, including children that already exited."""

        def __init__(self):
            self.job = wintypes.HANDLE(kernel.CreateJobObjectW(None, None))
            limits = Limits(flags=0x2000)  # Kill everything when the job closes.
            if not kernel.SetInformationJobObject(self.job, 9, ctypes.byref(limits), ctypes.sizeof(limits)):
                raise ctypes.WinError(ctypes.get_last_error())

        def spawn(self, args, **options):
            process = subprocess.Popen(args, creationflags=4, **options)  # Suspended.
            handle = wintypes.HANDLE(int(process._handle))
            if not kernel.AssignProcessToJobObject(self.job, handle):
                process.kill()
                raise ctypes.WinError(ctypes.get_last_error())
            ctypes.WinDLL("ntdll").NtResumeProcess(handle)
            return process

        def _query(self, kind, value):
            if not kernel.QueryInformationJobObject(self.job, kind, ctypes.byref(value),
                                                    ctypes.sizeof(value), None):
                raise ctypes.WinError(ctypes.get_last_error())
            return value

        def snapshot(self):
            usage = self._query(1, Accounting())
            return dict(cpu=(usage.user + usage.system) / 1e7, active=usage.active, total=usage.total,
                        memory=self._query(28, Memory()).job)

        def close(self):
            kernel.CloseHandle(self.job)

    def machine_busy():
        idle, system, user = (ctypes.c_uint64() for _ in range(3))
        kernel.GetSystemTimes(ctypes.byref(idle), ctypes.byref(system), ctypes.byref(user))
        return (system.value + user.value - idle.value) / 1e7

    def scanning():
        """CPU used by the antivirus and kernel: mostly work our own files cause."""
        buffer = ctypes.create_string_buffer(4 << 20)
        if ctypes.WinDLL("ntdll").NtQuerySystemInformation(5, buffer, len(buffer), None):
            return 0
        offset, total = 0, 0
        while True:
            step, = struct.unpack_from("<I", buffer, offset)
            user, system, length, name, pid = struct.unpack_from("<qqH6xQ8xQ", buffer, offset + 40)
            if pid == 4 or (length and ctypes.wstring_at(name, length // 2) == "MsMpEng.exe"):
                total += user + system
            if not step:
                return total / 1e7
            offset += step

else:
    TICK = os.sysconf("SC_CLK_TCK")

    class Tree:
        """Walks /proc. Exited children count once their parent has waited."""

        def __init__(self):
            self.roots = []

        def spawn(self, args, **options):
            process = subprocess.Popen(args, **options)
            self.roots.append(process.pid)
            return process

        def snapshot(self):
            children, stats = {}, {}
            for entry in os.scandir("/proc"):
                if entry.name.isdigit():
                    try:
                        fields = Path(entry.path, "stat").read_text().rsplit(")", 1)[1].split()
                    except OSError:
                        continue
                    stats[int(entry.name)] = sum(map(int, fields[11:15])) / TICK
                    children.setdefault(int(fields[1]), []).append(int(entry.name))
            pending, cpu, memory, active = list(self.roots), 0, 0, 0
            while pending:
                pid = pending.pop()
                if pid not in stats:
                    continue
                pending += children.get(pid, [])
                active += 1
                cpu += stats[pid]
                try:
                    for line in Path(f"/proc/{pid}/status").read_text().splitlines():
                        if line.startswith(("RssAnon:", "RssShmem:")):
                            memory += int(line.split()[1]) * 1024
                except OSError:
                    pass
            return dict(cpu=cpu, active=active, total=0, memory=memory)

        def close(self):
            pass

    def machine_busy():
        fields = list(map(int, Path("/proc/stat").read_text().split("\n", 1)[0].split()[1:9]))
        return (sum(fields) - fields[3] - fields[4]) / TICK

    def scanning():
        return 0


class Meter:
    """Measures a server tree, and what else the machine was doing."""

    def __init__(self, server: Tree, clients: Tree | None = None):
        self.server, self.clients = server, clients if WINDOWS else None
        self.result = {}

    def _watch(self):
        while not self.stop.wait(0.05):
            now = self.server.snapshot()
            self.memory = max(self.memory, now["memory"])
            self.active = max(self.active, now["active"])
            self.cpu_seen = max(self.cpu_seen, now["cpu"])
            if self.clients:
                self.client_seen = max(self.client_seen, self.clients.snapshot()["cpu"])

    def __enter__(self):
        self.before = self.server.snapshot()
        self.client_before = self.client_seen = self.clients.snapshot()["cpu"] if self.clients else 0
        self.memory, self.active = self.before["memory"], self.before["active"]
        self.cpu_seen = self.before["cpu"]
        self.own, self.scan, self.busy, self.started = os.times(), scanning(), machine_busy(), monotonic()
        self.stop = Event()
        self.thread = Thread(target=self._watch, daemon=True)
        self.thread.start()
        return self

    def __exit__(self, *_):
        wall = monotonic() - self.started
        busy, scan = machine_busy() - self.busy, scanning() - self.scan
        self.stop.set()
        self.thread.join()
        after, own = self.server.snapshot(), os.times()
        clients = max(self.client_seen, self.clients.snapshot()["cpu"]) if self.clients else 0
        cpu = max(self.cpu_seen, after["cpu"]) - self.before["cpu"]
        # On Linux, clients that have exited are in this process's child times.
        known = cpu + clients - self.client_before + sum(own[:4]) - sum(self.own[:4]) + scan
        self.result.update(
            wall=round(wall, 4), server_cpu=round(cpu, 3), server_cores=round(cpu / wall, 2),
            peak_mib=round(self.memory / 1048576, 1), idle_mib=round(after["memory"] / 1048576, 1),
            peak_processes=self.active, started_processes=after["total"] - self.before["total"],
            system_cores=round(scan / wall, 1), other_cores=round(max(0, busy - known) / wall, 1))
