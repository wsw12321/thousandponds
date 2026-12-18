"""Offline comparison with synthetic records. Run without -O, see docs/v1/向量检索对照.md."""

import os
import sqlite3
import sys
from contextlib import closing
from multiprocessing import get_context
from pathlib import Path
from statistics import mean, median
from tempfile import TemporaryDirectory
from time import perf_counter

import lancedb
import numpy as np
import pyarrow as pa
import sqlite_vec
from lancedb.index import FTS, IvfFlat


def connect(path):
    db = sqlite3.connect(path)
    db.enable_load_extension(True)
    try:
        sqlite_vec.load(db)
    finally:
        db.enable_load_extension(False)
    return db


def delete_and_exit(path, commit):
    db = connect(path)
    db.execute("BEGIN IMMEDIATE")
    db.execute("DELETE FROM memories WHERE id=1")
    db.execute("DELETE FROM entries WHERE rowid=1")
    if commit:
        db.commit()
    # Skip closing the connection, as if the process had been interrupted here.
    os._exit(0)


def check_recovery(path, commit, expected):
    child = get_context("spawn").Process(target=delete_and_exit, args=(path, commit))
    child.start()
    child.join(30)
    if child.is_alive():
        child.terminate()
        child.join()
        raise TimeoutError("SQLite child did not exit")
    assert child.exitcode == 0
    with closing(connect(path)) as db:
        assert db.execute("PRAGMA integrity_check").fetchone() == ("ok",)
        assert vec_ids(db) == expected
        assert db.execute("SELECT count(*) FROM memories WHERE id=1").fetchone()[0] == int(not commit)


def vec_ids(db):
    return [i for i, in db.execute(
        "SELECT rowid FROM entries WHERE embedding MATCH ? AND k=2 "
        "AND assistant=? AND kept=1 ORDER BY distance", ("[0,0]", "A")
    )]


def lance_ids(table, prefilter=True):
    query = table.search([0.0, 0.0]).where("assistant='A' AND kept=1", prefilter=prefilter)
    return [row["id"] for row in query.limit(2).to_list()]


def lifecycle(base):
    # 1 kept, 0 discarded, 2 pending. All three forbidden results are closer to [0, 0].
    rows = [
        (1, "A", 1, 0.4, "周五整理出差报销单"),
        (2, "A", 1, 0.7, "每月十五日购票"),
        (3, "B", 1, 0.0, "报销"),
        (4, "A", 0, 0.01, "报销"),
        (5, "A", 2, 0.02, "报销"),
    ]
    path = base / "records.sqlite"
    backup = base / "backup.sqlite"
    with closing(connect(path)) as db:
        print(db.execute("SELECT vec_debug()").fetchone()[0])
        assert db.execute("PRAGMA journal_mode=WAL").fetchone() == ("wal",)
        db.executescript("""
            CREATE TABLE memories(id INTEGER PRIMARY KEY, assistant TEXT, kept INTEGER, data TEXT);
            CREATE VIRTUAL TABLE entries USING vec0(
                assistant TEXT PARTITION KEY, kept INTEGER, embedding FLOAT[2]);
        """)
        with db:
            for i, a, state, x, text in rows:
                db.execute("INSERT INTO memories VALUES(?,?,?,?)", (i, a, state, text))
                db.execute("INSERT INTO entries(rowid,assistant,kept,embedding) VALUES(?,?,?,?)",
                           (i, a, state, f"[{x},0]"))
        assert vec_ids(db) == [1, 2]
        db.execute("UPDATE memories SET kept=0 WHERE id=1")
        db.execute("UPDATE entries SET kept=0 WHERE rowid=1")
        assert vec_ids(db) == [2]
        db.rollback()
        with closing(connect(backup)) as target:
            db.backup(target)
    with closing(connect(backup)) as restored:
        assert vec_ids(restored) == [1, 2]
    check_recovery(path, False, [1, 2])

    directory = base / "lance"
    table = lancedb.connect(directory).create_table("entries", data=[
        dict(id=i, assistant=a, kept=k, vector=[x, 0.0], data=text)
        for i, a, k, x, text in rows
    ])
    assert lance_ids(table) == [1, 2] and lance_ids(table, False) == []
    table.create_index("vector", config=IvfFlat(num_partitions=1))
    assert lance_ids(table) == [1, 2]
    for name in ("simple", "ngram"):
        config = FTS(base_tokenizer=name, ngram_min_length=2, ngram_max_length=2)
        table.create_index("data", config=config, replace=True)
        hits = {}
        for term in ("报销", "销", "差旅费", "购票", rows[0][4]):
            query = table.search(term, query_type="fts", fts_columns=["data"])
            hits[term] = [r["id"] for r in query.where("assistant='A' AND kept=1").to_list()]
        print(name, hits)
        assert hits["报销"] == ([1] if name == "ngram" else [])
        assert hits["销"] == hits["差旅费"] == []
    old = table.version
    check_recovery(path, True, [2])
    # SQLite committed the deletion while the other store still has the old version.
    candidates = lance_ids(table)
    with closing(connect(path)) as db:
        lookup = "SELECT 1 FROM memories WHERE id=? AND assistant=? AND kept=1"
        assert candidates == [1, 2]
        assert [i for i in candidates if db.execute(lookup, (i, "A")).fetchone()] == [2]
    table.delete("assistant='A' AND id=1")
    reopened = lancedb.connect(directory).open_table("entries")
    assert lance_ids(reopened) == [2]
    reopened.checkout(old)
    assert lance_ids(reopened) == [1, 2]
    print("Scope, discard, rollback, backup, process interruption, stale index, history: OK")


def compare(base):
    rng = np.random.default_rng(734)
    n, d, k = 10_000, 384, 5
    data = rng.normal(size=(n, d)).astype("f")
    queries = rng.normal(size=(32, d)).astype("f")
    ids = np.arange(n)
    owners = ids % 50
    kept = ids % 3 != 0
    expected = []
    for q in queries:
        distance = ((data - q) ** 2).sum(axis=1)
        distance[~((owners == 0) & kept)] = np.inf
        expected.append(set(np.argsort(distance)[:k]))

    def measure(name, method, exact=True):
        method(queries[0])
        times, recall = [], []
        for q, answer in zip(queries, expected):
            start = perf_counter()
            results = method(q)
            times.append((perf_counter() - start) * 1000)
            assert all(owners[i] == 0 and kept[i] for i in results)
            recall.append(len(answer.intersection(results)) / k)
        if exact:
            assert min(recall) == 1
        print(f"{name:14} Recall@5 {mean(recall):.3%}, "
              f"p50 {median(times):.3f} ms, p95 {np.percentile(times, 95):.3f} ms")

    for kind in ("regular", "metadata", "partition"):
        path = base / f"{kind}.sqlite"
        with closing(connect(path)) as db:
            if kind == "regular":
                db.execute("CREATE TABLE v(assistant INTEGER, kept INTEGER, v BLOB)")
                db.execute("CREATE INDEX scope ON v(assistant,kept)")
                tail = "ORDER BY vec_distance_l2(v,?) LIMIT 5"
            else:
                part = "PARTITION KEY" if kind == "partition" else ""
                db.execute(f"CREATE VIRTUAL TABLE v USING vec0(assistant INTEGER {part}, "
                           f"kept INTEGER, v FLOAT[{d}])")
                tail = "AND v MATCH ? AND k=5 ORDER BY distance"
            with db:
                db.executemany("INSERT INTO v(rowid,assistant,kept,v) VALUES(?,?,?,?)",
                               ((i, i % 50, int(kept[i]), data[i].tobytes()) for i in range(n)))
            sql = "SELECT rowid FROM v WHERE assistant=0 AND kept=1 " + tail
            measure(kind, lambda q: [i for i, in db.execute(sql, [q.tobytes()])])
        print(path.stat().st_size, "bytes")

    directory = base / "bench"
    table = lancedb.connect(directory).create_table("v", data=pa.table({
        "id": ids, "assistant": owners, "kept": kept.astype(int),
        "vector": pa.FixedSizeListArray.from_arrays(data.reshape(-1), d),
    }))

    def search(q, probes=None):
        query = table.search(q).where("assistant=0 AND kept=1", prefilter=True)
        query = query.nprobes(probes) if probes else query.bypass_vector_index()
        results = query.select(["id", "_distance"]).limit(k).to_list()
        return [row["id"] for row in results]

    for indexed in (False, True):
        if indexed:
            table.create_index("vector", config=IvfFlat(num_partitions=16))
            for probes in (1, 8, 16):
                measure(f"IVF_FLAT/{probes}", lambda q: search(q, probes), exact=False)
        else:
            measure("LanceDB flat", search)
        print(sum(p.stat().st_size for p in directory.rglob("*") if p.is_file()), "bytes")


if __name__ == "__main__":
    if not __debug__:
        raise RuntimeError("Do not disable assertions")
    print(sys.version, sqlite3.sqlite_version, lancedb.__version__, pa.__version__, np.__version__)
    with TemporaryDirectory() as tmp:
        lifecycle(Path(tmp))
        compare(Path(tmp))
