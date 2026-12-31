#!/usr/bin/env python3
"""Lane 336, check C2: the oracle. Replays the operation list of model/main.cm with Python's sqlite3 module (the module uses the
same libsqlite3 the shim links) and prints the same lines. Standard library only.

    python3 oracle.py model [operations]      the seeded list (LCG seed 336), default 5000 operations
    python3 oracle.py names                   the column names of a fixed list of queries (cursor.description)
    python3 oracle.py version                 the library version
"""
import sqlite3
import sys


def lcg(seed):
    return (seed * 1103515245 + 12345) % 2147483648


def draw(seed, n):
    return (seed // 65536) % n


PIECES = ["a", "b", " ", "é", "'", "€", "😀", "z"]


def bind_value(seed):
    """Returns (value, new state); the same draws as bind_value in main.cm."""
    s = lcg(seed)
    kind = draw(s, 5)
    if kind == 0:
        s = lcg(s)
        return (s - 1073741824) * 1000003, s
    if kind == 1:
        s = lcg(s)
        return (draw(s, 2000001) - 1000000) / 64.0, s
    if kind == 2:
        s = lcg(s)
        n = draw(s, 13)
        t = ""
        for _ in range(n):
            s = lcg(s)
            t += PIECES[draw(s, 8)]
        return t, s
    if kind == 3:
        s = lcg(s)
        n = draw(s, 9)
        b = bytearray()
        for _ in range(n):
            s = lcg(s)
            b.append(draw(s, 256))
        return bytes(b), s
    return None, s


def cell(v):
    if v is None:
        return "n"
    if isinstance(v, bool):
        raise ValueError("bool")
    if isinstance(v, int):
        return "i:%d" % v
    if isinstance(v, float):
        return "f:%d" % int(round(v * 64.0))
    if isinstance(v, str):
        return "t:" + v
    return "b:" + bytes(v).hex()


def rows(cur, out):
    n = 0
    for r in cur.fetchall():
        out.append("row " + " ".join(cell(v) for v in r))
        n += 1
    return n


def model(ops):
    out = []
    db = sqlite3.connect(":memory:", isolation_level=None)
    db.execute("CREATE TABLE t1 (id INTEGER PRIMARY KEY, x, y)")
    db.execute("CREATE TABLE t2 (k, v)")
    seed = 336
    maxid = 0
    total = 0
    for op in range(ops):
        seed = lcg(seed)
        pick = draw(seed, 100)
        if pick < 40:
            x, seed = bind_value(seed)
            y, seed = bind_value(seed)
            cur = db.execute("INSERT INTO t1 (x, y) VALUES (?1, ?2)", (x, y))
            rid = cur.lastrowid
            maxid = max(maxid, rid)
            out.append("op %d insert1 rowid %d changes %d" % (op, rid, cur.rowcount))
        elif pick < 50:
            k, seed = bind_value(seed)
            v, seed = bind_value(seed)
            cur = db.execute("INSERT INTO t2 (k, v) VALUES (?1, ?2)", (k, v))
            out.append("op %d insert2 rowid %d changes %d" % (op, cur.lastrowid, cur.rowcount))
        elif pick < 65:
            x, seed = bind_value(seed)
            y, seed = bind_value(seed)
            seed = lcg(seed)
            cur = db.execute("UPDATE t1 SET x = ?1, y = ?2 WHERE id = ?3", (x, y, 1 + draw(seed, maxid + 1)))
            out.append("op %d update changes %d" % (op, cur.rowcount))
        elif pick < 75:
            seed = lcg(seed)
            cur = db.execute("DELETE FROM t1 WHERE id = ?1", (1 + draw(seed, maxid + 1),))
            out.append("op %d delete changes %d" % (op, cur.rowcount))
        elif pick < 90:
            seed = lcg(seed)
            cur = db.execute("SELECT id, x, y FROM t1 WHERE id = ?1", (1 + draw(seed, maxid + 1),))
            out.append("op %d select1" % op)
            total += rows(cur, out)
        elif pick < 95:
            seed = lcg(seed)
            cur = db.execute("SELECT id, x, y FROM t1 WHERE id >= ?1 ORDER BY id LIMIT 5", (1 + draw(seed, maxid + 1),))
            out.append("op %d select2" % op)
            total += rows(cur, out)
        else:
            cur = db.execute("SELECT k, v FROM t2 ORDER BY rowid LIMIT 3")
            out.append("op %d select3" % op)
            total += rows(cur, out)
        if op % 500 == 499:
            out.append("dump t1 after op %d" % op)
            total += rows(db.execute("SELECT id, x, y FROM t1 ORDER BY id"), out)
            out.append("dump t2 after op %d" % op)
            total += rows(db.execute("SELECT k, v FROM t2 ORDER BY rowid"), out)
    out.append("operations %d rows %d" % (ops, total))
    out.append("live 0")
    db.close()
    return out


NAME_QUERIES = [
    "SELECT id, x, y FROM t",
    "SELECT id AS ident, x AS \"two words\", y + 1 FROM t",
    "SELECT count(*), max(id) AS top FROM t",
    "SELECT * FROM t",
    "SELECT 1, 'a' AS b, NULL",
    "SELECT 1 AS \"\", 2 AS \"\"",
]


def names():
    out = []
    db = sqlite3.connect(":memory:", isolation_level=None)
    db.execute("CREATE TABLE t (id INTEGER PRIMARY KEY, x TEXT, y)")
    for q in NAME_QUERIES:
        cur = db.execute(q)
        out.append("names " + " | ".join(d[0] for d in cur.description))
    db.close()
    return out


def main(argv):
    if len(argv) < 2:
        print(__doc__)
        return 2
    if argv[1] == "model":
        lines = model(int(argv[2]) if len(argv) > 2 else 5000)
    elif argv[1] == "names":
        lines = names()
    elif argv[1] == "version":
        lines = [sqlite3.sqlite_version]
    else:
        print(__doc__)
        return 2
    sys.stdout.reconfigure(encoding="utf-8", newline="\n")
    for line in lines:
        print(line)
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
