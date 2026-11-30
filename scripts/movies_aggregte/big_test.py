"""Big synthetic dataset for $link + /aggregate, with every answer checked.

Generates actors and movies (movies link to actors through cast[].actor -> actor_id),
uploads them into one database, computes the expected aggregates in Python while
generating, and compares them with what Corelamo returns. Then it changes data
(replace + delete actors) and checks again.

    python3 big_test.py                      # defaults below
    python3 big_test.py --movies 2000000 --actors 300000 --shards 8
"""
import argparse
import json
import random
import time
import urllib.error
import urllib.request
from collections import defaultdict

BASE_URL = "http://localhost:6006"
COUNTRIES = ["US", "GB", "FR", "DE", "IN", "JP", "KR", "IT", "ES", "CA",
             "AU", "BR", "MX", "SE", "NO", "DK", "PL", "LV", "LT", "EE"]
COUNTRY_WEIGHTS = [30, 12, 8, 7, 10, 6, 5, 4, 4, 3, 2, 2, 2, 1, 1, 1, 1, 0.5, 0.3, 0.2]
GENRES = ["Drama", "Comedy", "Action", "Horror", "Thriller", "Romance",
          "Documentary", "Animation", "Sci-Fi", "Crime"]
ROLES = ["lead", "support", "cameo", "voice"]

POLICY = {
    "document": {
        "id":          {"$type": "id", "$searchable": True, "$exact": "case-sensitive"},
        "kind":        {"$type": "text", "$exact": "case-insensitive"},
        # actor
        "actor_id":    {"$type": "text", "$exact": "case-sensitive"},
        "name":        {"$type": "text", "$exact": "case-insensitive"},
        "country":     {"$type": "text", "$exact": "case-insensitive"},
        "gender":      {"$type": "text", "$exact": "case-insensitive"},
        "birth_year":  {"$type": "int", "$searchable": True},
        "alive":       "bool",
        # movie
        "title":       {"$type": "text"},
        "year":        {"$type": "int", "$searchable": True},
        "runtime":     {"$type": "int", "$searchable": True},
        "budget":      {"$type": "float", "$searchable": True},
        "rating":      {"$type": "float", "$searchable": True},
        "genre":       {"$type": "text", "$exact": "case-insensitive"},
        "cast": [{
            "role":  {"$type": "text", "$exact": "case-insensitive"},
            "actor": {"$type": "text", "$exact": "case-sensitive", "$link": "actor_id"},
        }],
    }
}


# ───────────────────────────── http ─────────────────────────────

def call(db, path, body=None, method="POST"):
    data = b"" if body is None else (body if isinstance(body, bytes) else json.dumps(body).encode())
    request = urllib.request.Request(f"{BASE_URL}/api/databases/{db}/{path}", data=data,
                                     method=method, headers={"Accept": "application/json"})
    try:
        with urllib.request.urlopen(request, timeout=600) as response:
            return json.loads(response.read() or b"{}")
    except urllib.error.HTTPError as e:
        try:
            return json.loads(e.read())
        except json.JSONDecodeError:
            return {"status": e.code, "title": str(e)}


def upload(db, docs, label, batch):
    sent = inserted = 0
    started = time.time()
    for i in range(0, len(docs), batch):
        chunk = docs[i:i + batch]
        reply = call(db, "insert", json.dumps(chunk).encode())
        data = reply.get("data") or {}
        if "inserted" not in data:
            raise SystemExit(f"[ERROR] {label}: {reply}")
        inserted += data["inserted"]
        sent += len(chunk)
        if data.get("failures"):
            print(f"[WARN] {label}: {len(data['failures'])} failures, first {data['failures'][0]}")
        rate = sent / max(time.time() - started, 1e-9)
        print(f"\r[INFO] {label}: {sent:,}/{len(docs):,} ({rate:,.0f} docs/s)", end="", flush=True)
    print(f"\n[INFO] {label}: inserted {inserted:,} in {time.time() - started:.1f}s")


# ───────────────────────────── data ─────────────────────────────

def make_actors(n, rng):
    actors = []
    for i in range(n):
        doc = {
            "id": f"a-{i}", "kind": "actor", "actor_id": f"a-{i}",
            "name": f"Actor {i}",
            "country": rng.choices(COUNTRIES, COUNTRY_WEIGHTS)[0],
            "gender": rng.choice(["female", "male"]),
            "birth_year": rng.randint(1930, 2010),
            "alive": rng.random() > 0.1,
        }
        if rng.random() < 0.02:          # 2% have no country -> blank group
            del doc["country"]
        actors.append(doc)
    return actors


def make_movies(n, n_actors, rng, max_cast):
    movies = []
    for i in range(n):
        cast = []
        if rng.random() > 0.01:          # 1% have no cast at all
            for _ in range(rng.randint(1, max_cast)):
                if rng.random() < 0.03:  # 3% of rows point at an actor that does not exist
                    actor = f"a-missing-{rng.randint(0, 1000)}"
                else:                    # popular actors get many more movies
                    actor = f"a-{int(n_actors * rng.random() ** 2)}"
                cast.append({"role": rng.choice(ROLES), "actor": actor})
        doc = {
            "id": f"m-{i}", "kind": "movie", "title": f"Movie {i}",
            "year": rng.randint(1950, 2025),
            "runtime": rng.randint(60, 200),
            "budget": round(rng.uniform(0.1, 300.0), 2),
            "rating": round(rng.uniform(1.0, 10.0), 1),
            "genre": rng.choice(GENRES),
            "cast": cast,
        }
        if rng.random() < 0.05:          # 5% have no runtime -> avg ignores them
            del doc["runtime"]
        movies.append(doc)
    return movies


# ─────────────────────── expected answers (pure Python) ───────────────────────

def expected(actors, movies, group_field, movie_filter=lambda m: True,
             actor_filter=None, measure="runtime"):
    """group_by cast/actor/<group_field>, count + avg(measure), counted once per group.
    actor_filter: filter through the link -> the movie needs a matching actor, and only
    matching actors decide its groups (same link in filters and group_by)."""
    by_id = {a["actor_id"]: a for a in actors}
    count, total, values = defaultdict(int), defaultdict(float), defaultdict(int)
    grand = [0, 0.0, 0]
    for m in movies:
        if m.get("kind") != "movie" or not movie_filter(m):
            continue
        linked = [by_id.get(c["actor"]) for c in m["cast"]]
        if actor_filter:
            linked = [a for a in linked if a and actor_filter(a)]
            if not linked:
                continue
        groups = {a.get(group_field) for a in linked if a} - {None}
        if not groups:
            groups = {None}
        value = m.get(measure)
        grand[0] += 1
        if value is not None:
            grand[1] += value
            grand[2] += 1
        for g in groups:
            count[g] += 1
            if value is not None:
                total[g] += value
                values[g] += 1
    def label(g):
        return None if g is None else str(g).lower() if isinstance(g, bool) else str(g)
    groups = {label(g): (count[g], total[g] / values[g] if values[g] else None) for g in count}
    return groups, (grand[0], grand[1] / grand[2] if grand[2] else None)


def compare(name, db, body, want, wait=0):
    want_groups, want_total = want
    deadline = time.time() + wait
    while True:
        started = time.time()
        reply = call(db, "aggregate", body)
        ms = (time.time() - started) * 1000
        if time.time() >= deadline or matches(reply, body, want):
            break
        time.sleep(1)
    data = reply.get("data")
    if not data:
        print(f"[FAIL] {name}: {reply}")
        return False
    path = body["group_by"][0]
    got = {g["key"][path]: (g["values"]["n"], g["values"]["avg"]) for g in data["groups"]}
    got_total = (data["total"]["n"], data["total"]["avg"])

    def same(a, b):
        return a[0] == b[0] and (a[1] == b[1] or (a[1] is not None and b[1] is not None
                                                  and abs(a[1] - b[1]) < 1e-6))
    bad = [k for k in set(got) | set(want_groups)
           if k not in got or k not in want_groups or not same(got[k], want_groups[k])]
    ok = not bad and same(got_total, want_total)
    print(f"[{'PASS' if ok else 'FAIL'}] {name}: {len(got)} groups, total {got_total[0]:,} "
          f"movies, {ms:.0f} ms")
    for k in sorted(bad, key=str)[:10]:
        print(f"       {k}: got {got.get(k)} expected {want_groups.get(k)}")
    if not same(got_total, want_total):
        print(f"       total: got {got_total} expected {want_total}")
    return ok


def matches(reply, body, want):
    data = reply.get("data")
    if not data:
        return False
    path = body["group_by"][0]
    got = {g["key"][path]: g["values"]["n"] for g in data["groups"]}
    return got == {k: v[0] for k, v in want[0].items()}


def wait_until_indexed(db, n_movies):
    body = {"filters": {"kind": "movie"}, "measures": {"n": {"count": "*"}}}
    for _ in range(120):
        data = call(db, "aggregate", body).get("data") or {}
        if (data.get("total") or {}).get("n") == n_movies:
            return
        time.sleep(1)
    print("[WARN] not every movie is visible yet; results may differ")


# ───────────────────────────── main ─────────────────────────────

def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--db", default="movies_big")
    parser.add_argument("--movies", type=int, default=500_000)
    parser.add_argument("--actors", type=int, default=100_000)
    parser.add_argument("--max-cast", type=int, default=8)
    parser.add_argument("--shards", type=int, default=4)
    parser.add_argument("--batch", type=int, default=10_000)
    parser.add_argument("--seed", type=int, default=42)
    args = parser.parse_args()
    rng = random.Random(args.seed)
    db = args.db

    print("[INFO] generating...")
    actors = make_actors(args.actors, rng)
    movies = make_movies(args.movies, args.actors, rng, args.max_cast)
    rows = sum(len(m["cast"]) for m in movies)
    print(f"[INFO] {len(actors):,} actors, {len(movies):,} movies, {rows:,} cast rows")

    call(db, "stop-database")
    call(db, "delete-database", method="DELETE")
    print("[INFO]", call(db, "create-database", {"shard_count": args.shards}).get("title"))
    print("[INFO]", call(db, "start-database").get("title"))
    reply = call(db, "set-policy", POLICY)
    if reply.get("status", 200) >= 400:
        raise SystemExit(f"[ERROR] set-policy: {reply}")

    upload(db, actors, "actors", args.batch)
    upload(db, movies, "movies", args.batch)
    wait_until_indexed(db, len(movies))

    def q(group, filters=None):
        return {"filters": {"kind": "movie", **(filters or {})}, "group_by": [group],
                "measures": {"n": {"count": "*"}, "avg": {"avg": "runtime"}}}

    results = [
        compare("by country", db, q("cast/actor/country"),
                expected(actors, movies, "country")),
        compare("by birth_year", db, q("cast/actor/birth_year"),
                expected(actors, movies, "birth_year")),
        compare("by alive (bool)", db, q("cast/actor/alive"),
                expected(actors, movies, "alive")),
        compare("horror only, by gender", db, q("cast/actor/gender", {"genre": "Horror"}),
                expected(actors, movies, "gender", movie_filter=lambda m: m["genre"] == "Horror")),
        compare("filter through link: LV/LT/EE actors", db,
                q("cast/actor/country", {"cast/actor/country": {"OR": [{"exact": "LV"}, {"exact": "LT"}, {"exact": "EE"}]}}),
                expected(actors, movies, "country",
                         actor_filter=lambda a: a.get("country") in ("LV", "LT", "EE"))),
        compare("same actor: female AND born 1990..2000", db,
                q("cast/actor/gender", {"cast/actor/gender": "female",
                                        "cast/actor/birth_year": "1990..2000"}),
                expected(actors, movies, "gender",
                         actor_filter=lambda a: a["gender"] == "female"
                         and 1990 <= a["birth_year"] <= 2000)),
    ]

    # ── change data: move 1000 actors to LV (replace = new DocId), delete 1000 actors ──
    print("\n[INFO] replacing 1,000 actors (-> LV), then deleting 1,000 actors...")
    moved = actors[:1000]
    for a in moved:
        a["country"] = "LV"
    reply = call(db, "replace", json.dumps(moved).encode())
    print("[INFO] replace:", reply.get("title"))
    results.append(compare("after replace (new DocIds), by country", db, q("cast/actor/country"),
                           expected(actors, movies, "country"), wait=30))

    deleted = {a["id"] for a in actors[1000:2000]}
    reply = call(db, "delete", sorted(deleted), method="DELETE")
    print("[INFO] delete:", reply.get("title"), reply.get("detail") or "")
    actors = [a for a in actors if a["id"] not in deleted]
    results.append(compare("after delete, by country", db, q("cast/actor/country"),
                           expected(actors, movies, "country"), wait=30))

    print("\n[INFO] duplicate target value (expect 409 duplicate_link_target):")
    dup = dict(actors[5000], id="dup-test")
    print(json.dumps(call(db, "insert", json.dumps([dup]).encode()), indent=2))

    print(f"\n[{'PASS' if all(results) else 'FAIL'}] {sum(results)}/{len(results)} checks")


if __name__ == "__main__":
    main()
