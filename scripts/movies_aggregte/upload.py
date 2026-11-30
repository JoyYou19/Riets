"""Uploads actors.jsonl + movies.jsonl (+ relations.jsonl for characters) into ONE database.
Movies link to actors: cast[].actor -> actor_id."""
import json
import os
import subprocess
import time

HERE = os.path.dirname(os.path.abspath(__file__))
BASE_URL = "http://localhost:6006"
DB_NAME = "movies"
SHARD_COUNT = 4
BATCH = 10000

POLICY = {
    "document": {
        "id":         {"$type": "id", "$searchable": True, "$exact": "case-sensitive"},
        "kind":       {"$type": "text", "$exact": "case-insensitive"},

        # actor fields
        "actor_id":   {"$type": "text", "$exact": "case-sensitive"},
        "name":       {"$type": "text", "$exact": "case-insensitive"},
        "birth_year": {"$type": "int", "$searchable": True},
        "death_year": {"$type": "int", "$searchable": True},
        "profession": {"$type": "text", "$exact": "case-insensitive"},
        "professions": ["text"],

        # movie fields
        "title":      {"$type": "text", "$exact": "case-insensitive"},
        "year":       {"$type": "int", "$searchable": True},
        "runtime":    {"$type": "int", "$searchable": True},
        "genres":     ["text"],
        "cast": [{
            "character": "text",
            "actor": {"$type": "text", "$link": "actor_id"},
        }],
    }
}


def post(path, body):
    data = body if isinstance(body, str) else json.dumps(body)
    r = subprocess.run(
        ["curl", "-s", "-X", "POST", f"{BASE_URL}/api/databases/{DB_NAME}/{path}",
         "-H", "Accept: application/json", "--data-binary", "@-"],
        input=data.encode("utf-8"), capture_output=True)
    out = r.stdout.decode("utf-8", errors="replace").strip()
    try:
        return json.loads(out)
    except json.JSONDecodeError:
        return {"title": out[:300]}


def read_jsonl(name):
    with open(os.path.join(HERE, name), encoding="utf-8") as f:
        return [json.loads(line) for line in f if line.strip()]


def number(value):
    return int(value) if value not in (None, "", "\\N") else None


def actor_doc(a):
    professions = next((v for k, v in a.items() if k.startswith("string_split")), None) or []
    doc = {
        "id": a["actor_id"],
        "kind": "actor",
        "actor_id": a["actor_id"],
        "name": a["name"],
        "birth_year": number(a.get("birthYear")),
        "death_year": number(a.get("deathYear")),
        "profession": professions[0] if professions else None,
        "professions": professions,
    }
    return {k: v for k, v in doc.items() if v not in (None, [])}


def movie_doc(m, characters):
    # cast from relations.jsonl (has character names); fall back to actor_ids
    cast = characters.get(m["movie_id"]) or [
        {"actor": a} for a in m.get("actor_ids") or []]
    genres = m.get("genres")
    doc = {
        "id": m["movie_id"],
        "kind": "movie",
        "title": m["title"],
        "year": number(m.get("year")),
        "runtime": number(m.get("runtime")),
        "genres": genres.split(",") if genres not in (None, "", "\\N") else None,
        "cast": cast,
    }
    return {k: v for k, v in doc.items() if v not in (None, [])}


def upload(docs, label):
    inserted, failed = 0, 0
    for i in range(0, len(docs), BATCH):
        reply = post("insert", json.dumps(docs[i:i + BATCH]))
        data = reply.get("data") or {}
        if "inserted" not in data:
            print(f"[ERROR] {label} batch {i // BATCH}: {reply.get('title')}")
            continue
        inserted += data["inserted"]
        failures = data.get("failures") or []
        failed += len(failures)
        if failures:
            print(f"[WARN] {label} batch {i // BATCH}: {len(failures)} failed, first: {failures[0]}")
        print(f"[INFO] {label}: {inserted:,}/{len(docs):,}", flush=True)
    print(f"[INFO] {label} done: {inserted:,} inserted, {failed:,} failed")


def main():
    started = time.time()
    # start clean: a failed earlier run may have left documents under the old policy
    post("stop-database", "")
    post("delete-database", "")
    print("[INFO]", post("create-database", {"shard_count": SHARD_COUNT}).get("title"))
    print("[INFO]", post("start-database", "").get("title"))
    reply = post("set-policy", POLICY)
    print("[INFO] set-policy:", reply.get("title"), reply.get("detail") or "")
    if reply.get("status", 200) >= 400 or reply.get("title") == "Invalid Data":
        print("[ERROR] policy rejected, nothing uploaded:")
        print(json.dumps(reply, indent=2))
        return

    characters = {}
    for r in read_jsonl("relations.jsonl"):
        role = {"actor": r["actor_id"]}
        if r.get("characters"):
            role["character"] = r["characters"][0]
        characters.setdefault(r["movie_id"], []).append(role)

    upload([actor_doc(a) for a in read_jsonl("actors.jsonl")], "actors")
    upload([movie_doc(m, characters) for m in read_jsonl("movies.jsonl")], "movies")
    print(f"\n[INFO] done in {time.time() - started:.1f}s")


if __name__ == "__main__":
    main()
