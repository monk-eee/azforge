"""Turn saved benchmark samples into Markdown tables."""

from collections import Counter
import json
from pathlib import Path
import re
import statistics

NAMES = {"plain": "Plain Git", "old": "Old", "new": "New"}
TESTS = {
    "startup": "Start the server", "clone": "Clone", "cold-clone": "Clone, nothing cached",
    "shallow": "Shallow clone", "fetch": "Fetch recent commits", "push-small": "Push one small commit",
    "push-all": "First push of the whole repository", "pack": "Send the whole pack, no Git client",
    "parallel-clone": "Parallel clones", "parallel-pack": "Parallel packs, no Git client",
    "clone-while-pushing": "Clones during constant pushes", "slow-client": "Clones beside one slow client",
    "clone-https": "Clone over HTTPS",
    "rest-file": "Read a file", "rest-file-varied": "Read 500 different files in turn", "rest-directory": "List a directory",
    "history-first": "Latest commit for a file, first request after starting",
    "history-after-push": "Latest commit for a file, right after a push",
    "history-each": "Latest commit for up to 500 files, each asked for once",
    "rest-commit-varied": "Latest commit for 500 different files in turn",
    "rest-commit-recent": "Latest commit for a recently changed file",
    "rest-commit-old": "Latest commit for a file last changed halfway back",
    "rest-branches": "List branches", "rest-harness-limit": "Empty request (load generator's limit)",
}


def number(value):
    digits = 0 if value >= 100 else 1 if value >= 10 else 2 if value >= 1 else 3
    return f"{value:.{digits}f}"


def spread(values, unit=""):
    values = [value for value in values if value is not None]
    if not values:
        return "-"
    low, middle, high = map(number, (min(values), statistics.median(values), max(values)))
    return f"{middle}{unit}" + ("" if low == high else f" ({low}-{high})")


def reason(error):
    if found := re.search(r"HTTP(?:/1.1)? (\d{3})|error: (\d{3})", error):
        return f"HTTP {found[1] or found[2]}"
    if re.search("Broken pipe|reset|closed|hung up|lost|empty reply", error, re.I):
        return "connection dropped"
    return error[:80]


def failures(rows):
    found = Counter()
    for row in rows:
        for errors in (row.get("error"), row.get("push_errors")):
            items = errors.items() if isinstance(errors, dict) else [(errors, 1)] if errors else []
            for error, count in items:
                found[reason(error)] += count
    return ", ".join(error for error, _ in found.most_common(3)).replace("|", "/")


def result(rows, field, unit):
    """The median and spread, or what stopped the test."""
    if not rows:
        return "-"
    good = [row for row in rows if row["ok"]]
    why = failures(rows)
    if not good:
        if finished := sum(row.get("completed", 0) for row in rows):
            return f"{finished // len(rows)} of {rows[0]['n']} finished; rest refused ({why})"
        return f"refused ({why})"
    text = spread([row[field] for row in good], unit)
    if len(good) < len(rows):
        text += f"; {len(rows) - len(good)} of {len(rows)} failed ({why})"
    elif refused := sum(row.get("refused", 0) for row in rows):
        text += f"; {refused} of {sum(row['requests'] for row in rows)} refused ({why})"
    elif "pushes" in rows[0]:
        pushes = sum(row["pushes"] for row in rows)
        text += f"; {pushes} pushes" if pushes else f"; every push refused ({why})"
    return text


def ratio(rows, base, field):
    known = {row["pair"]: row[field] for row in base if row["ok"]}
    return spread([row[field] / known[row["pair"]] for row in rows if row["ok"] and known.get(row["pair"])], "x")


def table(headings, lines):
    print("\n| " + " | ".join(headings) + " |\n|" + " --- |" * len(headings))
    for line in lines:
        print("| " + " | ".join(line) + " |")


def report(work: Path):
    groups, repositories = {}, {}
    for path in sorted(work.rglob("meta.json")):
        info = json.loads(path.read_text(encoding="utf-8"))
        repositories[info["name"]] = info
    for path in sorted(work.rglob("results.jsonl")):
        for line in path.read_text(encoding="utf-8").splitlines():
            row = json.loads(line)
            tests = groups.setdefault((row["place"], row["dataset"]), {})
            tests.setdefault((row["scenario"], row.get("n")), {}).setdefault(row["system"], []).append(row)
    print("Each cell is the median, with the lowest and highest in brackets. Ratios compare runs made back to "
          "back on the same machine: 1.00x is the same as plain Git, 2.00x takes twice as long. Plain Git is "
          "`git http-backend` for clones and pushes, and for reads one `git` command per request "
          "(`cat-file`, `ls-tree`, `log -1 -- <path>` or `for-each-ref`).")
    for (place, dataset), tests in groups.items():
        info = repositories.get(dataset)
        size = f": {info['mib']:.0f} MiB, {info['objects']:,} objects, {info['branches']:,} branches" if info else ""
        print(f"\n#### {dataset}, {place}{size}")
        seen = {system for systems in tests.values() for system in systems}
        builds = [name for name in ("old", "new") if name in seen]
        names = NAMES | {"old": next((row["name"] for systems in tests.values() for row in systems.get("old", [])), "Old")}
        first = tests.get(("push-all", None), {})
        for name in builds:
            if first.get(name) and not any(row["ok"] for row in first[name]):
                print(f"\n**{names[name]} refused the first push of this repository.** Its other results here were "
                      "only possible because the benchmark copied the repository straight into its storage.")

        def lines(rest, fields, tests=tests, builds=builds):
            for (scenario, n), systems in tests.items():
                if scenario.startswith("rest-") != rest:
                    continue
                yield [TESTS[scenario] + (f", {n} at once" if n else ""), *fields(systems)]

        def times(field, unit, builds=builds):
            return lambda systems: [
                *(result(systems.get(name, []), field, unit) for name in ("plain", *builds)),
                *(ratio(systems.get(name, []), systems.get("plain", []), field) for name in builds)]
        headings = [names[name] for name in ("plain", *builds)] + [f"{names[name]} / plain" for name in builds]
        if any(not scenario.startswith("rest-") for scenario, _ in tests):
            table(["Git over HTTP, seconds", *headings], lines(False, times("seconds", "s")))
            if first.get("checked"):
                shares = ", ".join(f"{names[name]} takes {ratio(first[name], first['checked'], 'seconds')} as long"
                                   for name in builds if any(row["ok"] for row in first.get(name, [])))
                print("\nAzforge checks every object in a push, which plain Git does not do unless told to. With that "
                      f"check on, plain Git's first push takes {result(first['checked'], 'seconds', 's')}"
                      + (f"; {shares}." if shares else "."))
        if any(scenario.startswith("rest-") for scenario, _ in tests):
            table(["API reads, typical ms", *headings], lines(True, times("p50_ms", " ms")))
            batch = [[f"{TESTS[scenario]}, {n} at once", spread([r["p50_ms"] for r in systems["batch"]], " ms"),
                      spread([r["rps"] for r in systems["batch"]])]
                     for (scenario, n), systems in tests.items() if "batch" in systems]
            if batch:
                print("\nReading the same files from a `git cat-file --batch` process that is already running, one per "
                      "client, for comparison with a server that never starts Git:")
                table(["", "Typical", "Reads/s"], batch)
        print("\n<details><summary>Throughput, slowest requests, memory and CPU</summary>")
        if any(scenario.startswith("rest-") for scenario, _ in tests):
            def rates(systems, builds=builds):
                return [*(spread([row["rps"] for row in systems.get(name, [])]) for name in ("plain", *builds)),
                        *(spread([row[field] for row in systems.get(name, []) if row["ok"]])
                          for name in builds for field in ("p95_ms", "p99_ms"))]
            table(["API reads", *(f"{names[name]} req/s" for name in ("plain", *builds)),
                   *(f"{names[name]} {p} ms" for name in builds for p in ("p95", "p99"))], lines(True, rates))
        print("\nPeak memory in MiB for the server and every Git process it started, added together. *Private* is "
              "heap and stacks. *Total* also counts program code and the parts of the repository Git has mapped, "
              "which the system can drop when it needs the memory. Plain Git includes the Python test server "
              "(about 10 MiB private). It has no figures for reads, where most commands finish too quickly to measure.")

        def usage(systems, builds=builds):
            every = [row for rows in systems.values() for row in rows]
            return [*(spread([row.get(field) for row in systems.get(name, []) if row["ok"]])
                      for field in ("private_mib", "total_mib", "server_cores", "peak_processes")
                      for name in ("plain", *builds)),
                    spread([100 * row["other_cores"] / row["cpus"] for row in every if "other_cores" in row], "%")]
        titles = [f"{names[name]} {field}" for field in ("private", "total", "CPU cores", "processes")
                  for name in ("plain", *builds)]
        for rest in (False, True):
            if any(scenario.startswith("rest-") == rest for scenario, _ in tests):
                table(["Test", *titles, "Other load"], lines(rest, usage))
        print("\n</details>")
