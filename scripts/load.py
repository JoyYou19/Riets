import json
import random
import time
import urllib.error
import urllib.request
from collections import deque
from concurrent.futures import ThreadPoolExecutor

INPUT_FILE = "fever/corpus.jsonl"
BASE_URL = "http://localhost:6006"
DB_NAME = "fever"
SHARD_COUNT = 7

BATCH_SIZE = 35_000   # documents per insert request
IN_FLIGHT = 6     # insert requests running at the same time

# Policy format since the analyzer refactor: named analyzers + a "document" schema.
# "$stemming" on a field is gone; a field picks an analyzer with "$analyzer"
# (fields without one use "$default"). See docs/analyzers.md.
POLICY = json.dumps({
    "analyzers": {
        "$default": {"stemming": "english", "min_length": 1, "ascii_folding": True, "stopwords": [
            "a", "an", "and", "are", "as", "at", "be", "but", "by", "for", "if", "in",
            "into", "is", "it", "of", "on", "or", "such", "that", "the", "their", "then",
            "there", "these", "they", "this", "to", "was", "will", "with",
            "has", "have", "had", "were", "been",
            "which", "from", "also", "an", "than"
        ]}},
    "document": {
        "_id": {
            "$type": "id_auto",
            "$list": True,
            "$weight": {"min": 90, "max": 95},
        },
        "title": {
            "$type": "text",
            "$list": True,
            "$exact": "case-insensitive",
            "$weight": {"min": 80, "max": 80},
            "$vector": True
        },
        "text": {
            "$type": "text",
            "$list": True,
            "$weight": {"min": 20, "max": 30},
            "$vector":True
        },
    },
})


def post(path, body):
    """POST to the server and return the parsed JSON reply (or an error dict)."""
    data = body.encode("utf-8") if isinstance(body, str) else body
    request = urllib.request.Request(
        f"{BASE_URL}{path}",
        data=data,
        method="POST",
        headers={"Accept": "application/json"},
    )
    try:
        with urllib.request.urlopen(request) as response:
            text = response.read().decode("utf-8")
    except urllib.error.HTTPError as e:
        text = e.read().decode("utf-8", errors="replace")
    except urllib.error.URLError as e:
        return {"error": str(e.reason)}

    try:
        return json.loads(text)
    except json.JSONDecodeError:
        return {"error": text}


def failed(reply):
    """True when the server rejected the request (transport error or non-2xx status)."""
    if "error" in reply:
        return True
    status = reply.get("status")
    return isinstance(status, int) and status >= 400


def batches_from_jsonl(path, batch_size):
    """Yield (body_bytes, doc_count) without parsing any JSON.

    Each line is a JSON object ending in '}'. The two test fields are added by
    replacing that final '}' with ',"random_year":...,"random_float":...}',
    which is far cheaper than json.loads + json.dumps per document.
    """
    batch = []
    with open(path, "rb") as f:
        for line_no, line in enumerate(f, start=1):
            line = line.strip()
            if not line:
                continue
            if not (line.startswith(b"{") and line.endswith(b"}")):
                print(f"[WARN] skipping line {line_no}: not a JSON object")
                continue

            extra = b'"random_year":%d,"random_float":%.4f}' % (
                random.randint(1900, 2024),
                random.uniform(0.0, 100.0),
            )
            if line == b"{}":
                batch.append(b"{" + extra)
            else:
                batch.append(line[:-1] + b"," + extra)

            if len(batch) >= batch_size:
                yield b"[" + b",".join(batch) + b"]", len(batch)
                batch = []

    if batch:
        yield b"[" + b",".join(batch) + b"]", len(batch)


def main():
    start = time.time()

    print(f"[INFO] Creating database '{DB_NAME}'...")
    print(post(f"/api/databases/{DB_NAME}/create-database",
               json.dumps({"shard_count": SHARD_COUNT})).get("title"))

    print(f"[INFO] Starting database '{DB_NAME}'...")
    print(post(f"/api/databases/{DB_NAME}/start-database", "").get("title"))

    print("[INFO] Setting policy...")
    reply = post(f"/api/databases/{DB_NAME}/set-policy", POLICY)
    print(reply.get("title"))
    if failed(reply):
        # inserting without the policy would index everything with the wrong fields/analyzers
        raise SystemExit(f"[ERROR] set-policy failed, not inserting: {reply}")

    sent = 0
    inserted = 0
    insert_path = f"/api/databases/{DB_NAME}/insert"

    def report(batch_no, batch_len, reply):
        nonlocal inserted
        data = reply.get("data") or {}
        if "error" in reply or "inserted" not in data:
            print(f"[ERROR] batch {batch_no}: {reply}")
            return
        inserted += data["inserted"]
        failed = batch_len - data["inserted"]
        elapsed = time.time() - start
        rate = inserted / elapsed if elapsed > 0 else 0
        line = (f"[batch {batch_no}] inserted {inserted:,} / sent {sent:,}"
                f"  ({rate:,.0f} docs/s, {elapsed:.1f}s)")
        if failed:
            line += f"  — {failed:,} failed: {reply.get('title')}"
        print(line, flush=True)

    print(f"[INFO] Uploading {INPUT_FILE} "
          f"({BATCH_SIZE:,} docs per request, {IN_FLIGHT} in flight)...")

    pending = deque()
    with ThreadPoolExecutor(max_workers=IN_FLIGHT) as pool:
        for batch_no, (payload, count) in enumerate(
            batches_from_jsonl(INPUT_FILE, BATCH_SIZE), start=1
        ):
            sent += count
            pending.append(
                (batch_no, count, pool.submit(post, insert_path, payload)))

            if len(pending) >= IN_FLIGHT:
                done_no, done_len, future = pending.popleft()
                report(done_no, done_len, future.result())

        for done_no, done_len, future in pending:
            report(done_no, done_len, future.result())

    duration = time.time() - start
    print(f"\n[INFO] Done: {inserted:,} of {
          sent:,} documents inserted in {duration:.2f}s.")


if __name__ == "__main__":
    main()
