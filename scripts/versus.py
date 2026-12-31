#!/usr/bin/env python3
"""Time bqx against Google's bq command on the same tasks. Nothing is billed.

    PROJECT=my-project scripts/versus.py [RUNS]      (default: 7)

Both need a login. BQX is the binary to time (default: bqx). The runs of the two
take turns, so that a slow moment of the network hits both. Queries make their
own rows, prices come from dry runs, and the tables are only looked at.
"""
import os, statistics, subprocess, sys, tempfile, time

P, BQX = os.environ["PROJECT"], os.environ.get("BQX", "bqx")
RUNS = int(sys.argv[1]) if len(sys.argv) > 1 else 7
DATA, TABLE = "bigquery-public-data", "samples.shakespeare"
SQL = f"select word, sum(word_count) as n from `{DATA}.{TABLE}` where corpus = '%s' group by word"
PLAYS = "hamlet macbeth othello kinglear tempest coriolanus cymbeline juliuscaesar asyoulikeit twelfthnight sonnets kingjohn".split()


def rows(n):
    return f"select x as id, mod(x, 97) as city, concat('customer ', cast(x as string)) as name, x / 7 as amount from unnest(generate_array(1, {n})) as x"


def bq(*a):
    return ["bq", "--quiet", "--headless", f"--project_id={P}", *a]


def bqx(*a):
    return [BQX, *a, f"--project={P}"]


def query(*a):
    return bq("query", "--use_legacy_sql=false", *a)


def timed(cmds, out):
    """Seconds for some commands one after the other."""
    start = time.perf_counter()
    for c in cmds:
        with open(out, "wb") as f:
            done = subprocess.run(c, stdout=f, stderr=subprocess.PIPE)
        if done.returncode:
            sys.exit(f"{c[0]} failed: {done.stderr.decode()[-300:]}{open(out).read()[-300:]}")
    return time.perf_counter() - start


def main():
    with tempfile.TemporaryDirectory() as tmp:
        checks = os.path.join(tmp, "checks.toml")
        with open(checks, "w") as f:
            f.writelines(f'[[sql_check]]\nname = "{i}"\nsql = """{SQL % p}"""\nexpect_zero = true\n\n' for i, p in enumerate(PLAYS))
        n = 1_000_000
        tasks = [
            ("List the tables of a dataset", [bq("ls", f"{DATA}:samples")], [bqx("ls", f"{DATA}.samples")], RUNS),
            ("Show the schema of a table", [bq("show", "--schema", "--format=prettyjson", f"{DATA}:{TABLE}")], [bqx("schema", f"{DATA}.{TABLE}")], RUNS),
            ("Preview 20 rows", [bq("head", "-n", "20", f"{DATA}:{TABLE}")], [bqx("head", f"{DATA}.{TABLE}", "-n", "20")], RUNS),
            ("Price a query", [query("--dry_run", SQL % "hamlet")], [bqx("dry-run", "-e", SQL % "hamlet")], RUNS),
            ("Price 12 queries", [query("--dry_run", SQL % p) for p in PLAYS], [bqx("check", checks, "--dry-run")], min(RUNS, 5)),
            ("Run a small query", [query("--nouse_cache", "--format=csv", rows(100))], [bqx("query", "-e", rows(100), "--no-cache", "--format=csv")], RUNS),
            ("Save 1 million rows as CSV", [query("--nouse_cache", "--format=csv", "-n", str(n), rows(n))], [bqx("query", "-e", rows(n), "--no-cache", "--format=csv", "-o", os.path.join(tmp, "x.csv"))], min(RUNS, 3)),
        ]
        only = os.environ.get("ONLY", "")
        print("| | `bq` | `bqx` | |\n|---|---|---|---|")
        for name, a, b, runs in tasks:
            if only not in name:
                continue
            out = os.path.join(tmp, "out")
            times = [(timed(a, out), timed(b, out)) for _ in range(runs)]
            old, new = (statistics.median(t) for t in zip(*times))
            print(f"| {name} | {old:.1f} s | **{new:.1f} s** | {old / new:.1f}× |", flush=True)
            print(f"{name}: " + ", ".join(f"{x:.2f}/{y:.2f}" for x, y in times), file=sys.stderr)


if __name__ == "__main__":
    main()
