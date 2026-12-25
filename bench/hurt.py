#!/usr/bin/env python3
"""Does to the ways of storing what a machine can do to them.

hurt.py WHAT TIMES WAY...    WHAT: kill, power, damage, full, takeover
Build first: cargo build --release, and
gcc -O2 -shared -fPIC -o record.so record.c. $STORAGE is the program, $RECORD
the library, $OLD a database of brenTV 1.0 for takeover, with its log if it has
one. Works in ./hurt.
"""
import collections, concurrent.futures, hashlib, json, os, random, re, shutil, signal, struct, subprocess, sys, time

PROGRAM = os.path.abspath(os.environ.get("STORAGE", "target/release/storage"))
RECORD = os.path.abspath(os.environ.get("RECORD", "record.so"))
LISTS, YEARS = os.environ.get("LISTS", "made:20000"), 200
CHANGE = "50"  # of a thousand entries
FILMS = 40
BLOCK = 4096
ENDS = [end for end in ("", "-wal", "-shm", "-journal") if os.path.exists(os.environ.get("OLD", "") + end)]


def run(*args, **more):
    return subprocess.run([PROGRAM, *map(str, args)], capture_output=True, text=True, timeout=60, **more)


def examine(way, folder):
    done = run("examine", way, folder)
    if done.returncode == 0:
        return json.loads(done.stdout)
    why = [l for l in done.stderr.splitlines() if l and "panicked" not in l and "RUST_BACKTRACE" not in l]
    return {"end": done.returncode, "why": (why or ["?"])[0][:160]}


def copy(way, name):
    to = os.path.abspath(f"hurt/{way}-{name}")
    shutil.rmtree(to, ignore_errors=True)
    shutil.copytree(f"hurt/{way}", to)
    return to


def prepare(way):
    """A library, what is in it, and what is in it after the import."""
    folder = f"hurt/{way}"
    shutil.rmtree(folder, ignore_errors=True)
    made = run("make", way, folder, LISTS, YEARS)
    assert not made.returncode, made.stderr
    old = examine(way, folder)
    new = copy(way, "new")
    assert not run("refresh", way, new, LISTS, CHANGE).returncode
    lists = [old["lists"], examine(way, new)["lists"]]
    shutil.rmtree(new)
    assert all(a != b for a, b in zip(*lists)), lists
    return {"start": old, "lists": lists}


def after(known, m):
    """The positions once change m is written."""
    at = list(known["start"]["positions"])
    for i in range(max(1, m - FILMS + 1), m + 1):
        at[i % FILMS] = i
    return at


def judge(known, said, found):
    """What came of it, given the last change that was reported as written."""
    if "end" in found:
        return {"does not open": found["why"]}
    out = {}
    old = [a == b for a, b in zip(found["lists"], known["lists"][0])]
    new = [a == b for a, b in zip(found["lists"], known["lists"][1])]
    if not all(a or b for a, b in zip(old, new)):
        out["a list is neither old nor new"] = found["lists"]
    elif not all(old) and not all(new):
        out["lists of both imports"] = 1
    m = max([p for p, q in zip(found["positions"], known["start"]["positions"]) if p != q], default=0)
    if found["positions"] != after(known, m):
        out["positions of different moments"] = m
    if found["marks"] != known["start"]["marks"]:
        out["other marks differ"] = 1
    if m < said:
        out["reported changes lost"] = said - m
    if found["faults"]:
        out["faults"] = found["faults"]
    return out


def kill(way, known, number):
    folder = copy(way, number)
    process = subprocess.Popen([PROGRAM, "hammer", way, folder, LISTS, CHANGE], stdout=subprocess.PIPE)
    # It begins to write after it made its lists.
    first = process.stdout.readline()
    time.sleep(random.random() ** 2 * 0.6)
    process.kill()
    said = (first + process.stdout.read()).split(b"\n")[:-1]
    process.wait()
    result = judge(known, int(said[-1]) if said else 0, examine(way, folder))
    shutil.rmtree(folder)
    return result


# --- A power failure ---

OPEN, WRITE, SYNC, TRUNCATE, RENAME, UNLINK, SAY, NEW = range(1, 9)


class File:
    def __init__(self, data):
        self.data, self.waiting = bytearray(data), []

    def sync(self):
        for change in self.waiting:
            self.do(self.data, *change)
        self.waiting = []

    @staticmethod
    def do(data, at, new):
        if new is None:
            del data[at:]
            data.extend(bytes(max(0, at - len(data))))
        else:
            data.extend(bytes(max(0, at + len(new) - len(data))))
            data[at:at + len(new)] = new

    def left(self, how):
        """What is on the disk: of each block as it was at some moment since
        the last sync."""
        if how == "nothing" or not self.waiting:
            return bytes(self.data)
        if how == "all":
            self.sync()
            return bytes(self.data)
        states = [bytearray(self.data)]
        for change in self.waiting:
            states.append(bytearray(states[-1]))
            self.do(states[-1], *change)
            if len(states) > 40:
                del states[random.randrange(1, 39)]
        size = len(random.choice(states))
        block = 512 if how == "torn" else BLOCK
        out = bytearray()
        for at in range(0, size, block):
            end = min(at + block, size)
            piece = random.choice(states)[at:end]
            out += piece + bytes(end - at - len(piece))
        return bytes(out)


def records(log):
    data, at = open(log, "rb").read(), 0
    while at + 32 <= len(data):
        kind, fd, place, length = struct.unpack_from("4q", data, at)
        at += 32
        if at + length > len(data):
            return
        yield kind, fd, place, data[at:at + length]
        at += length


def replay(folder, all_, to):
    """Writes to `to` what could be left of the folder after these changes."""
    how = random.choice(["nothing", "all", "some", "some", "torn"])
    loose = random.random() < 0.5
    files, fds, said = {}, {}, 0
    for root, _, names in os.walk(folder):
        for name in names:
            path = os.path.join(root, name)
            files[path] = File(open(path, "rb").read())
    there = dict(files)  # as the disk has it
    waiting = []  # changes of names

    def settle(which):
        nonlocal waiting
        later = []
        for change in waiting:
            if which(change):
                old, new, file = change
                if old:
                    there.pop(old, None)
                if new:
                    there[new] = file
            else:
                later.append(change)
        waiting = later

    # A file written under another name first.
    final = {}
    for kind, _, _, data in all_:
        if kind == RENAME:
            old, new = data.decode().split("\0")
            final[old] = new

    def chain(path):
        return final.get(path, path)

    for kind, fd, place, data in all_:
        if kind == SAY:
            said = int(data) if data.strip().isdigit() else 0
        elif kind in (OPEN, NEW):
            path = data.decode()
            if path not in files:
                files[path] = File(b"")
                waiting.append((None, path, files[path]))
            fds[fd] = files[path]
        elif kind == WRITE:
            fds[fd].waiting.append((place, data))
        elif kind == TRUNCATE:
            fds[fd].waiting.append((place, None))
        elif kind == SYNC and fd == -1:
            settle(lambda _: True)
        elif kind == SYNC:
            fds[fd].sync()
            # The name of a new file goes with it, and in most file systems
            # all that changed before.
            own = [c for c in waiting if c[2] is fds[fd]]
            if own:
                chains = {chain(c[1] or c[0]) for c in own}
                settle(lambda c: chain(c[1] or c[0]) in chains)
            if not loose:
                settle(lambda _: True)
        elif kind == RENAME:
            old, new = (p.decode() for p in data.split(b"\0"))
            files[new] = files.pop(old)
            waiting.append((old, new, files[new]))
        elif kind == UNLINK:
            path = data.decode()
            waiting.append((path, None, files.pop(path, None)))
    # Of the names some reach the disk, in their order.
    if loose:
        left = collections.defaultdict(lambda: random.random())
        count = collections.Counter(chain(c[1] or c[0]) for c in waiting)
        seen = collections.Counter()

        def which(change):
            name = chain(change[1] or change[0])
            seen[name] += 1
            return seen[name] <= round(left[name] * count[name])
        settle(which)
    else:
        keep = iter([True] * random.randint(0, len(waiting)))
        settle(lambda _: next(keep, False))
    for path, file in there.items():
        new = os.path.join(to, os.path.relpath(path, folder))
        os.makedirs(os.path.dirname(new), exist_ok=True)
        with open(new, "wb") as out:
            # What was in shared memory may be anything.
            out.write(random.randbytes(32768) if path.endswith("-shm") and "db_rust" not in path else file.left(how))
    return said


def recorded(seconds, folder, before, *args):
    """What the program does to the folder, as if it had done it in `before`."""
    log = folder + ".log"
    process = subprocess.Popen([PROGRAM, *args], stdout=subprocess.PIPE,
        env={**os.environ, "LD_PRELOAD": RECORD, "RECORD_DIR": folder, "RECORD_LOG": log})
    if seconds:
        process.stdout.readline()
        time.sleep(seconds)
        process.kill()
    process.stdout.read()
    process.wait()
    all_ = [(k, fd, at, data.replace(folder.encode(), before.encode()) if k in (OPEN, NEW, RENAME, UNLINK) else data)
        for k, fd, at, data in records(log)]
    os.remove(log)
    shutil.rmtree(folder)
    return all_


def power(way, known, number, cuts=20):
    folder, before = copy(way, number), copy(way, f"{number}-before")
    all_ = recorded(0.25, folder, before, "hammer", way, folder, LISTS, CHANGE)
    results = []
    for cut in range(cuts):
        to = os.path.abspath(f"hurt/{way}-{number}-{cut}")
        os.makedirs(to)
        said = replay(before, all_[:random.randint(1, len(all_))], to)
        results.append(judge(known, said, examine(way, to)))
        if os.environ.get("KEEP") and "does not open" in results[-1]:
            continue
        shutil.rmtree(to)
    shutil.rmtree(before)
    return results


# --- A disk that fails ---

def damage(way, known, number):
    folder = copy(way, number)
    names = sorted(n for n in os.listdir(folder) if not n.endswith(("-shm", ".backup", "terms.json", "films.json")))
    names = [n for n in names if os.path.getsize(os.path.join(folder, n))]
    name = names[number % len(names)]
    path, how = os.path.join(folder, name), ["a bit", "zeros", "garbage", "cut off"][number // len(names) % 4]
    data = bytearray(open(path, "rb").read())
    at = random.randrange(len(data))
    if how == "a bit":
        data[at] ^= 1 << random.randrange(8)
    elif how == "cut off":
        del data[at:]
    else:
        at -= at % BLOCK
        size = min(BLOCK, len(data) - at)
        data[at:at + size] = bytes(size) if how == "zeros" else random.randbytes(size)
    open(path, "wb").write(data)
    found, start = examine(way, folder), known["start"]
    if "end" in found:
        result = "the program crashes" if found["end"] < 0 else "noticed, does not open"
        if found["end"] > 0 and not re.search("malformed|not a database|cannot be read|disk I/O|EOF|expected|invalid|column|corrupt|Damage", found["why"]):
            result = "stops: " + found["why"]
    elif found["faults"]:
        restored = any("as it was" in f for f in found["faults"])
        result = "noticed, comes back" if restored or name[0] == "1" else "noticed"
    else:
        same = all(found[k] == start[k] for k in ("lists", "favorites", "positions", "marks"))
        result = "no harm" if same else "WRONG, NOT NOTICED"
    shutil.rmtree(folder)
    return {f"{re.sub('^1-.*', 'a list', name)}, {how}": result}


# --- A full disk ---

def full(way, known, number):
    """In a small file system in memory of its own."""
    script = f"""
    mount -t tmpfs -o size={random.randint(300, 9000)}k,nr_inodes=1000 none "$1" 2>/dev/null
    cp -r "$2"/. "$1" 2>/dev/null || exit 9
    timeout -s KILL 1 "$3" hammer {way} "$1" {LISTS} {CHANGE} > "$4" 2>/dev/null
    cp -r "$1"/. "$5"
    """
    mount, out, said = (os.path.abspath(f"hurt/{way}-{number}{end}") for end in ("-disk", "-out", "-said"))
    for path in (mount, out):
        os.makedirs(path, exist_ok=True)
    done = subprocess.run(["unshare", "-Urm", "sh", "-c", script, "sh", mount, os.path.abspath(f"hurt/{way}"), PROGRAM, said, out])
    result = {"too small for the library": 1}
    if done.returncode != 9:
        lines = open(said, "rb").read().split(b"\n")[:-1]
        result = judge(known, int(lines[-1]) if lines else 0, examine(way, out))
    for path in (mount, out):
        shutil.rmtree(path)
    if os.path.exists(said):
        os.remove(said)
    return result


# --- Coming from brenTV 1.0 ---

def takeover(way, known, number):
    folder = os.path.abspath(f"hurt/takeover-{number}")
    shutil.rmtree(folder, ignore_errors=True)
    os.makedirs(folder)
    old = os.path.join(folder, "db_rust.sqlite")
    for end in ENDS:
        shutil.copy(os.environ["OLD"] + end, old + end)
    killed = 0
    if number % 2 and known:
        # The power fails once, and the database is not to have changed.
        first = folder + "-first"
        shutil.copytree(folder, first)
        all_ = recorded(0, first, folder, "takeover", first)
        after = folder + "-after"
        os.makedirs(after)
        replay(folder, all_[:random.randint(1, len(all_))], after)
        shutil.rmtree(folder)
        os.rename(after, folder)
    for _ in range(random.randint(1, 4) if number and not number % 2 else 0):
        process = subprocess.Popen([PROGRAM, "takeover", folder], stdout=subprocess.DEVNULL)
        time.sleep(random.random() * known)
        killed += process.poll() is None
        process.kill()
        process.wait()
    done = json.loads(run("takeover", folder).stdout)
    # The database and its log are as they were, and nothing is beside them.
    done["old"] = {n[len("db_rust.sqlite"):]: hashlib.sha256(open(os.path.join(folder, n), "rb").read()).hexdigest()
        for n in sorted(os.listdir(folder)) if n.startswith("db_rust")}
    shutil.rmtree(folder)
    return done, killed


def main():
    what, times, *ways = sys.argv[1:]
    times = int(times)
    shutil.rmtree("hurt", ignore_errors=True)
    os.makedirs("hurt")
    with concurrent.futures.ThreadPoolExecutor(int(os.environ.get("AT_ONCE", 6))) as pool:
        if what == "takeover":
            begun = time.time()
            right, _ = takeover("", 0, 0)
            took = time.time() - begun
            all_ = list(pool.map(lambda n: takeover("", took * 2, n), range(1, times + 1)))
            print(f"{times} takeovers, killed {sum(k for _, k in all_)} times, without power {(times + 1) // 2} times:",
                sum(done == right for done, _ in all_), "equal to one that was not;", right["marks"].split()[0], "marks")
            assert right["old"] == {end: hashlib.sha256(open(os.environ["OLD"] + end, "rb").read()).hexdigest() for end in ENDS}
            for done, _ in all_:
                if done != right:
                    print(json.dumps({k: v for k, v in done.items() if v != right.get(k)})[:300])
            return
        for way in ways:
            known, test = prepare(way), globals()[what]
            if way in ("hybrid", "json"):
                # The copy of the day.
                examine(way, f"hurt/{way}")
            results = pool.map(lambda n: test(way, known, n), range(times))
            count, worst, total = collections.Counter(), {}, 0
            for result in results:
                for one in result if isinstance(result, list) else [result]:
                    total += 1
                    for key, value in one.items() or [("as it should be", 1)]:
                        name = f"{key}: {value}" if what == "damage" else key
                        count[name] += 1
                        if isinstance(value, int) and value > 1:
                            worst[name] = max(worst.get(name, 0), value)
                        elif not isinstance(value, int):
                            worst.setdefault(name, value)
            print(f"{way}, {what}, {total} times")
            for name, n in sorted(count.items()):
                print(f"  {n:5} {name}", "" if what == "damage" or name not in worst else f"(up to {worst[name]})")
            shutil.rmtree(f"hurt/{way}")


main()
