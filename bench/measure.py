#!/usr/bin/env python3
"""Runs the comparison of docs/STORAGE.md.

measure.py WHAT SET WAY...   prints a table and adds the numbers to results.json
WHAT: make, start, cold, read, write, refresh, crowd, check
Build first: cargo build --release. Run it in a folder on the disk to be
measured, with the program in $STORAGE, and SETS as below in it.
"""
import json, os, shutil, statistics, subprocess, sys, time

PROGRAM = os.environ.get("STORAGE", "target/release/storage")
# Where the lists come from, how many films were begun, and the lists of a
# later day (or how many of a thousand entries change until then).
SETS = {
    "real": ("real", 0, "fetched/now"),
    "playlist": ("iptv-org.m3u", 300, "10"),
    "large": ("made:160000", 0, "10"),
    "years": ("made:160000", 10000, "10"),
}
# The fast cores of the machine this was measured on.
CORES = os.environ.get("CORES", "0-7")


def run(*args):
    done = subprocess.run(["taskset", "-c", CORES, PROGRAM, *map(str, args)], capture_output=True, text=True)
    if done.returncode:
        sys.exit(f"{args}: {done.stderr[-900:]}")
    return json.loads(done.stdout)


def evict(folder):
    """Has the system forget what it keeps of the files in memory. Only one way
    has SQLite outside of the program."""
    for path in [PROGRAM, os.path.realpath("/usr/lib/libsqlite3.so.0"), *(os.path.join(folder, f) for f in os.listdir(folder))]:
        if os.path.isfile(path):
            file = os.open(path, os.O_RDONLY)
            os.fsync(file)
            os.posix_fadvise(file, 0, 0, os.POSIX_FADV_DONTNEED)
            os.close(file)


def middle(rows):
    """The median of each number, and the 95th of a hundred."""
    out = {}
    for key, value in rows[0].items():
        all_ = [r[key] for r in rows]
        if isinstance(value, dict):
            out[key] = middle(all_)
        else:
            all_.sort()
            out[key] = round(statistics.median(all_), 3)
            if key.endswith("_ms"):
                out[key + " p95"] = round(all_[int((len(all_) - 1) * 0.95)], 3)
    return out


def folder(name, way):
    # These only differ in when they write.
    return f"run/{name}-{way.removesuffix('-normal').removesuffix('-full')}"


def fresh(name, way):
    """A copy that a test may change."""
    to = f"run/copy-{os.getpid()}"
    shutil.rmtree(to, ignore_errors=True)
    shutil.copytree(folder(name, way), to)
    return to


def starts(name, ways, times, cold):
    rows = {way: [] for way in ways}
    for i in range(times):
        for way in ways[i % len(ways):] + ways[:i % len(ways)]:
            if cold:
                evict(folder(name, way))
            else:
                subprocess.run(["cat", PROGRAM] + [os.path.join(folder(name, way), f) for f in os.listdir(folder(name, way))
                    if os.path.isfile(os.path.join(folder(name, way), f))], stdout=subprocess.DEVNULL)
            rows[way].append(run("start", way, folder(name, way), time.clock_gettime_ns(time.CLOCK_MONOTONIC)))
    return {way: middle(r) for way, r in rows.items()}


def each(name, ways, times, measure):
    rows = {way: [] for way in ways}
    for i in range(times):
        for way in ways[i % len(ways):] + ways[:i % len(ways)]:
            rows[way].append(measure(way))
    return {way: middle(r) for way, r in rows.items()}


def table(results):
    def flat(value, before=""):
        for key, v in value.items():
            if isinstance(v, dict):
                yield from flat(v, f"{before}{key}, ")
            else:
                yield before + key, round(v) if isinstance(v, float) and v >= 1000 else v
    rows = {way: dict(flat(r)) for way, r in results.items()}
    keys = list(dict.fromkeys(k for r in rows.values() for k in r))
    print(f"{'':44}" + "".join(f"{way:>17}" for way in rows))
    for key in keys:
        print(f"{key:44}" + "".join(f"{r.get(key, '-'):>17}" for r in rows.values()))


def main():
    what, name, *ways = sys.argv[1:]
    lists, years, later = SETS[name]
    times = int(os.environ.get("TIMES", 0))
    if what == "make":
        def make(way):
            shutil.rmtree(folder(name, way), ignore_errors=True)
            return run("make", way, folder(name, way), lists, years)
        results = each(name, ways, times or 5, make)
    elif what in ("start", "cold"):
        results = starts(name, ways, times or 40, what == "cold")
    elif what == "read":
        results = each(name, ways, times or 5, lambda way: run("read", way, folder(name, way)))
    elif what == "check":
        results = each(name, ways, times or 5, lambda way: run("check", way, fresh(name, way)))
    elif what == "write":
        results = each(name, ways, times or 3, lambda way: run("write", way, fresh(name, way), 100))
    elif what == "refresh":
        results = {}
        for change in ("same", "one", later):
            def refresh(way):
                to = fresh(name, way)
                # The list as it is: what it costs to find out.
                return run("refresh", way, to, lists, {"same": lists, "one": "0"}.get(change, change))
            results |= {f"{way} {change[-6:]}": r for way, r in each(name, ways, times or 5, refresh).items()}
    elif what == "crowd":
        results = each(name, ways, times or 3, lambda way: run("crowd", way, fresh(name, way), lists, later))
    shutil.rmtree(f"run/copy-{os.getpid()}", ignore_errors=True)
    table(results)
    known = json.load(open("results.json")) if os.path.exists("results.json") else {}
    known.setdefault(what, {}).setdefault(name, {}).update(results)
    with open("results.json.new", "w") as file:
        json.dump(known, file, indent=1)
    os.replace("results.json.new", "results.json")


main()
