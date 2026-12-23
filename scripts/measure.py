"""Diagnostics for a disposable hosted soak build only."""
from collections import Counter
import ctypes as c
import os
from pathlib import Path
import statistics


def instrument():
    if os.environ.get("GITHUB_ACTIONS") != "true":
        raise RuntimeError("only instrument disposable hosted builds")
    path = Path("src/main.rs")
    source = path.read_text()
    old = 'Json(json!({"status":"ok"}))'
    assert source.count(old) == 1
    path.write_text(source.replace(old, """
        let stats = GLOBAL.stats();
        log::line("synthetic soak heartbeat");
        Json(json!({"status":"ok","heap":stats.bytes_allocated.saturating_sub(stats.bytes_deallocated)}))
    """) + """
        #[global_allocator]
        static GLOBAL: &stats_alloc::StatsAlloc<std::alloc::System> =
            &stats_alloc::INSTRUMENTED_SYSTEM;
    """)


def handles(pid):
    """Only count types, never names, for our own idle x64 Windows child."""
    if os.name != "nt":
        counts = Counter()
        for fd in Path(f"/proc/{pid}/fd").iterdir():
            try:
                link = os.readlink(fd)
            except FileNotFoundError:
                continue
            counts[link.split(":")[0] if ":" in link and not link.startswith("/") else "file"] += 1
        return counts
    kernel, nt = c.WinDLL("kernel32", use_last_error=True), c.WinDLL("ntdll")
    kernel.OpenProcess.restype = c.c_void_p
    source = c.c_void_p(kernel.OpenProcess(0x440, False, pid))
    if not source:
        raise c.WinError(c.get_last_error())
    counts, types = Counter(), {}
    try:
        # ProcessHandleInformation: two pointer-sized header fields followed by
        # PROCESS_HANDLE_TABLE_ENTRY_INFO records (40 bytes each on x64).
        buf = c.create_string_buffer(1024 * 1024)
        status = nt.NtQueryInformationProcess(source, 51, buf, len(buf), None)
        if status:
            raise RuntimeError(f"ProcessHandleInformation: {status}")
        n = c.c_size_t.from_buffer(buf).value
        if n > (len(buf) - 16) // 40:
            raise RuntimeError("unexpected handle snapshot size")
        for i in range(n):
            start = 16 + 40 * i
            index = c.c_uint32.from_buffer(buf, start + 28).value
            if index not in types:
                # Query the type of one zero-access copy per type index.
                item = c.c_void_p.from_buffer(buf, start)
                duplicate = c.c_void_p()
                if kernel.DuplicateHandle(source, item, c.c_void_p(-1), c.byref(duplicate), 0, False, 0):
                    try:
                        info = c.create_string_buffer(4096)
                        if not nt.NtQueryObject(duplicate, 2, info, len(info), None):
                            length = c.c_ushort.from_buffer(info).value
                            ptr = c.c_void_p.from_buffer(info, 8).value
                            if ptr and c.addressof(info) <= ptr <= c.addressof(info) + len(info) - length:
                                types[index] = c.wstring_at(ptr, length // 2)
                    finally:
                        kernel.CloseHandle(duplicate)
            counts[index] += 1
    finally:
        kernel.CloseHandle(source)
    return {types.get(index, f"type-{index}"): n for index, n in counts.items()}


def verdict(rest, minutes):
    """Compare medians of quiet readings per hour, after pre-filling each history.

    Use the 1 MiB threshold for both the flat band and hourly growth. Require
    an entire read-only hour and a separate first hour for a conclusive call.
    Private minima can support a follow-up, never prove a heap verdict.
    """
    hours = int(minutes // 60)
    bins = [[r for r in rest if min(r["load_s"] // 3600, hours - 1) == h] for h in range(hours)]
    if not bins or any(len(group) < 3 for group in bins):
        return "open", "incomplete quiet hours"
    heap = [statistics.median_low(r["heap"] for r in group) for group in bins]
    lows = [min(r["private_bytes"] for r in group) for group in bins]
    reason = f"hourly median in-use bytes {heap}; private minima {lows}"
    if hours < 2 or rest[-1]["load_s"] < minutes * 60 or not all(r["read_only"] for r in bins[-1]):
        return "open", f"need baseline and full reads-only hour; {reason}"
    if max(heap) - min(heap) <= 2**20:
        return "no leak", f"in-use medians within 1 MiB; {reason}"
    if (all(y - x > 2**20 for x, y in zip(heap, heap[1:]))
            and bins[-1][-1]["heap"] - bins[-1][0]["heap"] > 2**20):
        return "leak", f"over 1 MiB each hour including reads; {reason}"
    return "open", f"neither flat nor sustained hourly growth; {reason}"


def type_trend(rest, kind, minutes, tail):
    hours = int(minutes // 60)
    groups = [[r["types"].get(kind, 0) for r in rest if min(r["load_s"] // 3600, hours - 1) == h]
              for h in range(hours)]
    if hours < 2 or any(not group for group in groups) or tail is None:
        return "open: not enough samples"
    medians = [statistics.median(group) for group in groups]
    sustained = (all(y > x for x, y in zip(medians, medians[1:]))
                 and groups[-1][-1] > groups[-1][0] and tail > groups[0][0])
    return f"{medians}, last hour {groups[-1]}, idle {tail}: " + (
        "sustained growth" if sustained else "no sustained growth")


def disk(path, git, original):
    """Distinct received objects exclude imports; Git's disk sizes include delta compression."""
    reachable = set(git("rev-list", "--objects", "--no-object-names", "--all", cwd=path).splitlines())
    objects = git("cat-file", "--batch-all-objects",
                  "--batch-check=%(objectname) %(objecttype) %(objectsize) %(objectsize:disk)", cwd=path)
    totals = Counter()
    for line in objects.splitlines():
        oid, kind, logical, stored = line.split()
        if oid not in original:
            totals["received"] += int(logical)
            totals["received_disk"] += int(stored)
            if kind == "blob":
                totals["received_blob"] += int(logical)
        totals["reachable" if oid in reachable else "unreachable"] += int(stored)
    for p in path.rglob("*"):
        if p.is_file():
            size = p.stat().st_size
            totals["total"] += size
            if p.suffix == ".pack":
                totals["packs"] += size
            elif len(p.name) == 38 and len(p.parent.name) == 2:
                totals["loose"] += size
    return totals


if __name__ == "__main__":
    instrument()
