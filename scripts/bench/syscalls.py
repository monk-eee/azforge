"""Count the system calls behind one clone and one push, using strace (Linux only)."""

from collections import defaultdict
import re
import statistics

CALLS = ("read,write,readv,writev,recvfrom,sendto,recvmsg,sendmsg,splice,futex,epoll_wait,epoll_pwait,poll,"
         "ppoll,execve,clone,clone3,fork,vfork")
START = re.compile(r"^(\d+) +(\w+)\((?:\d+<([^>]*)>)?")
RESUMED = re.compile(r"^(\d+) +<\.\.\. (\w+) resumed>")
RESULT = re.compile(r"= (-?\d+)")
PROGRAM = re.compile(r'execve\("[^"]*", \["([^"]*)"((?:, "[^"]*")*)')


def kind(descriptor):
    if not descriptor:
        return ""
    return next((name for name in ("pipe", "TCP", "socket", "eventfd") if name in descriptor), "file")


def parse(path):
    programs, waiting, totals = {}, {}, defaultdict(list)
    for line in open(path, encoding="utf-8", errors="replace"):
        if match := RESUMED.match(line):
            thread, call = match[1], match[2]
            target = waiting.pop(thread, "")
        elif match := START.match(line):
            thread, call, target = match[1], match[2], kind(match[3])
            if call == "execve" and (program := PROGRAM.search(line)):
                words = [program[1].rsplit("/", 1)[-1], *re.findall('"([^"]*)"', program[2])]
                names = [word for word in words if re.fullmatch("(git-)?(http-backend|[a-z]+-pack|pack-objects|"
                                                                "rev-list|unpack-objects)", word)]
                programs[thread] = f"git {names[0].removeprefix('git-')}" if names else words[0]
            if "<unfinished" in line:
                waiting[thread] = target
                continue
        else:
            continue
        value = RESULT.search(line.rsplit(")", 1)[-1])
        if not value:
            continue
        value = int(value[1])
        if call in ("clone", "clone3", "fork", "vfork"):
            if value > 0:
                programs.setdefault(str(value), programs.get(thread, "?"))
        elif call != "execve":
            totals[programs.get(thread, "?"), call, target].append(value)
    return totals


def run(bench, name, target_type, pack_request):
    import datagen
    bench.home, bench.info = datagen.build(bench.args.data or bench.work, name)
    bench.pushed = False
    print(f"\n#### System calls, {name}\n\nOne download of the whole pack and one first push, under strace. Counts and "
          "sizes only: strace makes everything slower, so there are no times.")
    print("\n| Operation | Server | Program | Call | On | Calls | Typical bytes | MiB |\n|" + " --- |" * 8)
    for operation in ("pack", "push-all"):
        for system in bench.systems:
            log = bench.work / f"trace-{operation}-{system}.txt"
            bench.wrap = ["strace", "-f", "-y", "-s", "64", "-e", f"trace={CALLS}", "-e", "signal=none", "-o", str(log)]
            target = target_type(bench, system, bench.home)
            try:
                if operation == "pack":
                    outcome = pack_request(target, bench.info["main"]).drain()
                else:
                    with bench.meter(target) as (clients, _):
                        outcome = bench.client(clients, ["push", "--quiet", "--force", target.other, "refs/heads/main"],
                                               target, bench.home / "client-push.git")
            finally:
                target.close()
            if not outcome["ok"]:
                print(f"| {operation} | {system} | refused | {outcome['error'][:80]} | | | | |")
                continue
            totals = parse(log)
            for (program, call, on), values in sorted(totals.items(), key=lambda item: -len(item[1]))[:14]:
                moved = [value for value in values if value > 0]
                size = call not in ("futex", "epoll_wait", "epoll_pwait", "poll", "ppoll")
                print(f"| {operation} | {system} | {program} | {call} | {on} | {len(values)} | "
                      f"{statistics.median_low(moved) if moved else '-'} | "
                      f"{sum(moved) / 1048576:.1f} |" if size else
                      f"| {operation} | {system} | {program} | {call} | {on} | {len(values)} | - | - |", flush=True)
            log.unlink()
