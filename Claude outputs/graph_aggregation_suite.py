#!/usr/bin/env python3
"""One test suite for the graph, aggregations and search through the graph (CHA-516 and its
sub-issues). Every check prints PASS, FAIL, SKIP or TODO; the exit code is 1 if any check failed.

It replaces aggregation.py, terms.py, graph_batch_test.py, graph_traverse_test.py and big_test.py,
and adds the checks for `restrict` on /aggregate (CHA-521), search with the graph (CHA-522) and
graph/verify (CHA-513). Every section makes its own small database with known answers;
the `scale` section generates a larger one and works out every expected answer in Python.

    python3 graph_aggregation_suite.py                           # every section
    python3 graph_aggregation_suite.py --only restrict,search    # some sections
    python3 graph_aggregation_suite.py --skip backup,scale       # all but these
    python3 graph_aggregation_suite.py --strict                  # count TODO checks as failures
    python3 graph_aggregation_suite.py --scale-movies 200000 --scale-actors 40000 --shards 8

Sections (in the order they run):
    writes     graph/link and graph/unlink in batches, props, stop/start          (graph_batch_test)
    backup     backup and restore bring explicit edges back                       (graph_batch_test)
    walks      graph/traverse and graph/shortest_path                             (graph_traverse_test)
    restrict   restrict on /aggregate                                             (CHA-521, new)
    aggregate  group by and filter through edges, edge changes, explicit edges     (aggregation.py)
    terms      terms grouping on a document's own field, restart, delete          (terms.py)
    search     graph.restrict, boost and graph.expand on /search                  (CHA-522, new)
    deletes    a deleted document's explicit edges wait on a placeholder           (new)
    measures   min, max, count_rows, count_missing at extreme values              (CHA-487, new)
    filters    a filter and edge_filters on one measure                           (CHA-488, new)
    distinct   distinct_count of text, numbers, dates and connected documents     (CHA-493, new)
    shaping    order, min_count, size + other, fill_empty                         (CHA-490, new)
    ordered    first / last by a date, and date_range groups                      (CHA-495, CHA-514, new)
    auto       auto_histogram and auto_date_histogram, and the chosen intervals   (CHA-514, new)
    calc       formulas over measures: every operator, nulls, chains, cycles, fuzzing (CHA-491, new)
    subtotals  a row per parent group: matches a request with fewer levels         (CHA-489, new)
    planned    every Linear feature not built yet, as TODO checks                 (CHA-492..496)
    scale      a generated dataset, every answer worked out in Python             (big_test, rewritten)
    verify     graph/verify on every test database the run made, then repair      (CHA-513, new)

TODO marks a check for a feature that isn't built yet (the `planned` section: request shapes as
designed in Linear, names may still change). It turns into PASS by itself once the feature answers
correctly; a wrong answer stays TODO unless --strict is given, so run --strict when you build one. Only the standard library is used.
"""

import argparse
import http.client
import json
import math
import random
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
from collections import Counter, defaultdict

DEFAULT_BASE_URL = "http://localhost:6006"
DEFAULT_SHARD_COUNT = 2
REQUEST_TIMEOUT_SECONDS = 600
# writes are indexed in the background: keep asking until the expected result shows up
VISIBLE_WITHIN_SECONDS = 15
POLL_INTERVAL_SECONDS = 0.2
INSERT_BATCH_SIZE = 5_000
BLANK = None

ALL_SECTIONS = ["writes", "backup", "walks", "restrict", "aggregate", "terms", "search", "deletes", "measures", "filters", "distinct", "shaping", "ordered", "auto", "calc", "subtotals", "planned", "scale", "verify"]


# ───────────────────────────── HTTP ─────────────────────────────

class Corelamo:
    """One database on the server."""

    def __init__(self, base_url, database, token=None):
        self.base_url = base_url.rstrip("/")
        self.database = database
        self.token = token

    def request(self, path, body=None, method="POST"):
        payload = b"" if body is None else json.dumps(body).encode("utf-8")
        headers = {"Accept": "application/json", "Content-Type": "application/json"}
        if self.token:
            headers["X-Corelamo-Key"] = self.token
        request = urllib.request.Request(f"{self.base_url}{path}", data=payload, method=method, headers=headers)
        try:
            with urllib.request.urlopen(request, timeout=REQUEST_TIMEOUT_SECONDS) as response:
                status, text = response.status, response.read()
        except urllib.error.HTTPError as error:
            status, text = error.code, error.read()
        except (ConnectionError, http.client.HTTPException) as error:
            raise SystemExit(f"[ERROR] the server closed the connection on {method} {path} ({error!r}): "
                             f"it probably crashed, look at the server log for a panic") from error
        except urllib.error.URLError as error:
            raise SystemExit(f"[ERROR] cannot reach {self.base_url}: {error.reason}") from error
        try:
            reply = json.loads(text or b"{}")
        except json.JSONDecodeError:
            reply = {"title": text[:300].decode("utf-8", errors="replace")}
        if not isinstance(reply, dict):
            reply = {"data": reply}
        return status, reply

    def call(self, action, body=None, method="POST"):
        return self.request(f"/api/databases/{self.database}/{action}", body, method)

    def login(self, user, password):
        status, reply = self.request("/api/login", {"username": user, "password": password})
        token = (reply.get("data") or {}).get("token")
        if status >= 400 or not token:
            raise SystemExit(f"[ERROR] login failed: {reply.get('title')} {reply.get('detail') or ''}")
        self.token = token

    def other(self, name):
        """Another database on the same server, with the same login."""
        return Corelamo(self.base_url, name, self.token)


# ───────────────────────────── checks ─────────────────────────────

class Results:
    def __init__(self, strict):
        self.strict = strict
        self.passed = 0
        self.failed = []
        self.skipped = []
        self.todo = []

    def check(self, name, condition, detail=""):
        if condition:
            self.passed += 1
            print(f"  [PASS] {name}")
        else:
            self.failed.append(name)
            print(f"  [FAIL] {name}")
            if detail:
                print(f"         {detail}")
        return condition

    def skip(self, name, reason):
        self.skipped.append(name)
        print(f"  [SKIP] {name}: {reason}")

    def todo_check(self, name, condition, issue, detail=""):
        """A check for a feature that isn't built yet: TODO instead of FAIL, unless --strict."""
        if condition or self.strict:
            return self.check(name, condition, detail)
        self.todo.append(f"{name} ({issue})")
        print(f"  [TODO] {name}: not built yet ({issue})")
        return False


def section(title):
    print(f"\n── {title} " + "─" * max(0, 66 - len(title)))


def describe(status, reply):
    detail = json.dumps(reply.get("data"))
    if len(detail) > 500:
        detail = detail[:500] + "…"
    return f"HTTP {status}: {reply.get('title')} {reply.get('detail') or ''} data={detail}"


def expect_status(results, name, status, reply, expected_status):
    return results.check(name, status == expected_status,
                         f"expected HTTP {expected_status}, got {describe(status, reply)}")


def failure_codes(reply):
    """[(index, code)] of the per-entry failures of a batch reply."""
    return [(result.get("index"), result.get("code")) for result in (reply.get("data") or {}).get("results") or []]


def create_database(corelamo, results, shard_count, policy):
    corelamo.call("stop-database")
    corelamo.call("delete-database", method="DELETE")
    status, reply = corelamo.call("create-database", {"shard_count": shard_count})
    results.check(f"create '{corelamo.database}' with {shard_count} shards", status in (200, 201), describe(status, reply))
    status, reply = corelamo.call("start-database")
    results.check("start-database", status == 200, describe(status, reply))
    if policy is not None:
        status, reply = corelamo.call("set-policy", policy)
        if not results.check("set-policy", status == 200, describe(status, reply)):
            raise SystemExit("[ERROR] the policy was rejected; every later check would test the wrong fields")


def drop_database(corelamo):
    corelamo.call("stop-database")
    corelamo.call("delete-database", method="DELETE")


def restart(corelamo, results):
    status, reply = corelamo.call("stop-database")
    results.check("stop-database", status == 200, describe(status, reply))
    status, reply = corelamo.call("start-database")
    results.check("start-database", status == 200, describe(status, reply))


def insert_in_batches(corelamo, results, name, documents):
    inserted_total = 0
    for start in range(0, len(documents), INSERT_BATCH_SIZE):
        status, reply = corelamo.call("insert", documents[start:start + INSERT_BATCH_SIZE])
        if status != 200:
            return results.check(name, False, describe(status, reply))
        inserted_total += (reply.get("data") or {}).get("inserted") or 0
    return results.check(name, inserted_total == len(documents), f"inserted {inserted_total} of {len(documents)}")


def edges_of(corelamo, document_id, direction="out", relation_types=None):
    """Every edge of one document through graph/edges, paged."""
    body = {"ids": [document_id], "direction": direction, "limit": 1000}
    if relation_types:
        body["types"] = relation_types
    edges, offset = [], 0
    while True:
        body["offset"] = offset
        status, reply = corelamo.call("graph/edges", body)
        if status != 200:
            raise SystemExit(f"[ERROR] graph/edges failed: {describe(status, reply)}")
        page = reply["data"]["edges"]
        edges.extend(page)
        if not reply["data"]["truncated"] or not page:
            return edges
        offset += len(page)


# ───────────────────────────── aggregate helpers ─────────────────────────────

def groups_of(reply):
    """{key: values} where key is the label for one level, or a tuple of labels for several."""
    data = reply.get("data") or {}
    groups = {}
    for group in data.get("groups") or []:
        labels = tuple(group.get("key", {}).values())
        if not labels:
            continue  # no group_by: the one group is the same as the total
        groups[labels[0] if len(labels) == 1 else labels] = group.get("values", {})
    return groups, data.get("total") or {}


def ordered_keys(reply):
    return [tuple(group.get("key", {}).values())[0] for group in (reply.get("data") or {}).get("groups") or []]


def numbers_match(got, expected):
    if got is None or expected is None:
        return got == expected
    return abs(got - expected) <= 1e-6 * max(1.0, abs(expected))


def values_match(got_values, expected_values):
    return got_values.keys() == expected_values.keys() and all(
        numbers_match(got_values[key], expected_values[key]) for key in expected_values)


def expect_aggregate(results, corelamo, name, body, expected_groups, expected_total, measure="count",
                     wait_seconds=VISIBLE_WITHIN_SECONDS):
    """Asks until the result matches or the time is up, then reports the last answer.
    expected_groups: {key: number} for `measure`."""
    deadline = time.time() + wait_seconds
    while True:
        status, reply = corelamo.call("aggregate", body)
        groups, total = groups_of(reply)
        got = {key: values.get(measure) for key, values in groups.items()}
        matches = (status == 200 and values_match(got, expected_groups)
                   and numbers_match(total.get(measure), expected_total))
        if matches or time.time() >= deadline:
            break
        time.sleep(POLL_INTERVAL_SECONDS)
    detail = f"expected {shorten(expected_groups)} total {expected_total}, got {shorten(got)} total {total.get(measure)}"
    if status != 200:
        detail += f" ({describe(status, reply)})"
    return results.check(name, matches, detail)


def shorten(mapping, limit=12):
    items = sorted(mapping.items(), key=lambda item: str(item[0]))
    text = ", ".join(f"{key!r}: {value}" for key, value in items[:limit])
    return "{" + text + (f", … {len(items) - limit} more" if len(items) > limit else "") + "}"


def count_body(filters=None, group_by=None, measures=None, **extra):
    body = {"measures": measures or {"count": {"count": "*"}}}
    if filters:
        body["filters"] = filters
    if group_by:
        body["group_by"] = group_by
    body.update(extra)
    return body


# ═════════════════════════════ writes + backup (graph_batch_test) ═════════════════════════════

BULK_EDGE_COUNT = 5_000
HUB_ID = "hub"


def bulk_targets():
    return {f"bulk{number:05d}" for number in range(BULK_EDGE_COUNT)}


def test_writes(corelamo, results, shard_count):
    section("graph writes: batches, props, stop/start")
    create_database(corelamo, results, shard_count, None)

    edges = [{"from": HUB_ID, "to": target, "type": "BULK"} for target in sorted(bulk_targets())]
    started = time.time()
    status, reply = corelamo.call("graph/link", edges)
    data = reply.get("data") or {}
    results.check(f"link {BULK_EDGE_COUNT} edges in one request ({time.time() - started:.2f}s)",
                  status == 200 and data.get("linked") == BULK_EDGE_COUNT and not data.get("failed"),
                  describe(status, reply))
    found = {edge["to"] for edge in edges_of(corelamo, HUB_ID, relation_types=["BULK"])}
    results.check("graph/edges lists every linked edge", found == bulk_targets(), f"{len(found)} of {BULK_EDGE_COUNT}")

    edge = {"from": "a", "to": "b", "type": "SAME_REQUEST"}
    corelamo.call("graph/link", [edge])
    status, reply = corelamo.call("graph/unlink", [edge, edge])
    data = reply.get("data") or {}
    results.check("unlink twice in one request: first applied, second not_found (207)",
                  status == 207 and data.get("unlinked") == 1 and failure_codes(reply) == [(1, "not_found")],
                  describe(status, reply))
    results.check("the unlinked edge is gone", not [e for e in edges_of(corelamo, "a") if e["to"] == "b"])

    status, reply = corelamo.call("graph/link", [
        {"from": "c", "to": "d", "type": "MIXED"},
        {"from": "c", "to": "c", "type": "MIXED"},
        {"from": "c", "to": "e", "type": ""},
        {"from": "c", "to": "f", "type": "MIXED", "props": {"weight": 3}},
    ])
    data = reply.get("data") or {}
    results.check("bad entries fail alone, the rest link (207)",
                  status == 207 and data.get("linked") == 2
                  and sorted(index for index, _ in failure_codes(reply)) == [1, 2],
                  describe(status, reply))
    corelamo.call("graph/link", [{"from": "c", "to": "f", "type": "MIXED", "props": {"weight": 7}}])
    results.check("linking the same edge again replaces its props", props_of_c_to_f(corelamo) == {"weight": 7},
                  f"props: {props_of_c_to_f(corelamo)}")

    for name, body in (("link with no edges is rejected (400)", []),
                       ("link with an unknown field is rejected (400)",
                        [{"from": "a", "to": "b", "type": "X", "color": "red"}])):
        status, reply = corelamo.call("graph/link", body)
        expect_status(results, name, status, reply, 400)

    restart(corelamo, results)
    check_writes_survived(corelamo, results, "after stop/start (snapshot + WAL)")
    # the WAL now holds Unlink records: a second restart reads them back (CHA-520)
    restart(corelamo, results)
    check_writes_survived(corelamo, results, "after a second stop/start (Unlink records read back)")


def props_of_c_to_f(corelamo):
    return next((edge["props"] for edge in edges_of(corelamo, "c") if edge["to"] == "f"), None)


def check_writes_survived(corelamo, results, moment):
    found = {edge["to"] for edge in edges_of(corelamo, HUB_ID, relation_types=["BULK"])}
    results.check(f"all {BULK_EDGE_COUNT} bulk edges still there {moment}", found == bulk_targets(),
                  f"{len(found)} of {BULK_EDGE_COUNT}")
    results.check(f"replaced props still there {moment}", props_of_c_to_f(corelamo) == {"weight": 7})
    results.check(f"the unlinked edge stays gone {moment}",
                  not [e for e in edges_of(corelamo, "a") if e["to"] == "b"])


def listed_backup_ids(corelamo):
    status, reply = corelamo.call("list-backups", method="GET")
    return {backup["backup_id"] for backup in (reply.get("data") or {}).get("backups") or []}


def test_backup(corelamo, results, shard_count, writes_ran):
    section("backup and restore of explicit edges")
    if not writes_ran:
        create_database(corelamo, results, shard_count, None)
    corelamo.call("graph/link", [{"from": "r", "to": "kept", "type": "RESTORE"}])
    known = listed_backup_ids(corelamo)
    status, reply = corelamo.call("backup")
    results.check("full backup started", status < 400, describe(status, reply))
    backup_id, deadline = None, time.time() + 120
    while backup_id is None and time.time() < deadline:
        backup_id = next(iter(listed_backup_ids(corelamo) - known), None)
        time.sleep(0.5)
    if not results.check("full backup listed", backup_id is not None):
        return

    corelamo.call("graph/unlink", [{"from": "r", "to": "kept", "type": "RESTORE"}])
    corelamo.call("graph/link", [{"from": "r", "to": "added_after_backup", "type": "RESTORE"}])
    deadline = time.time() + 120
    while True:
        status, reply = corelamo.call(f"restore-backup/{backup_id}")
        busy = status == 409 or "progress" in str(reply.get("detail", "")).lower()
        if not busy or time.time() > deadline:
            break
        time.sleep(0.5)
    results.check(f"restore {backup_id}", status < 400, describe(status, reply))
    targets = {edge["to"] for edge in edges_of(corelamo, "r", relation_types=["RESTORE"])}
    results.check("restore brings back the edge unlinked after the backup", "kept" in targets, str(sorted(targets)))
    results.check("restore removes the edge linked after the backup", "added_after_backup" not in targets,
                  str(sorted(targets)))
    if writes_ran:
        check_writes_survived(corelamo, results, "after restore")
    restart(corelamo, results)
    targets = {edge["to"] for edge in edges_of(corelamo, "r", relation_types=["RESTORE"])}
    results.check("restored edges survive stop/start", targets == {"kept"}, str(sorted(targets)))
    status, reply = corelamo.call(f"delete-backup/{backup_id}", method="DELETE")
    results.check("delete the backup", status < 400, describe(status, reply))
    results.check("deleted backup no longer listed", backup_id not in listed_backup_ids(corelamo))


# ═════════════════════════════ people graph: walks + restrict ═════════════════════════════
#
#   alice -KNOWS-> bob -KNOWS-> carol -KNOWS-> dave -KNOWS-> ghost -KNOWS-> frank
#   alice -WORKS_WITH-> erin -KNOWS-> dave
#   city: erin Tallinn, everyone else Riga. ghost is never inserted (a placeholder).

PEOPLE_POLICY = {
    "document": {
        "id": {"$type": "id", "$searchable": True, "$exact": "case-sensitive"},
        "name": {"$type": "text", "$exact": "case-insensitive"},
        "city": {"$type": "text", "$exact": "case-insensitive"},
        "age": {"$type": "int", "$searchable": True},
    }
}
PEOPLE_GRAPH = [
    {"id": "alice", "name": "Alice", "city": "Riga", "age": 31},
    {"id": "bob", "name": "Bob", "city": "Riga", "age": 25},
    {"id": "carol", "name": "Carol", "city": "Riga", "age": 47},
    {"id": "dave", "name": "Dave", "city": "Riga", "age": 38},
    {"id": "erin", "name": "Erin", "city": "Tallinn", "age": 29},
    {"id": "frank", "name": "Frank", "city": "Riga", "age": 52},
]
PEOPLE_EDGES = [
    {"from": "alice", "to": "bob", "type": "KNOWS"},
    {"from": "bob", "to": "carol", "type": "KNOWS"},
    {"from": "carol", "to": "dave", "type": "KNOWS"},
    {"from": "alice", "to": "erin", "type": "WORKS_WITH", "props": {"since": 2021}},
    {"from": "erin", "to": "dave", "type": "KNOWS"},
    {"from": "dave", "to": "ghost", "type": "KNOWS"},
    {"from": "ghost", "to": "frank", "type": "KNOWS"},
]


def setup_people(corelamo, results, shard_count):
    create_database(corelamo, results, shard_count, PEOPLE_POLICY)
    insert_in_batches(corelamo, results, f"insert {len(PEOPLE_GRAPH)} people", PEOPLE_GRAPH)
    status, reply = corelamo.call("graph/link", PEOPLE_EDGES)
    results.check(f"link {len(PEOPLE_EDGES)} edges", status == 200, describe(status, reply))


def reached_pairs(data):
    return [(node["id"], node["depth"]) for node in data.get("reached") or []]


def test_walks(corelamo, results):
    section("graph/traverse and graph/shortest_path")

    def walk(path, body):
        status, reply = corelamo.call(path, body)
        return status, reply.get("data") or {}

    status, data = walk("graph/traverse", {"from": ["alice"], "max_depth": 2})
    results.check("traverse: start at depth 0, then by depth, each level by type then id",
                  status == 200 and reached_pairs(data) == [("alice", 0), ("bob", 1), ("erin", 1), ("carol", 2), ("dave", 2)],
                  f"{status} {reached_pairs(data)}")
    via = {node["id"]: node["via"] for node in data.get("reached") or []}
    results.check("traverse: via is the first edge a document was reached by (start: null)",
                  via.get("alice") is None and (via.get("erin") or {}).get("type") == "WORKS_WITH"
                  and (via.get("erin") or {}).get("props") == {"since": 2021}
                  and (via.get("dave") or {}).get("from") == "erin", json.dumps(via)[:300])
    results.check("traverse: truncated false when everything fit", data.get("truncated") is False)

    status, data = walk("graph/traverse", {"from": ["alice"], "types": ["KNOWS"], "max_depth": 3})
    results.check("traverse: types limits the edges followed (erin not reached)",
                  reached_pairs(data) == [("alice", 0), ("bob", 1), ("carol", 2), ("dave", 3)], str(reached_pairs(data)))
    status, data = walk("graph/traverse", {"from": ["alice"], "max_depth": 3, "where": {"city": "Riga"}})
    results.check("traverse: a document failing where is not listed or walked through",
                  reached_pairs(data) == [("alice", 0), ("bob", 1), ("carol", 2), ("dave", 3)], str(reached_pairs(data)))
    status, data = walk("graph/traverse", {"from": ["alice"], "max_depth": 3, "max_nodes": 2})
    results.check("traverse: max_nodes counts reached documents, not the start, and sets truncated",
                  reached_pairs(data) == [("alice", 0), ("bob", 1), ("erin", 1)] and data.get("truncated") is True,
                  f"{reached_pairs(data)} truncated={data.get('truncated')}")
    status, data = walk("graph/traverse", {"from": ["carol"], "max_depth": 4})
    reached_ids = [node_id for node_id, _ in reached_pairs(data)]
    results.check("traverse: the placeholder ghost is listed, frank behind it is not",
                  "ghost" in reached_ids and "frank" not in reached_ids, str(reached_pairs(data)))
    status, data = walk("graph/traverse", {"from": ["dave"], "direction": "in", "max_depth": 1})
    results.check("traverse: direction in follows edges backwards",
                  reached_pairs(data) == [("dave", 0), ("carol", 1), ("erin", 1)], str(reached_pairs(data)))
    status, data = walk("graph/traverse", {"from": ["dave"], "direction": "both", "max_depth": 1,
                                            "with_documents": True, "return_fields": {"name": True}})
    nodes = data.get("nodes") or {}
    results.check("traverse: nodes holds the reached documents; the placeholder has none",
                  (nodes.get("carol") or {}).get("name") == "Carol" and "ghost" not in nodes and "dave" in nodes,
                  json.dumps(nodes)[:300])
    for name, body in (("traverse rejected: max_depth above 5", {"from": ["alice"], "max_depth": 6}),
                       ("traverse rejected: empty from", {"from": []}),
                       ("traverse rejected: return_fields without with_documents",
                        {"from": ["alice"], "return_fields": {"name": True}}),
                       ("traverse rejected: unknown field", {"from": ["alice"], "depth": 2})):
        status, reply = corelamo.call("graph/traverse", body)
        expect_status(results, name, status, reply, 400)

    status, data = walk("graph/shortest_path", {"from": "alice", "to": "dave"})
    results.check("shortest_path: the 2-edge route wins over the 3-edge one",
                  status == 200 and data.get("path") == ["alice", "erin", "dave"] and data.get("complete") is True,
                  f"{status} {data.get('path')}")
    results.check("shortest_path: edges are in path order",
                  [(e["from"], e["to"], e["type"]) for e in data.get("edges") or []]
                  == [("alice", "erin", "WORKS_WITH"), ("erin", "dave", "KNOWS")], json.dumps(data.get("edges"))[:300])
    status, data = walk("graph/shortest_path", {"from": "alice", "to": "dave", "types": ["KNOWS"]})
    results.check("shortest_path: types forces the longer route",
                  data.get("path") == ["alice", "bob", "carol", "dave"], str(data.get("path")))
    status, data = walk("graph/shortest_path", {"from": "dave", "to": "alice"})
    results.check("shortest_path: no path against the edge direction (path null, complete)",
                  status == 200 and data.get("path") is None and data.get("edges") == [] and data.get("complete") is True,
                  json.dumps(data)[:300])
    status, data = walk("graph/shortest_path", {"from": "dave", "to": "alice", "direction": "both"})
    results.check("shortest_path: direction both, each edge keeps its real direction",
                  data.get("path") == ["dave", "erin", "alice"]
                  and [(e["from"], e["to"]) for e in data.get("edges") or []] == [("erin", "dave"), ("alice", "erin")],
                  json.dumps(data)[:300])
    status, data = walk("graph/shortest_path", {"from": "alice", "to": "frank", "max_depth": 10})
    results.check("shortest_path: never goes through a placeholder",
                  data.get("path") is None and data.get("complete") is True, json.dumps(data)[:300])
    status, data = walk("graph/shortest_path", {"from": "dave", "to": "frank", "direction": "both"})
    results.check("shortest_path: a meeting at a placeholder is not a path", data.get("path") is None)
    status, data = walk("graph/shortest_path", {"from": "alice", "to": "dave", "max_depth": 1})
    results.check("shortest_path: a path longer than max_depth is not found", data.get("path") is None)
    status, data = walk("graph/shortest_path", {"from": "alice", "to": "alice"})
    results.check("shortest_path: same document is a path of 0 edges",
                  data.get("path") == ["alice"] and data.get("edges") == [])
    status, data = walk("graph/shortest_path", {"from": "alice", "to": "dave", "with_documents": True,
                                                 "return_fields": {"name": True, "city": True}})
    nodes = data.get("nodes") or {}
    results.check("shortest_path: nodes holds every document on the path",
                  sorted(nodes) == ["alice", "dave", "erin"] and (nodes.get("erin") or {}).get("city") == "Tallinn",
                  json.dumps(nodes)[:300])
    for name, body in (("shortest_path rejected: max_depth above 10", {"from": "alice", "to": "dave", "max_depth": 11}),
                       ("shortest_path rejected: empty to", {"from": "alice", "to": ""})):
        status, reply = corelamo.call("graph/shortest_path", body)
        expect_status(results, name, status, reply, 400)


def test_restrict(corelamo, results):
    section("restrict on /aggregate (CHA-521)")
    by_city = [{"terms": {"field": "city"}}]
    knows_city = [{"edges": {"path": [{"type": "KNOWS"}], "field": "city"}}]

    def restricted(group_by=by_city, filters=None, measures=None, **walk):
        return count_body(filters=filters, group_by=group_by, measures=measures, restrict=walk)

    expect_aggregate(results, corelamo, "no restrict: every person, riga 5, tallinn 1",
                     count_body(group_by=by_city), {"riga": 5, "tallinn": 1}, 6)
    expect_aggregate(results, corelamo,
                     "two steps out from alice: bob, erin, carol, dave (the start is not counted)",
                     restricted(**{"from": ["alice"], "max_depth": 2}), {"riga": 3, "tallinn": 1}, 4)
    expect_aggregate(results, corelamo, "default max_depth is 1: bob and erin",
                     restricted(**{"from": ["alice"]}), {"riga": 1, "tallinn": 1}, 2)
    expect_aggregate(results, corelamo, "types KNOWS only, three steps: bob, carol, dave",
                     restricted(**{"from": ["alice"], "types": ["KNOWS"], "max_depth": 3}), {"riga": 3}, 3)
    expect_aggregate(results, corelamo, "restrict AND filters: reached and city Riga",
                     restricted(filters={"city": "Riga"}, **{"from": ["alice"], "max_depth": 2}), {"riga": 3}, 3)
    expect_aggregate(results, corelamo, "direction in from dave: carol and erin",
                     restricted(**{"from": ["dave"], "direction": "in"}), {"riga": 1, "tallinn": 1}, 2)
    expect_aggregate(results, corelamo, "direction both from erin: alice and dave",
                     restricted(**{"from": ["erin"], "direction": "both"}), {"riga": 2}, 2)
    expect_aggregate(results, corelamo, "a placeholder on the walk counts as nothing (carol: dave only)",
                     restricted(**{"from": ["carol"], "max_depth": 4}), {"riga": 1}, 1)
    expect_aggregate(results, corelamo, "a start document is never counted, even when another start reaches it",
                     restricted(**{"from": ["alice", "bob"], "types": ["KNOWS"]}), {"riga": 1}, 1)
    expect_aggregate(results, corelamo, "a walk that reaches nothing: no groups, total 0",
                     restricted(**{"from": ["frank"]}), {}, 0)
    expect_aggregate(results, corelamo, "an unknown start id: no groups, total 0",
                     restricted(**{"from": ["nobody"]}), {}, 0)
    expect_aggregate(results, corelamo, "restrict with an edges level: bob -> carol, erin -> dave",
                     restricted(group_by=knows_city, **{"from": ["alice"]}), {"riga": 2}, 2)
    expect_aggregate(results, corelamo, "restrict with sum and avg: ages of bob (25) and erin (29)",
                     restricted(group_by=None, measures={"sum": {"sum": "age"}}, **{"from": ["alice"]}),
                     {}, 54, measure="sum")
    expect_aggregate(results, corelamo, "restrict with a histogram on age",
                     restricted(group_by=[{"histogram": {"field": "age", "interval": 10}}],
                                **{"from": ["alice"], "max_depth": 2}),
                     {"20": 2, "30": 1, "40": 1}, 4)

    status, reply = corelamo.call("aggregate", restricted(**{"from": ["alice"], "max_depth": 2, "max_nodes": 1}))
    expect_status(results, "a walk that stops at max_nodes is a 400, not a low count", status, reply, 400)
    results.check("...and the message says to raise max_nodes", "max_nodes" in json.dumps(reply), describe(status, reply))
    for name, walk in (("restrict rejected: max_depth above 5", {"from": ["alice"], "max_depth": 6}),
                       ("restrict rejected: empty from", {"from": []}),
                       ("restrict rejected: max_nodes above 100,000", {"from": ["alice"], "max_nodes": 100_001})):
        status, reply = corelamo.call("aggregate", restricted(**walk))
        expect_status(results, name, status, reply, 400)

    status, reply = corelamo.call("graph/link", [{"from": "alice", "to": "frank", "type": "KNOWS"}])
    results.check("link alice -> frank", status == 200, describe(status, reply))
    expect_aggregate(results, corelamo, "a new edge is seen by the next restrict: bob, erin, frank",
                     restricted(**{"from": ["alice"]}), {"riga": 2, "tallinn": 1}, 3)
    status, reply = corelamo.call("graph/unlink", [{"from": "alice", "to": "frank", "type": "KNOWS"}])
    results.check("unlink alice -> frank", status == 200, describe(status, reply))
    expect_aggregate(results, corelamo, "...and an unlinked one is gone again",
                     restricted(**{"from": ["alice"]}), {"riga": 1, "tallinn": 1}, 2)


# ═════════════════════════════ movies: aggregate + terms (aggregation.py, terms.py) ═════════════════════════════

MOVIES_POLICY = {
    "document": {
        "id": {"$type": "id", "$searchable": True, "$exact": "case-sensitive"},
        "kind": {"$type": "text", "$exact": "case-insensitive"},
        "name": {"$type": "text"},
        "country": {"$type": "text", "$exact": "case-sensitive"},
        # a list field: the policy wraps it in [ ]
        "genre": [{"$type": "text", "$exact": "case-insensitive"}],
        "company": {"$type": "text", "$exact": "case-insensitive"},
        "status": {"$type": "text", "$exact": "case-sensitive"},
        "year": {"$type": "int", "$searchable": True},
        "revenue": {"$type": "int", "$searchable": True},
    }
}
MOVIE_PEOPLE = [
    {"id": "p1", "kind": "person", "name": "Tom", "country": "US"},
    {"id": "p2", "kind": "person", "name": "Ciara", "country": "IE"},
    {"id": "p3", "kind": "person", "name": "Sean", "country": "IE"},
]
MOVIES = [
    # 'Drama' and 'drama' in one array: counted once, as "drama"
    {"id": "m1", "kind": "movie", "name": "First", "year": 1999, "revenue": 100, "genre": ["Drama", "drama", "Action"],
     "relationships": [{"target": "p1", "type": "ACTED_IN"}, {"target": "p2", "type": "ACTED_IN"}]},
    {"id": "m2", "kind": "movie", "name": "Second", "year": 2010, "revenue": 50, "genre": ["DRAMA"],
     "relationships": [{"target": "p3", "type": "ACTED_IN"}]},
    # no genre, no edges: the blank group
    {"id": "m3", "kind": "movie", "name": "Third", "year": 2021, "revenue": 10},
]
ACTED_IN = [{"type": "ACTED_IN"}]
BY_ACTOR_COUNTRY = {"edges": {"path": ACTED_IN, "field": "country"}}
BY_GENRE = {"terms": {"field": "genre"}}
MOVIE_FILTER = {"kind": "movie"}
ORDER_FILTER = {"kind": "order"}
# orders: company j gets (COMPANY_COUNT - j) orders, so every count differs and the top N is
# exact; every 7th order spells the company in upper case to check case folding
COMPANY_COUNT = 150
TOP_SIZE = 10


def movie_count(group_by=None, **extra):
    return count_body(filters=MOVIE_FILTER, group_by=group_by, measures={"movies": {"count": "*"}}, **extra)


def make_orders():
    orders, order_number = [], 0
    for company_index in range(COMPANY_COUNT):
        company_name = f"Company {company_index:03d}"
        for _ in range(COMPANY_COUNT - company_index):
            orders.append({
                "id": f"o{order_number}",
                "kind": "order",
                "company": company_name.upper() if order_number % 7 == 0 else company_name,
                "status": "open" if order_number % 3 == 0 else "paid",
                "revenue": order_number % 100,
            })
            order_number += 1
    return orders


def top_counts(counter, size):
    """The `size` biggest counts, biggest first, equal counts by name: the order the server uses."""
    return sorted(counter.items(), key=lambda item: (-item[1], item[0]))[:size]


def setup_movies(corelamo, results, shard_count, orders):
    create_database(corelamo, results, shard_count, MOVIES_POLICY)
    insert_in_batches(corelamo, results, "insert 3 people and 3 movies with relationships", MOVIE_PEOPLE + MOVIES)
    insert_in_batches(corelamo, results, f"insert {len(orders)} orders", orders)


def test_aggregate(corelamo, results):
    section("aggregate: group by and filter through edges")
    expect_aggregate(results, corelamo, "movies per actor country: IE 2, US 1, blank 1",
                     movie_count([BY_ACTOR_COUNTRY]), {"IE": 2, "US": 1, BLANK: 1}, 3, measure="movies")
    status, reply = corelamo.call("aggregate", movie_count([BY_ACTOR_COUNTRY]))
    results.check("response key is 'ACTED_IN/country'",
                  ((reply.get("data") or {}).get("groups") or [{}])[0].get("key", {}).keys() == {"ACTED_IN/country"},
                  describe(status, reply))
    expect_aggregate(results, corelamo, "sum of revenue per actor country: IE 150, US 100, blank 10",
                     count_body(MOVIE_FILTER, [BY_ACTOR_COUNTRY], {"revenue": {"sum": "revenue"}}),
                     {"IE": 150, "US": 100, BLANK: 10}, 160, measure="revenue")
    expect_aggregate(results, corelamo, "avg revenue per actor country: IE 75, US 100, blank 10",
                     count_body(MOVIE_FILTER, [BY_ACTOR_COUNTRY], {"revenue": {"avg": "revenue"}}),
                     {"IE": 75, "US": 100, BLANK: 10}, 160 / 3, measure="revenue")
    expect_aggregate(results, corelamo, "edge filter US: only m1, and only under US",
                     movie_count([BY_ACTOR_COUNTRY], edge_filters=[{"path": ACTED_IN, "where": {"country": "US"}}]),
                     {"US": 1}, 1, measure="movies")
    expect_aggregate(results, corelamo, "edge filter IE: m1 and m2, m1's US actor left out",
                     movie_count([BY_ACTOR_COUNTRY], edge_filters=[{"path": ACTED_IN, "where": {"country": "IE"}}]),
                     {"IE": 2}, 2, measure="movies")
    expect_aggregate(results, corelamo, "edge filter without group_by: total only",
                     movie_count(edge_filters=[{"path": ACTED_IN, "where": {"country": "US"}}]), {}, 1, measure="movies")
    by_era = {"range": {"field": "year", "ranges": [{"to": 2000, "label": "before 2000"},
                                                     {"from": 2000, "label": "2000 and later"}]}}
    expect_aggregate(results, corelamo, "two levels: actor country x year range",
                     movie_count([BY_ACTOR_COUNTRY, by_era]),
                     {("US", "before 2000"): 1, ("IE", "before 2000"): 1, ("IE", "2000 and later"): 1,
                      (BLANK, "2000 and later"): 1}, 3, measure="movies")
    co_stars = {"edges": {"path": [{"type": "ACTED_IN"}, {"type": "ACTED_IN", "direction": "in"}], "field": "kind"}}
    expect_aggregate(results, corelamo, "two-step path back to the movies: no movie is its own co-star movie",
                     movie_count([co_stars]), {BLANK: 3}, 3, measure="movies")
    actors_by_movie_kind = {"edges": {"path": [{"type": "ACTED_IN", "direction": "in"}], "field": "kind"}}
    expect_aggregate(results, corelamo, "direction in: people per kind of what points at them",
                     count_body({"kind": "person"}, [actors_by_movie_kind]), {"movie": 3}, 3)

    section("aggregate: requests that must be rejected")
    cases = [
        ("a path of 4 steps", [{"edges": {"path": ACTED_IN * 4, "field": "country"}}], None),
        ("an edges level without a field", [{"edges": {"path": ACTED_IN, "field": ""}}], None),
        ("an edges label field without $exact", [{"edges": {"path": ACTED_IN, "field": "name"}}], None),
        ("the same relationship type filtered twice", None,
         [{"path": ACTED_IN, "where": {"country": "US"}}, {"path": ACTED_IN, "where": {"country": "IE"}}]),
        ("a histogram on a text field", [{"histogram": {"field": "country", "interval": 1}}], None),
        ("a histogram with interval 0", [{"histogram": {"field": "year", "interval": 0}}], None),
        ("a range with from >= to", [{"range": {"field": "year", "ranges": [{"from": 2000, "to": 1990}]}}], None),
        ("sum of a text field", None, None),
    ]
    for name, group_by, edge_filters in cases:
        body = movie_count(group_by)
        if edge_filters:
            body["edge_filters"] = edge_filters
        if name == "sum of a text field":
            body["measures"] = {"bad": {"sum": "country"}}
        status, reply = corelamo.call("aggregate", body)
        expect_status(results, name, status, reply, 400)
    status, reply = corelamo.call("insert", [{"id": "m4", "kind": "movie", "name": "Mirror",
                                              "relationships": [{"target": "m4", "type": "REFERENCES"}]}])
    results.check("insert with a self-relationship is rejected", status >= 400, describe(status, reply))
    expect_aggregate(results, corelamo, "...and nothing was stored", movie_count(), {}, 3, measure="movies")

    section("aggregate: embedded edges follow document writes")
    status, reply = corelamo.call("partial-replace", [{"id": "m3", "patch": {"relationships": [{"target": "p1", "type": "ACTED_IN"}]}}])
    results.check("partial-replace m3 with an edge to p1", status == 200, describe(status, reply))
    expect_aggregate(results, corelamo, "m3 now counts under US: IE 2, US 2",
                     movie_count([BY_ACTOR_COUNTRY]), {"IE": 2, "US": 2}, 3, measure="movies")
    status, reply = corelamo.call("partial-replace", [{"id": "m2", "patch": {"name": "Second (renamed)"}}])
    results.check("partial-replace m2 without relationships", status == 200, describe(status, reply))
    expect_aggregate(results, corelamo, "m2 keeps its edge", movie_count([BY_ACTOR_COUNTRY]),
                     {"IE": 2, "US": 2}, 3, measure="movies")
    restart(corelamo, results)
    expect_aggregate(results, corelamo, "after restart: same (rebuilt from documents)",
                     movie_count([BY_ACTOR_COUNTRY]), {"IE": 2, "US": 2}, 3, measure="movies")
    status, reply = corelamo.call("delete", ["p1"], method="DELETE")
    results.check("delete p1", status == 200, describe(status, reply))
    expect_aggregate(results, corelamo, "p1 is a placeholder: IE 2, m3 blank",
                     movie_count([BY_ACTOR_COUNTRY]), {"IE": 2, BLANK: 1}, 3, measure="movies")
    expect_aggregate(results, corelamo, "edge filter US now matches nothing",
                     movie_count([BY_ACTOR_COUNTRY], edge_filters=[{"path": ACTED_IN, "where": {"country": "US"}}]),
                     {}, 0, measure="movies")
    status, reply = corelamo.call("insert", [MOVIE_PEOPLE[0]])
    results.check("insert p1 again", status == 200, describe(status, reply))
    expect_aggregate(results, corelamo, "the placeholder connects again: IE 2, US 2",
                     movie_count([BY_ACTOR_COUNTRY]), {"IE": 2, "US": 2}, 3, measure="movies")
    status, reply = corelamo.call("replace", [dict(MOVIE_PEOPLE[0], country="LV")])
    results.check("replace p1 with country LV (a new DocId)", status == 200, describe(status, reply))
    expect_aggregate(results, corelamo, "labels come from the new version: IE 2, LV 2",
                     movie_count([BY_ACTOR_COUNTRY]), {"IE": 2, "LV": 2}, 3, measure="movies")
    corelamo.call("replace", [MOVIE_PEOPLE[0]])
    expect_aggregate(results, corelamo, "replace p1 back to US", movie_count([BY_ACTOR_COUNTRY]),
                     {"IE": 2, "US": 2}, 3, measure="movies")

    section("aggregate: explicit edges")
    status, reply = corelamo.call("graph/link", [
        {"from": "m3", "to": "p3", "type": "ACTED_IN", "props": {"role": "cameo"}},
        {"from": "m1", "to": "m1", "type": "ACTED_IN"},
        {"from": "m2", "to": "p9", "type": "ACTED_IN"},
    ])
    expect_status(results, "link: 2 linked, 1 failed (207)", status, reply, 207)
    results.check("the self-link failed with invalid_edge", failure_codes(reply) == [(1, "invalid_edge")],
                  describe(status, reply))
    expect_aggregate(results, corelamo, "m3 has p1 (embedded) and p3 (explicit): IE 3, US 2",
                     movie_count([BY_ACTOR_COUNTRY]), {"IE": 3, "US": 2}, 3, measure="movies")
    restart(corelamo, results)
    expect_aggregate(results, corelamo, "explicit edges survive restart (snapshot + WAL)",
                     movie_count([BY_ACTOR_COUNTRY]), {"IE": 3, "US": 2}, 3, measure="movies")
    status, reply = corelamo.call("partial-replace", [{"id": "m3", "patch": {"relationships": []}}])
    results.check("clear m3's embedded relationships", status == 200, describe(status, reply))
    expect_aggregate(results, corelamo, "explicit m3 -> p3 stays: IE 3, US 1",
                     movie_count([BY_ACTOR_COUNTRY]), {"IE": 3, "US": 1}, 3, measure="movies")
    status, reply = corelamo.call("graph/unlink", [{"from": "m1", "to": "p2", "type": "ACTED_IN"}])
    expect_status(results, "unlink can't remove an embedded edge (404)", status, reply, 404)
    results.check("...it's a not_found failure", failure_codes(reply) == [(0, "not_found")], describe(status, reply))
    status, reply = corelamo.call("graph/unlink", [{"from": "m3", "to": "p3", "type": "ACTED_IN"}] * 2)
    expect_status(results, "unlink m3 -> p3 twice: 1 unlinked, 1 not found (207)", status, reply, 207)
    expect_aggregate(results, corelamo, "m3 is blank again: IE 2, US 1, blank 1",
                     movie_count([BY_ACTOR_COUNTRY]), {"IE": 2, "US": 1, BLANK: 1}, 3, measure="movies")
    status, reply = corelamo.call("graph/link", [{"from": "m2", "to": "p1", "type": "ACTED_IN", "key": "role-a"},
                                                 {"from": "m2", "to": "p1", "type": "ACTED_IN", "key": "role-b"}])
    expect_status(results, "two parallel edges m2 -> p1 with different keys", status, reply, 200)
    expect_aggregate(results, corelamo, "m2 counts once under US: IE 2, US 2, blank 1",
                     movie_count([BY_ACTOR_COUNTRY]), {"IE": 2, "US": 2, BLANK: 1}, 3, measure="movies")
    status, reply = corelamo.call("graph/unlink", [{"from": "m2", "to": "p1", "type": "ACTED_IN", "key": "role-a"}])
    expect_status(results, "unlink only role-a", status, reply, 200)
    expect_aggregate(results, corelamo, "role-b still connects m2 to US",
                     movie_count([BY_ACTOR_COUNTRY]), {"IE": 2, "US": 2, BLANK: 1}, 3, measure="movies")
    restart(corelamo, results)
    expect_aggregate(results, corelamo, "after restart the unlinks stay unlinked (CHA-520)",
                     movie_count([BY_ACTOR_COUNTRY]), {"IE": 2, "US": 2, BLANK: 1}, 3, measure="movies")
    corelamo.call("graph/unlink", [{"from": "m2", "to": "p1", "type": "ACTED_IN", "key": "role-b"},
                                   {"from": "m2", "to": "p9", "type": "ACTED_IN"}])
    corelamo.call("partial-replace", [{"id": "m3", "patch": {"relationships": []}}])


def test_terms(corelamo, results, orders):
    section("terms on movies (CHA-515)")
    expect_aggregate(results, corelamo, "per genre: drama 2 (m1 once despite 'Drama' + 'drama'), action 1, blank 1",
                     movie_count([BY_GENRE]), {"drama": 2, "action": 1, BLANK: 1}, 3, measure="movies")
    expect_aggregate(results, corelamo, "size 1 keeps only drama; total still counts every movie",
                     movie_count([{"terms": {"field": "genre", "size": 1}}]), {"drama": 2, BLANK: 1}, 3, measure="movies")
    expect_aggregate(results, corelamo, "revenue sum per genre: drama 150, action 100, blank 10",
                     count_body(MOVIE_FILTER, [BY_GENRE], {"revenue": {"sum": "revenue"}}),
                     {"drama": 150, "action": 100, BLANK: 10}, 160, measure="revenue")
    expect_aggregate(results, corelamo, "genre x actor country (terms next to an edges level)",
                     movie_count([BY_GENRE, BY_ACTOR_COUNTRY]),
                     {("drama", "US"): 1, ("drama", "IE"): 2, ("action", "US"): 1, ("action", "IE"): 1,
                      (BLANK, BLANK): 1}, 3, measure="movies")
    expect_aggregate(results, corelamo, "terms with an edge filter: only movies with an IE actor",
                     movie_count([BY_GENRE], edge_filters=[{"path": ACTED_IN, "where": {"country": "IE"}}]),
                     {"drama": 2, "action": 1}, 2, measure="movies")

    section("terms requests that must be rejected")
    for name, group_by in (("terms on a field without $exact", [{"terms": {"field": "name"}}]),
                           ("terms on a number field", [{"terms": {"field": "revenue"}}]),
                           ("terms on a field not in the policy", [{"terms": {"field": "nope"}}]),
                           ("terms with size 0", [{"terms": {"field": "genre", "size": 0}}]),
                           ("terms with size above the limit", [{"terms": {"field": "genre", "size": 1_000_000}}])):
        status, reply = corelamo.call("aggregate", movie_count(group_by))
        expect_status(results, name, status, reply, 400)

    count_per_company = Counter(order["company"].lower() for order in orders)
    open_per_company = Counter(order["company"].lower() for order in orders if order["status"] == "open")
    status_counts = Counter(order["status"] for order in orders)
    check_companies(corelamo, results, count_per_company, open_per_company, status_counts, "in memory")
    section("terms after restart: values read back from disk")
    restart(corelamo, results)
    expect_aggregate(results, corelamo, "movies per genre: unchanged", movie_count([BY_GENRE]),
                     {"drama": 2, "action": 1, BLANK: 1}, 3, measure="movies")
    check_companies(corelamo, results, count_per_company, open_per_company, status_counts, "after restart")

    section("terms after delete")
    status, reply = corelamo.call("delete", ["m2"], method="DELETE")
    results.check("delete m2", status == 200, describe(status, reply))
    expect_aggregate(results, corelamo, "m2 gone: drama 1, action 1, blank 1", movie_count([BY_GENRE]),
                     {"drama": 1, "action": 1, BLANK: 1}, 2, measure="movies")
    status, reply = corelamo.call("delete", ["o0"], method="DELETE")
    results.check("delete o0 (an order of the biggest company)", status == 200, describe(status, reply))
    count_after_delete = Counter(count_per_company)
    count_after_delete["company 000"] -= 1
    expect_aggregate(results, corelamo, "company 000 is one smaller",
                     count_body(ORDER_FILTER, [{"terms": {"field": "company", "size": TOP_SIZE}}]),
                     dict(top_counts(count_after_delete, TOP_SIZE)), sum(count_after_delete.values()))


def check_companies(corelamo, results, count_per_company, open_per_company, status_counts, label):
    section(f"terms on {COMPANY_COUNT} companies ({label})")
    by_company = {"terms": {"field": "company", "size": TOP_SIZE}}
    expected_top = top_counts(count_per_company, TOP_SIZE)
    expect_aggregate(results, corelamo, f"top {TOP_SIZE} companies, upper-case spellings folded in",
                     count_body(ORDER_FILTER, [by_company]), dict(expected_top), sum(count_per_company.values()))
    status, reply = corelamo.call("aggregate", count_body(ORDER_FILTER, [by_company]))
    results.check("groups come back biggest first", ordered_keys(reply) == [name for name, _ in expected_top],
                  f"got {ordered_keys(reply)}")
    expect_aggregate(results, corelamo, "top companies among open orders only (filter applied in round 1)",
                     count_body({"kind": "order", "status": "open"}, [by_company]),
                     dict(top_counts(open_per_company, TOP_SIZE)), sum(open_per_company.values()))
    expect_aggregate(results, corelamo, f"size {COMPANY_COUNT}: every company, exact counts",
                     count_body(ORDER_FILTER, [{"terms": {"field": "company", "size": COMPANY_COUNT}}]),
                     dict(count_per_company), sum(count_per_company.values()))
    expected_pairs = Counter()
    for (company, count) in top_counts(count_per_company, 3):
        index = int(company.split()[-1])
        for number in range(sum(COMPANY_COUNT - j for j in range(index)),
                            sum(COMPANY_COUNT - j for j in range(index + 1))):
            expected_pairs[(company, "open" if number % 3 == 0 else "paid")] += 1
    expect_aggregate(results, corelamo, "two terms levels: top 3 companies x status",
                     count_body(ORDER_FILTER, [{"terms": {"field": "company", "size": 3}}, {"terms": {"field": "status"}}]),
                     dict(expected_pairs), sum(count_per_company.values()))
    expect_aggregate(results, corelamo, "terms on a case-sensitive field: open and paid",
                     count_body(ORDER_FILTER, [{"terms": {"field": "status"}}]), dict(status_counts),
                     sum(status_counts.values()))


# ═════════════════════════════ search with the graph (CHA-522) ═════════════════════════════
#
# Titles with "story": m1 m2 m3 m4 m7. Titles with "shark": m2 m3 m5 m6. Horror: m2 m5 m6.
#   a1 acted in m1, m2      a2 in m2, m3      a3 in m4, m5      a4 in m6, m7
#   SHARES_CAST (explicit): m1-m2, m2-m3, m4-m5, m6-m7

SEARCH_POLICY = {
    "document": {
        "id": {"$type": "id", "$searchable": True, "$exact": "case-sensitive"},
        "kind": {"$type": "text", "$exact": "case-insensitive"},
        "title": {"$type": "text"},
        "name": {"$type": "text", "$exact": "case-insensitive"},
        "genre": {"$type": "text", "$exact": "case-insensitive"},
        "year": {"$type": "int", "$searchable": True},
    }
}
SEARCH_ACTORS = [{"id": f"a{number}", "kind": "actor", "name": name}
                 for number, name in ((1, "Anna Berg"), (2, "Peter Kalns"), (3, "Ilze Ozola"), (4, "Janis Liepa"))]
SEARCH_MOVIES = [
    ("m1", "Toy Story", "Animation", ["a1"]),
    ("m2", "Story of a Shark", "Horror", ["a1", "a2"]),
    ("m3", "Shark Story", "Comedy", ["a2"]),
    ("m4", "A Story Untold", "Drama", ["a3"]),
    ("m5", "The Shark", "Horror", ["a3"]),
    ("m6", "Shark Night", "Horror", ["a4"]),
    ("m7", "Ocean Story", "Drama", ["a4"]),
]
SHARES_CAST = [("m1", "m2"), ("m2", "m3"), ("m4", "m5"), ("m6", "m7")]
STORY_MOVIES = {"m1", "m2", "m3", "m4", "m7"}
SHARK_MOVIES = {"m2", "m3", "m5", "m6"}
HORROR_MOVIES = {"m2", "m5", "m6"}


def setup_search(corelamo, results, shard_count):
    create_database(corelamo, results, shard_count, SEARCH_POLICY)
    movies = [{"id": movie_id, "kind": "movie", "title": title, "genre": genre, "year": 2000 + index,
               "relationships": [{"target": actor, "type": "ACTED_IN"} for actor in actors]}
              for index, (movie_id, title, genre, actors) in enumerate(SEARCH_MOVIES)]
    insert_in_batches(corelamo, results, "insert 4 actors and 7 movies", SEARCH_ACTORS + movies)
    status, reply = corelamo.call("graph/link", [{"from": a, "to": b, "type": "SHARES_CAST"} for a, b in SHARES_CAST])
    results.check("link 4 SHARES_CAST edges", status == 200, describe(status, reply))


def search(corelamo, body):
    body = {"search_fields": ["title"], "docs": 50, "return_fields": {"title": True}, **body}
    status, reply = corelamo.call("search", body)
    hits = reply.get("data") if isinstance(reply.get("data"), list) else []
    return status, reply, hits


def hit_ids(hits):
    return [hit.get("id") for hit in hits]


def wait_for_search(corelamo, body, expected_ids):
    deadline = time.time() + VISIBLE_WITHIN_SECONDS
    while True:
        status, reply, hits = search(corelamo, body)
        if (status == 200 and set(hit_ids(hits)) == expected_ids) or time.time() >= deadline:
            return status, reply, hits
        time.sleep(POLL_INTERVAL_SECONDS)


def graph_node_ids(reply):
    nodes = reply.get("graph_nodes")
    if isinstance(nodes, dict):
        return set(nodes)
    if isinstance(nodes, list):
        return {node.get("id") for node in nodes if isinstance(node, dict)}
    return set()


def test_search(corelamo, results):
    section("search with the graph (CHA-522)")
    status, reply, hits = wait_for_search(corelamo, {"query": "story"}, STORY_MOVIES)
    results.check("plain search 'story': 5 movies", status == 200 and set(hit_ids(hits)) == STORY_MOVIES,
                  f"{describe(status, reply)} ids {hit_ids(hits)}")

    a1_movies = {"from": ["a1"], "direction": "in", "types": ["ACTED_IN"]}
    status, reply, hits = search(corelamo, {"query": "story", "graph": {"restrict": a1_movies}})
    results.check("graph.restrict to a1's movies: only m1 and m2", status == 200 and set(hit_ids(hits)) == {"m1", "m2"},
                  f"{describe(status, reply)} ids {hit_ids(hits)}")
    status, reply, hits = search(corelamo, {"query": "story", "graph": {"restrict": {
        "from": ["m1"], "direction": "both", "types": ["SHARES_CAST"]}}})
    results.check("graph.restrict leaves out the start documents: from m1 gives only m2",
                  set(hit_ids(hits)) == {"m2"}, f"ids {hit_ids(hits)}")
    status, reply, hits = search(corelamo, {"query": "story", "graph": {"restrict": {
        "from": ["m1"], "direction": "both", "types": ["SHARES_CAST"], "max_depth": 2}}})
    results.check("graph.restrict with max_depth 2: m2 and m3", set(hit_ids(hits)) == {"m2", "m3"}, f"ids {hit_ids(hits)}")
    status, reply, hits = search(corelamo, {"query": "story", "filters": {"genre": "Horror"}, "graph": {"restrict": a1_movies}})
    results.check("graph.restrict together with filters: m2", set(hit_ids(hits)) == {"m2"}, f"ids {hit_ids(hits)}")
    status, reply, hits = search(corelamo, {"query": "story", "graph": {"restrict": dict(a1_movies, max_nodes=1)}})
    results.check("graph.restrict stopped at max_nodes: total_hits.more is true",
                  status == 200 and (reply.get("total_hits") or {}).get("more") is True and len(hits) <= 1,
                  f"{describe(status, reply)} total_hits {reply.get('total_hits')}")
    status, reply, hits = search(corelamo, {"query": "story", "graph": {"restrict": {"from": ["a4"], "types": ["NOPE"]}}})
    results.check("graph.restrict that reaches nothing: no hits", status == 200 and hits == [], describe(status, reply))

    status, reply, hits = search(corelamo, {"query": "shark", "boost": [{"where": {"genre": "Horror"}, "weight": 10}]})
    ids = hit_ids(hits)
    results.check("boost with where: all 4 shark movies still returned", set(ids) == SHARK_MOVIES, f"ids {ids}")
    results.check("boost with where: the 3 horror movies come first", set(ids[:3]) == HORROR_MOVIES, f"ids {ids}")
    status, reply, hits = search(corelamo, {"query": "story", "boost": [
        {"graph": {"from": ["m6"], "direction": "both", "types": ["SHARES_CAST"]}, "weight": 10}]})
    ids = hit_ids(hits)
    results.check("boost with graph: m7 (reached from m6) comes first, nothing removed",
                  ids[:1] == ["m7"] and set(ids) == STORY_MOVIES, f"ids {ids}")
    status, reply, hits = search(corelamo, {"query": "story", "boost": [{"where": {"genre": "Western"}, "weight": 5}]})
    results.check("a boost that matches nothing changes nothing", set(hit_ids(hits)) == STORY_MOVIES, f"ids {hit_ids(hits)}")

    status, reply, hits = search(corelamo, {"query": "toy", "graph": {"expand": {
        "types": ["ACTED_IN"], "max_per_hit": 5, "with_documents": True, "return_fields": {"name": True}}}})
    expanded = (hits[0].get("expanded") if hits else None) or []
    results.check("graph.expand: the hit gets its cast in 'expanded'",
                  status == 200 and hit_ids(hits) == ["m1"] and {node.get("id") for node in expanded} == {"a1"},
                  f"{describe(status, reply)} expanded {expanded}")
    results.check("graph.expand with_documents: graph_nodes holds the cast's documents",
                  "a1" in graph_node_ids(reply), f"graph_nodes {json.dumps(reply.get('graph_nodes'))[:300]}")
    status, reply, hits = search(corelamo, {"query": "shark", "graph": {"expand": {"types": ["ACTED_IN"], "max_per_hit": 1}}})
    results.check("graph.expand max_per_hit 1: at most one connected document per hit",
                  status == 200 and hits and all(len(hit.get("expanded") or []) <= 1 for hit in hits),
                  json.dumps([hit.get("expanded") for hit in hits])[:300])

    for name, body in (
        ("boost together with sort is rejected", {"query": "story", "sort": {"year": {"order": "desc"}},
                                                   "boost": [{"where": {"genre": "Horror"}}]}),
        ("a boost entry with both where and graph is rejected",
         {"query": "story", "boost": [{"where": {"genre": "Horror"}, "graph": {"from": ["m1"]}}]}),
        ("a boost entry with neither is rejected", {"query": "story", "boost": [{"weight": 2}]}),
        ("boost weight 0 is rejected", {"query": "story", "boost": [{"where": {"genre": "Horror"}, "weight": 0}]}),
        ("boost weight above 10 is rejected", {"query": "story", "boost": [{"where": {"genre": "Horror"}, "weight": 11}]}),
        ("more than 10 boosts are rejected", {"query": "story", "boost": [{"where": {"genre": "Horror"}}] * 11}),
        ("graph.restrict with max_depth above 5 is rejected",
         {"query": "story", "graph": {"restrict": {"from": ["a1"], "max_depth": 6}}}),
        ("graph.expand with max_depth above 3 is rejected",
         {"query": "story", "graph": {"expand": {"max_depth": 4}}}),
    ):
        status, reply, _ = search(corelamo, body)
        expect_status(results, name, status, reply, 400)
    results.skip("restrict/boost with a vector-only query is rejected", "needs a database with vectors")


# ═════════════════════════════ deleting a document with explicit edges ═════════════════════════════

DELETES_POLICY = {"document": {"id": {"$type": "id", "$searchable": True, "$exact": "case-sensitive"},
                               "kind": {"$type": "text", "$exact": "case-insensitive"}}}


def test_deletes(corelamo, results, shard_count):
    section("deleting a document with explicit edges")
    create_database(corelamo, results, shard_count, DELETES_POLICY)
    nodes = [{"id": node_id, "kind": "node"} for node_id in ("x", "y", "z")]
    nodes[2]["relationships"] = [{"target": "x", "type": "EMBEDS"}]  # z embeds an edge to x
    insert_in_batches(corelamo, results, "insert x, y, z (z embeds z -> x)", nodes)
    status, reply = corelamo.call("graph/link", [{"from": "x", "to": "y", "type": "LINKS"},
                                                 {"from": "z", "to": "x", "type": "LINKS"}])
    results.check("link x -> y and z -> x", status == 200, describe(status, reply))

    def has_edge(origin, target, relation_type):
        return any(edge["to"] == target for edge in edges_of(corelamo, origin, relation_types=[relation_type]))

    status, reply = corelamo.call("delete", ["x"], method="DELETE")
    results.check("delete x", status == 200, describe(status, reply))
    results.check("x's own explicit edge x -> y stays, from a placeholder", has_edge("x", "y", "LINKS"))
    results.check("the explicit edge z -> x stays, to a placeholder", has_edge("z", "x", "LINKS"))
    results.check("the edge z embeds (z -> x) stays", has_edge("z", "x", "EMBEDS"))
    status, reply = corelamo.call("graph/traverse", {"from": ["z"], "types": ["LINKS"], "max_depth": 2})
    reached = [node["id"] for node in (reply.get("data") or {}).get("reached") or []]
    results.check("a walk lists the placeholder x but doesn't go through it to y",
                  "x" in reached and "y" not in reached, str(reached))
    restart(corelamo, results)
    results.check("the edges to and from the placeholder survive a restart",
                  has_edge("x", "y", "LINKS") and has_edge("z", "x", "LINKS"))

    status, reply = corelamo.call("insert", [{"id": "x", "kind": "node"}])
    results.check("insert x again", status == 200, describe(status, reply))
    status, reply = corelamo.call("graph/traverse", {"from": ["z"], "types": ["LINKS"], "max_depth": 2})
    reached = [node["id"] for node in (reply.get("data") or {}).get("reached") or []]
    results.check("re-inserting the same id connects the explicit edges again: z -> x -> y",
                  reached[:3] == ["z", "x", "y"], str(reached))

    status, reply = corelamo.call("graph/unlink", [{"from": "x", "to": "y", "type": "LINKS"},
                                                   {"from": "z", "to": "x", "type": "LINKS"}])
    results.check("unlink removes a gone document's explicit edges", status == 200, describe(status, reply))
    results.check("...and they are gone", not has_edge("x", "y", "LINKS") and not has_edge("z", "x", "LINKS"))


# ═════════════════════════════ measures at extreme values (CHA-487) ═════════════════════════════
#
# Every value here sits on an edge: integers past 2^53 (where f64 stops being exact), i64::MIN and
# i64::MAX, floats at ±f64::MAX and next to 0, arrays out of order, with repeats or empty, documents
# with no value at all, groups with nothing to measure, and a sum that overflows f64. Integers
# past 2^53 are compared to f64 precision: the server reads every value as f64 for now.

I64_MIN = -(2 ** 63)
I64_MAX = 2 ** 63 - 1
F64_MAX = 1.7976931348623157e308
F64_TINY = 5e-324  # the smallest positive f64
ABOVE_2_53 = 2 ** 53 + 1  # the first integer f64 can't hold

MEASURES_POLICY = {
    "document": {
        "id": {"$type": "id", "$searchable": True, "$exact": "case-sensitive"},
        "kind": {"$type": "text", "$exact": "case-insensitive"},
        "group": {"$type": "text", "$exact": "case-sensitive"},
        "name": {"$type": "text"},
        "amount": {"$type": "int", "$searchable": True},
        "score": {"$type": "float", "$searchable": True},
        "tags": [{"$type": "int", "$searchable": True}],
        "released": {"$type": "date", "$format": "YYYY-MM-DD", "$searchable": True},
        "huge": {"$type": "float", "$searchable": True},
        # a struct array (count_rows counts its rows) with a number array inside each row
        "cast": [{"actor": {"$type": "text", "$exact": "case-sensitive"},
                  "ratings": [{"$type": "int", "$searchable": True}]}],
        # a second struct array: its rows must never be counted as cast rows
        "crew": [{"person": {"$type": "text", "$exact": "case-sensitive"}}],
        # a struct that is not an array: count_rows of it must be rejected
        "meta": {"source": {"$type": "text", "$exact": "case-sensitive"}},
    }
}
MEASURE_ITEMS = [
    {"id": "i1", "kind": "item", "group": "a", "name": "past 2^53", "amount": ABOVE_2_53, "score": 1.5,
     "tags": [3, 9, 1], "released": "1900-01-01"},
    {"id": "i2", "kind": "item", "group": "a", "name": "i64 min", "amount": I64_MIN, "score": F64_TINY,
     "tags": [], "released": "9999-12-31"},
    {"id": "i3", "kind": "item", "group": "b", "name": "i64 max", "amount": I64_MAX, "score": F64_MAX,
     "tags": [5], "released": "1970-01-01"},
    {"id": "i4", "kind": "item", "group": "b", "name": "zero", "amount": 0, "score": -F64_MAX,
     "tags": [-1_000_000_000_000, 1_000_000_000_000]},
    # nothing to measure: every measure of group c is empty
    {"id": "i5", "kind": "item", "group": "c", "name": "empty"},
    # no group: the blank group
    {"id": "i6", "kind": "item", "name": "repeats", "amount": 42, "score": -2.5, "tags": [7, 7, 7],
     "released": "2024-02-29"},
]
HUGE_ITEMS = [{"id": f"h{number}", "kind": "huge", "huge": F64_MAX} for number in range(3)]
ITEM_FILTER = {"kind": "item"}
SHOW_FILTER = {"kind": "show"}
BIG_CAST_SIZE = 1_000


def cast_of(size, with_ratings=False):
    return [{"actor": f"actor {number}", **({"ratings": [number, number + 1]} if with_ratings else {})}
            for number in range(size)]


SHOWS = [
    # s1: 3 cast rows, two with a ratings array inside (those inner rows are not cast rows)
    {"id": "s1", "kind": "show", "group": "a", "cast": cast_of(3, with_ratings=True),
     "crew": [{"person": "p1"}], "meta": {"source": "x"}},
    # s2: an empty cast array counts as missing
    {"id": "s2", "kind": "show", "group": "a", "cast": [], "crew": [{"person": "p2"}, {"person": "p3"}]},
    {"id": "s3", "kind": "show", "group": "b", "cast": cast_of(1)},
    # s4: no cast field at all
    {"id": "s4", "kind": "show", "group": "b", "crew": [{"person": "p4"}]},
    # s5: a big cast in the blank group
    {"id": "s5", "kind": "show", "cast": cast_of(BIG_CAST_SIZE)},
]
BY_GROUP = [{"terms": {"field": "group"}}]


def epoch_milliseconds(day):
    from datetime import date
    return (date.fromisoformat(day) - date(1970, 1, 1)).days * 86_400_000


def measure_reply(corelamo, measures, filters=ITEM_FILTER, group_by=BY_GROUP):
    status, reply = corelamo.call("aggregate", count_body(filters, group_by, measures))
    groups, total = groups_of(reply)
    return status, reply, groups, total


def exact(got, expected):
    """Equal with no rounding at all: Python compares an int and a float by their exact values."""
    return got == expected and (got is None) == (expected is None)


def test_measures(corelamo, results, shard_count):
    section("measures at extreme values (CHA-487)")
    create_database(corelamo, results, shard_count, MEASURES_POLICY)
    insert_in_batches(corelamo, results, f"insert {len(MEASURE_ITEMS)} items with edge-case values", MEASURE_ITEMS)
    insert_in_batches(corelamo, results, f"insert {len(HUGE_ITEMS)} items at f64::MAX", HUGE_ITEMS)
    expect_aggregate(results, corelamo, "all items indexed", count_body(ITEM_FILTER, BY_GROUP),
                     {"a": 2, "b": 2, "c": 1, BLANK: 1}, 6)

    def check(name, measures, expected_groups, expected_total, measure, compare=numbers_match, **query):
        status, reply, groups, total = measure_reply(corelamo, measures, **query)
        got = {key: values.get(measure) for key, values in groups.items()}
        matches = (status == 200 and got.keys() == expected_groups.keys()
                   and all(compare(got[key], expected_groups[key]) for key in expected_groups)
                   and compare(total.get(measure), expected_total))
        results.check(name, matches, f"expected {expected_groups} total {expected_total}, got {got} "
                                     f"total {total.get(measure)} ({describe(status, reply)})")

    section("min and max")
    check("min amount: i64::MIN in a, 0 in b, null in c, 42 in blank (to f64 precision)",
          {"x": {"min": "amount"}}, {"a": float(I64_MIN), "b": 0, "c": None, BLANK: 42}, float(I64_MIN), "x")
    check("max amount: 2^53+1 in a, i64::MAX in b (to f64 precision)",
          {"x": {"max": "amount"}}, {"a": float(ABOVE_2_53), "b": float(I64_MAX), "c": None, BLANK: 42},
          float(I64_MAX), "x")
    check("min amount is exactly i64::MIN in a and overall (a power of two, so f64 holds it)",
          {"x": {"min": "amount"}}, {"a": I64_MIN, "b": 0, "c": None, BLANK: 42}, I64_MIN, "x", exact)
    check("min score: f64 tiny positive in a, -f64::MAX in b",
          {"x": {"min": "score"}}, {"a": F64_TINY, "b": -F64_MAX, "c": None, BLANK: -2.5}, -F64_MAX, "x", exact)
    check("max score: f64::MAX in b, survives the merge across shards",
          {"x": {"max": "score"}}, {"a": 1.5, "b": F64_MAX, "c": None, BLANK: -2.5}, F64_MAX, "x", exact)
    check("min and max look at every array value, not the first: tags [3, 9, 1] -> min 1",
          {"x": {"min": "tags"}}, {"a": 1, "b": -1_000_000_000_000, "c": None, BLANK: 7}, -1_000_000_000_000, "x", exact)
    check("max over an unsorted array: 9 in a, 10^12 in b, repeats 7 in blank",
          {"x": {"max": "tags"}}, {"a": 9, "b": 1_000_000_000_000, "c": None, BLANK: 7}, 1_000_000_000_000, "x", exact)
    check("min and max of a date are epoch milliseconds, 1900 and 9999 included",
          {"x": {"min": "released"}},
          {"a": epoch_milliseconds("1900-01-01"), "b": 0, "c": None, BLANK: epoch_milliseconds("2024-02-29")},
          epoch_milliseconds("1900-01-01"), "x", exact)
    check("max date: 9999-12-31",
          {"x": {"max": "released"}},
          {"a": epoch_milliseconds("9999-12-31"), "b": 0, "c": None, BLANK: epoch_milliseconds("2024-02-29")},
          epoch_milliseconds("9999-12-31"), "x", exact)

    section("count_rows and count_missing")
    check("count_rows of tags: 3 + 0 in a, 1 + 2 in b, 0 in c, repeats count: 3 in blank",
          {"x": {"count_rows": "tags"}}, {"a": 3, "b": 3, "c": 0, BLANK: 3}, 9, "x", exact)
    check("count_missing of amount: only the empty item",
          {"x": {"count_missing": "amount"}}, {"a": 0, "b": 0, "c": 1, BLANK: 0}, 1, "x", exact)
    check("count_missing of tags: an empty array counts as missing",
          {"x": {"count_missing": "tags"}}, {"a": 1, "b": 0, "c": 1, BLANK: 0}, 2, "x", exact)
    check("count of released: documents with a date, per group",
          {"x": {"count": "released"}}, {"a": 2, "b": 1, "c": 0, BLANK: 1}, 4, "x", exact)

    section("sum and avg at the edges")
    check("compensated sum: 1.5 and -2.5 survive next to f64::MAX and -f64::MAX (total -1)",
          {"x": {"sum": "score"}}, {"a": 1.5 + F64_TINY, "b": 0.0, "c": None, BLANK: -2.5}, 1.5 + F64_TINY - 2.5, "x")
    check("sum of an array field uses its first value only (current design): 3 + 0 in a",
          {"x": {"sum": "tags"}}, {"a": 3, "b": 5 - 1_000_000_000_000, "c": None, BLANK: 7},
          3 + 5 - 1_000_000_000_000 + 7, "x")
    check("avg: null for the group with no values, total -0.2 (sum -1 over 5 scores) with the compensated sum",
          {"x": {"avg": "score"}}, {"a": (1.5 + F64_TINY) / 2, "b": 0.0, "c": None, BLANK: -2.5},
          (1.5 + F64_TINY - 2.5) / 5, "x")
    # wait until the huge items are visible: without this the request can run before they're indexed
    expect_aggregate(results, corelamo, "the 3 items at f64::MAX are indexed",
                     count_body({"kind": "huge"}, None, {"n": {"count": "*"}, "values": {"count": "huge"}}),
                     {}, len(HUGE_ITEMS), measure="values")
    status, reply = corelamo.call("aggregate", count_body({"kind": "huge"}, None,
                                                          {"sum": {"sum": "huge"}, "avg": {"avg": "huge"},
                                                           "max": {"max": "huge"}}))
    total = (reply.get("data") or {}).get("total") or {}
    results.check("a sum that overflows f64 (3 x f64::MAX) still answers with valid JSON",
                  status == 200 and "total" in (reply.get("data") or {}), describe(status, reply))
    results.check("...max is still exactly f64::MAX", exact(total.get("max"), F64_MAX), str(total))
    print(f"  [INFO] overflowing sum came back as {total.get('sum')!r}, avg as {total.get('avg')!r}")

    section("empty results and many measures at once")
    status, reply, groups, total = measure_reply(
        corelamo, {"n": {"count": "*"}, "low": {"min": "amount"}, "high": {"max": "score"},
                   "rows": {"count_rows": "tags"}, "missing": {"count_missing": "amount"}},
        filters={"kind": "nothing"}, group_by=None)
    results.check("a filter that matches nothing: count 0, min/max null, count_rows 0, count_missing 0",
                  status == 200 and total == {"n": 0, "low": None, "high": None, "rows": 0, "missing": 0},
                  f"{total} ({describe(status, reply)})")
    many = {f"m{number}": {kind: field} for number, (kind, field) in enumerate(
        [(kind, field) for kind in ("min", "max", "sum", "avg", "count", "count_rows", "count_missing")
         for field in ("amount", "score", "tags", "released")] * 2)}
    status, reply, groups, total = measure_reply(corelamo, many, group_by=None)
    results.check(f"{len(many)} measures in one request, every one answered",
                  status == 200 and set(total) == set(many), f"{len(total)} of {len(many)} ({describe(status, reply)})")
    restart(corelamo, results)
    check("after restart (values read from disk): min tags still 1 in a and -10^12 overall",
          {"x": {"min": "tags"}}, {"a": 1, "b": -1_000_000_000_000, "c": None, BLANK: 7}, -1_000_000_000_000, "x", exact)

    test_struct_array_measures(corelamo, results)

    section("measure requests that must be rejected")
    for name, measures in (
        ("min of a text field", {"x": {"min": "name"}}),
        ("max of a field not in the policy", {"x": {"max": "nope"}}),
        ("count_rows of a text field", {"x": {"count_rows": "group"}}),
        ("count_missing of a field not in the policy", {"x": {"count_missing": "nope"}}),
        ("min with a number instead of a field name", {"x": {"min": 5}}),
        ("an unknown measure", {"x": {"mode": "amount"}}),
        ("two measure kinds in one entry", {"x": {"min": "amount", "max": "amount"}}),
        ("percentile without percent", {"x": {"percentile": {"field": "amount"}}}),
        ("last with an unknown option", {"x": {"last": {"field": "amount", "by": "released", "order": "asc"}}}),
    ):
        status, reply = corelamo.call("aggregate", count_body(ITEM_FILTER, None, measures))
        expect_status(results, name, status, reply, 400)


def test_struct_array_measures(corelamo, results):
    """count_rows and count_missing on struct arrays (cast, crew): rows are counted per array field,
    from memory and from disk, after replace, delete and restart."""
    section("count_rows and count_missing on struct arrays")
    # one at a time, so a failure names the document shape that broke the shard
    for show in SHOWS:
        status, reply = corelamo.call("insert", [show])
        results.check(f"insert {show['id']} ({', '.join(key for key in show if key not in ('id', 'kind'))})",
                      status == 200, describe(status, reply))

    def expect(name, measure_spec, expected_groups, expected_total, filters=SHOW_FILTER, group_by=BY_GROUP):
        return expect_aggregate(results, corelamo, name, count_body(filters, group_by, {"x": measure_spec}),
                                expected_groups, expected_total, measure="x")

    def expect_cast_state(moment, cast_rows, cast_missing):
        expect(f"{moment}: count_rows of cast per group", {"count_rows": "cast"},
               cast_rows, sum(cast_rows.values()))
        expect(f"{moment}: count_missing of cast per group", {"count_missing": "cast"},
               cast_missing, sum(cast_missing.values()))

    expect("shows indexed: documents per group", {"count": "*"}, {"a": 2, "b": 2, BLANK: 1}, 5)
    expect_cast_state("fresh insert (memory)", {"a": 3, "b": 1, BLANK: BIG_CAST_SIZE}, {"a": 1, "b": 1, BLANK: 0})
    status, reply = corelamo.call("aggregate", count_body(SHOW_FILTER, BY_GROUP, {"x": {"count_rows": "cast/ratings"}}))
    groups, total = groups_of(reply)
    results.check("count_rows of a list inside a struct list: cast/ratings, 2 values in each of s1's 3 rows",
                  status == 200 and {key: values.get("x") for key, values in groups.items()}
                  == {"a": 6, "b": 0, BLANK: 0} and total.get("x") == 6, describe(status, reply))
    expect("count_missing of cast/ratings: s2 to s5 have none", {"count_missing": "cast/ratings"},
           {"a": 1, "b": 2, BLANK: 1}, 4)
    expect("count_rows of crew: never mixed with cast rows", {"count_rows": "crew"}, {"a": 3, "b": 1, BLANK: 0}, 4)
    expect("count_missing of crew: s3 and s5 have none", {"count_missing": "crew"}, {"a": 0, "b": 1, BLANK: 1}, 2)
    expect("count_rows of cast with no group_by", {"count_rows": "cast"}, {}, 3 + 1 + BIG_CAST_SIZE, group_by=None)
    expect("count_rows of cast with a filter on one group", {"count_rows": "cast"}, {"a": 3}, 3,
           filters={"kind": "show", "group": "a"})
    expect("count_rows of cast with a filter that matches nothing", {"count_rows": "cast"}, {}, 0,
           filters={"kind": "nothing"}, group_by=None)
    expect("count_rows of cast over items (no item has a cast)", {"count_rows": "cast"}, {}, 0,
           filters=ITEM_FILTER, group_by=None)

    status, reply, groups, total = measure_reply(
        corelamo, {"cast": {"count_rows": "cast"}, "crew": {"count_rows": "crew"},
                   "no_cast": {"count_missing": "cast"}, "n": {"count": "*"}}, filters=SHOW_FILTER)
    expected_together = {"a": {"cast": 3, "crew": 3, "no_cast": 1, "n": 2},
                         "b": {"cast": 1, "crew": 1, "no_cast": 1, "n": 2},
                         BLANK: {"cast": BIG_CAST_SIZE, "crew": 0, "no_cast": 0, "n": 1}}
    results.check("cast and crew rows, count_missing and count in one request",
                  status == 200 and groups == expected_together
                  and total == {"cast": 1004, "crew": 4, "no_cast": 2, "n": 5},
                  f"groups {groups} total {total} ({describe(status, reply)})")

    restart(corelamo, results)
    expect_cast_state("after restart (array rows read from disk)",
                      {"a": 3, "b": 1, BLANK: BIG_CAST_SIZE}, {"a": 1, "b": 1, BLANK: 0})
    expect("after restart: crew rows still separate", {"count_rows": "crew"}, {"a": 3, "b": 1, BLANK: 0}, 4)

    status, reply = corelamo.call("replace", [{"id": "s1", "kind": "show", "group": "a", "cast": cast_of(2)}])
    results.check("replace s1 with a 2-row cast and no crew", status == 200, describe(status, reply))
    expect_cast_state("after replace", {"a": 2, "b": 1, BLANK: BIG_CAST_SIZE}, {"a": 1, "b": 1, BLANK: 0})
    expect("after replace: s1's old crew row is gone", {"count_rows": "crew"}, {"a": 2, "b": 1, BLANK: 0}, 3)

    status, reply = corelamo.call("delete", ["s3"], method="DELETE")
    results.check("delete s3", status == 200, describe(status, reply))
    expect_cast_state("after delete", {"a": 2, "b": 0, BLANK: BIG_CAST_SIZE}, {"a": 1, "b": 1, BLANK: 0})

    restart(corelamo, results)
    expect_cast_state("after replace, delete and restart", {"a": 2, "b": 0, BLANK: BIG_CAST_SIZE},
                      {"a": 1, "b": 1, BLANK: 0})

    status, reply = corelamo.call("insert", [{"id": "s6", "kind": "show", "group": "b", "cast": cast_of(4)}])
    results.check("insert s6 (memory) next to rows on disk", status == 200, describe(status, reply))
    expect_cast_state("memory and disk together", {"a": 2, "b": 4, BLANK: BIG_CAST_SIZE},
                      {"a": 1, "b": 1, BLANK: 0})
    restart(corelamo, results)
    expect_cast_state("after the last restart", {"a": 2, "b": 4, BLANK: BIG_CAST_SIZE}, {"a": 1, "b": 1, BLANK: 0})

    section("struct-array measures that must be rejected")
    for name, measures in (
        ("min of a struct array", {"x": {"min": "cast"}}),
        ("max of a struct array", {"x": {"max": "cast"}}),
        ("sum of a struct array", {"x": {"sum": "cast"}}),
        ("avg of a struct array", {"x": {"avg": "cast"}}),
        ("count of a struct array", {"x": {"count": "cast"}}),
        ("count_rows of a struct that is not an array", {"x": {"count_rows": "meta"}}),
        ("count_missing of a struct that is not an array", {"x": {"count_missing": "meta"}}),
        ("count_rows of a text field inside a struct array", {"x": {"count_rows": "cast/actor"}}),
    ):
        status, reply = corelamo.call("aggregate", count_body(SHOW_FILTER, None, measures))
        expect_status(results, name, status, reply, 400)


# ═════════════════════════════ sales: measure filters (CHA-488) and planned features ═════════════════════════════
#
# Eight sales in three regions, sold by a Latvian or an Estonian seller (explicit SOLD_BY edges),
# two in 2024 so time comparisons have a year before. Every expected answer is worked out in Python
# from SALES, so changing the data changes the expectations with it.

SALES_POLICY = {
    "document": {
        "id": {"$type": "id", "$searchable": True, "$exact": "case-sensitive"},
        "kind": {"$type": "text", "$exact": "case-insensitive"},
        "region": {"$type": "text", "$exact": "case-sensitive"},
        "product": {"$type": "text", "$exact": "case-sensitive"},
        "customer": {"$type": "text", "$exact": "case-sensitive"},
        "country": {"$type": "text", "$exact": "case-sensitive"},
        "revenue": {"$type": "int", "$searchable": True},
        "cost": {"$type": "int", "$searchable": True},
        "amount": {"$type": "int", "$searchable": True},
        "day": {"$type": "date", "$format": "YYYY-MM-DD", "$searchable": True},
        # text without $exact: distinct_count of it must be rejected, like terms
        "note": {"$type": "text"},
    }
}
SELLERS = [{"id": "seller-lv", "kind": "seller", "country": "LV"},
           {"id": "seller-ee", "kind": "seller", "country": "EE"}]
#        id    region   product  customer revenue cost  day           seller
SALE_ROWS = [
    ("x1", "north", "apple", "c1", 100, 60, "2025-01-10", "seller-lv"),
    ("x2", "north", "apple", "c2", 200, 120, "2025-02-05", "seller-ee"),
    ("x3", "north", "pear", "c1", 50, 20, "2025-02-20", "seller-lv"),
    ("x4", "south", "apple", "c3", 300, 200, "2025-01-15", "seller-ee"),
    ("x5", "south", "pear", "c3", 80, 50, "2025-03-01", "seller-lv"),
    ("x6", "south", "plum", "c4", 40, None, "2025-03-10", None),  # no cost, no seller
    ("x7", "east", "plum", "c5", 10, 5, "2024-03-05", "seller-ee"),
    ("x8", "east", "apple", "c1", 150, 90, "2024-02-07", "seller-lv"),
]
SALES = []
for sale_id, region, product, customer, revenue, cost, day, seller in SALE_ROWS:
    sale = {"id": sale_id, "kind": "sale", "region": region, "product": product, "customer": customer,
            "revenue": revenue, "day": day, "seller": seller}
    if cost is not None:
        sale["cost"] = cost
    SALES.append(sale)
SALE_FILTER = {"kind": "sale"}
BY_REGION = [{"terms": {"field": "region"}}]
SOLD_BY = [{"type": "SOLD_BY"}]
# integers past 2^53 whose sum f64 can't hold exactly (i128 sums, CHA-487 follow-up)
BIG_AMOUNTS = [2 ** 53 + 1, 1, 2 ** 62, 2 ** 62]


def per_region(sales, value_of, combine):
    """{region: combine(values)} over every region, also the ones where no sale gives a value."""
    regions = {sale["region"] for sale in SALES}
    return {region: combine([value for sale in sales if sale["region"] == region
                             for value in [value_of(sale)] if value is not None]) for region in regions}


def total_or_none(values):
    return sum(values) if values else None


def setup_sales(corelamo, results, shard_count):
    create_database(corelamo, results, shard_count, SALES_POLICY)
    documents = [{key: value for key, value in sale.items() if key != "seller"} for sale in SALES]
    insert_in_batches(corelamo, results, f"insert {len(SELLERS)} sellers and {len(SALES)} sales", SELLERS + documents)
    edges = [{"from": sale["id"], "to": sale["seller"], "type": "SOLD_BY"} for sale in SALES if sale["seller"]]
    status, reply = corelamo.call("graph/link", edges)
    results.check(f"link {len(edges)} SOLD_BY edges", status == 200, describe(status, reply))
    expect_aggregate(results, corelamo, "sales indexed: north 3, south 3, east 2",
                     count_body(SALE_FILTER, BY_REGION), {"north": 3, "south": 3, "east": 2}, len(SALES))


def test_measure_filters(corelamo, results):
    section("measure filters: filter and edge_filters on one measure (CHA-488)")

    def sold_in(country):
        return lambda sale: sale["seller"] == f"seller-{country.lower()}"

    def expect_measure(name, measure, expected_groups, expected_total, filters=SALE_FILTER, group_by=BY_REGION):
        return expect_aggregate(results, corelamo, name, count_body(filters, group_by, {"x": measure}),
                                expected_groups, expected_total, measure="x")

    apples = [sale for sale in SALES if sale["product"] == "apple"]
    expect_measure("count * with filter product apple: every region still listed, east 1",
                   {"count": "*", "filter": {"product": "apple"}},
                   per_region(apples, lambda sale: 1, len), len(apples))
    expect_measure("sum of revenue with filter apple, per region",
                   {"sum": "revenue", "filter": {"product": "apple"}},
                   per_region(apples, lambda sale: sale["revenue"], total_or_none), sum(s["revenue"] for s in apples))
    plums = [sale for sale in SALES if sale["product"] == "plum"]
    expect_measure("a filter that matches nothing in north: count 0 there, the group stays",
                   {"count": "*", "filter": {"product": "plum"}},
                   per_region(plums, lambda sale: 1, len), len(plums))
    expect_measure("sum with a filter that matches nothing in north: null there",
                   {"sum": "revenue", "filter": {"product": "plum"}},
                   per_region(plums, lambda sale: sale["revenue"], total_or_none), sum(s["revenue"] for s in plums))
    expect_measure("count_missing of cost with filter plum: only the plum without a cost (south)",
                   {"count_missing": "cost", "filter": {"product": "plum"}},
                   per_region(plums, lambda sale: 1 if "cost" not in sale else None, len), 1)
    expect_measure("avg and min follow the filter too: min revenue of apples",
                   {"min": "revenue", "filter": {"product": "apple"}},
                   per_region(apples, lambda sale: sale["revenue"], lambda values: min(values) if values else None),
                   min(s["revenue"] for s in apples))

    latvian = [sale for sale in SALES if sold_in("LV")(sale)]
    lv_edge_filter = [{"path": SOLD_BY, "where": {"country": "LV"}}]
    expect_measure("edge_filters on a measure: sales by a Latvian seller, per region",
                   {"count": "*", "edge_filters": lv_edge_filter},
                   per_region(latvian, lambda sale: 1, len), len(latvian))
    latvian_apples = [sale for sale in latvian if sale["product"] == "apple"]
    expect_measure("filter and edge_filters together: Latvian apples",
                   {"sum": "revenue", "filter": {"product": "apple"}, "edge_filters": lv_edge_filter},
                   per_region(latvian_apples, lambda sale: sale["revenue"], total_or_none),
                   sum(s["revenue"] for s in latvian_apples))
    expect_aggregate(results, corelamo, "a measure edge filter doesn't drop documents: plain count next to it is 8",
                     count_body(SALE_FILTER, BY_REGION, {"all": {"count": "*"},
                                                         "lv": {"count": "*", "edge_filters": lv_edge_filter}}),
                     {"north": 3, "south": 3, "east": 2}, len(SALES), measure="all")
    estonian = [sale for sale in SALES if sold_in("EE")(sale)]
    expect_aggregate(results, corelamo,
                     "a request edge filter (EE) and a measure edge filter (LV) on the same path: nothing passes both",
                     count_body(SALE_FILTER, BY_REGION, {"x": {"count": "*", "edge_filters": lv_edge_filter}},
                                edge_filters=[{"path": SOLD_BY, "where": {"country": "EE"}}]),
                     {region: 0 for region in {sale["region"] for sale in estonian}}, 0, measure="x")
    expect_aggregate(results, corelamo, "a measure filter never widens: request north, measure filter south -> 0",
                     count_body({"kind": "sale", "region": "north"}, None,
                                {"x": {"count": "*", "filter": {"region": "south"}}}), {}, 0, measure="x")

    status, reply = corelamo.call("aggregate", count_body(SALE_FILTER, BY_REGION, {
        "first": {"sum": "revenue", "filter": {"product": "apple"}},
        "second": {"sum": "revenue", "filter": {"product": "apple"}},
        "pears": {"sum": "revenue", "filter": {"product": "pear"}},
        "plain": {"sum": "revenue"}}))
    groups, total = groups_of(reply)
    results.check("the same filter on two measures (computed once): both answer the same, other filters unaffected",
                  status == 200 and all(values.get("first") == values.get("second") for values in groups.values())
                  and total.get("first") == sum(s["revenue"] for s in apples)
                  and total.get("pears") == sum(s["revenue"] for s in SALES if s["product"] == "pear")
                  and total.get("plain") == sum(s["revenue"] for s in SALES),
                  f"groups {groups} total {total} ({describe(status, reply)})")

    expect_aggregate(results, corelamo, "measure filter with two group_by levels: region x product, apples only",
                     count_body(SALE_FILTER, BY_REGION + [{"terms": {"field": "product"}}],
                                {"x": {"count": "*", "filter": {"product": "apple"}}}),
                     {pair: sum(1 for sale in apples if (sale["region"], sale["product"]) == pair)
                      for pair in {(sale["region"], sale["product"]) for sale in SALES}}, len(apples), measure="x")
    expect_aggregate(results, corelamo, "measure filter next to restrict: sales of seller-lv, apples among them",
                     count_body(SALE_FILTER, None, {"x": {"count": "*", "filter": {"product": "apple"}}},
                                restrict={"from": ["seller-lv"], "direction": "in", "types": ["SOLD_BY"]}),
                     {}, len(latvian_apples), measure="x")

    restart(corelamo, results)
    expect_measure("after restart: Latvian apples again",
                   {"sum": "revenue", "filter": {"product": "apple"}, "edge_filters": lv_edge_filter},
                   per_region(latvian_apples, lambda sale: sale["revenue"], total_or_none),
                   sum(s["revenue"] for s in latvian_apples))

    section("measure filters that must be rejected")
    for name, measure in (
        ("an empty filter", {"count": "*", "filter": {}}),
        ("filter that is not an object", {"count": "*", "filter": "apple"}),
        ("a typo next to the kind", {"count": "*", "filtr": {"product": "apple"}}),
        ("two kinds and a filter", {"min": "revenue", "max": "revenue", "filter": {"product": "apple"}}),
        ("only a filter, no kind", {"filter": {"product": "apple"}}),
        ("the same path twice in one measure", {"count": "*", "edge_filters": [
            {"path": SOLD_BY, "where": {"country": "LV"}}, {"path": SOLD_BY, "where": {"country": "EE"}}]}),
        ("an edge filter path of 4 steps", {"count": "*", "edge_filters": [{"path": SOLD_BY * 4, "where": {"country": "LV"}}]}),
        ("an edge filter with no type", {"count": "*", "edge_filters": [{"path": [{"type": ""}], "where": {"country": "LV"}}]}),
        ("edge_filters with an unknown key", {"count": "*", "edge_filters": [{"path": SOLD_BY, "where": {"country": "LV"}, "x": 1}]}),
    ):
        status, reply = corelamo.call("aggregate", count_body(SALE_FILTER, None, {"x": measure}))
        expect_status(results, name, status, reply, 400)
    # an unknown field is PathNotIndexed: the same answer as in the request's own filters
    status, reply = corelamo.call("aggregate", count_body(SALE_FILTER, None, {"x": {"count": "*", "filter": {"nope": "x"}}}))
    _, request_reply = corelamo.call("aggregate", count_body({"kind": "sale", "nope": "x"}))
    results.check("filter on a field not in the policy: rejected like the same field in the request's filters",
                  400 <= status < 500 and reply.get("title") == request_reply.get("title"), describe(status, reply))


def test_distinct_count(corelamo, results):
    section("distinct_count (CHA-493)")

    def expect_distinct(name, argument, expected_groups, expected_total, filters=SALE_FILTER, group_by=BY_REGION,
                        **measure_options):
        measure = {"distinct_count": argument, **measure_options}
        return expect_aggregate(results, corelamo, name, count_body(filters, group_by, {"x": measure}),
                                expected_groups, expected_total, measure="x")

    def distinct_per_region(sales, value_of):
        return per_region(sales, value_of, lambda values: len(set(values)))

    def sellers_of(sales, existing_sellers):
        return lambda sale: sale["seller"] if sale["seller"] in existing_sellers else None

    every_seller = {seller["id"] for seller in SELLERS}
    expect_distinct("customers per region; the total counts c1 once, not once per region", "customer",
                    distinct_per_region(SALES, lambda sale: sale["customer"]),
                    len({sale["customer"] for sale in SALES}))
    apples = [sale for sale in SALES if sale["product"] == "apple"]
    expect_distinct("with a measure filter: customers who bought apples", "customer",
                    distinct_per_region(apples, lambda sale: sale["customer"]),
                    len({sale["customer"] for sale in apples}), filter={"product": "apple"})
    expect_distinct("of a number field: different revenues per region", "revenue",
                    distinct_per_region(SALES, lambda sale: sale["revenue"]), len({sale["revenue"] for sale in SALES}))
    expect_distinct("of a date field: different days per region", "day",
                    distinct_per_region(SALES, lambda sale: sale["day"]), len({sale["day"] for sale in SALES}))
    expect_distinct("of a date field with no group_by: different days overall", "day", {},
                    len({sale["day"] for sale in SALES}), group_by=None)
    expect_distinct("connected documents: sellers per region through SOLD_BY (x6 has none)", {"path": SOLD_BY},
                    distinct_per_region(SALES, sellers_of(SALES, every_seller)), len(every_seller))
    expect_distinct("connected documents with direction in: sales per seller is a distinct count of sales",
                    {"path": [{"type": "SOLD_BY", "direction": "in"}]},
                    {}, sum(1 for sale in SALES if sale["seller"]), filters={"kind": "seller"}, group_by=None)
    expect_distinct("no group_by and a filter that matches nothing: 0", "customer", {}, 0,
                    filters={"kind": "nothing"}, group_by=None)

    status, reply = corelamo.call("aggregate", count_body(SALE_FILTER, [{"terms": {"field": "region", "order": {
        "by": "measure", "measure": "customers", "direction": "asc"}}}],
        {"customers": {"distinct_count": "customer"}, "sales": {"count": "*"}}))
    groups, total = groups_of(reply)
    results.check("next to other measures, and usable in order by measure",
                  status == 200 and {key: values.get("customers") for key, values in groups.items()}
                  == distinct_per_region(SALES, lambda sale: sale["customer"]) and total.get("sales") == len(SALES),
                  describe(status, reply))

    status, reply = corelamo.call("delete", ["seller-ee"], method="DELETE")
    results.check("delete seller-ee (its sales now point at a placeholder)", status == 200, describe(status, reply))
    expect_distinct("a placeholder target is not counted: only seller-lv is left", {"path": SOLD_BY},
                    distinct_per_region(SALES, sellers_of(SALES, {"seller-lv"})), 1)
    status, reply = corelamo.call("insert", [seller for seller in SELLERS if seller["id"] == "seller-ee"])
    results.check("insert seller-ee again", status == 200, describe(status, reply))
    expect_distinct("the placeholder connects again: both sellers", {"path": SOLD_BY},
                    distinct_per_region(SALES, sellers_of(SALES, every_seller)), len(every_seller))

    restart(corelamo, results)
    expect_distinct("after restart (values read from disk): customers per region", "customer",
                    distinct_per_region(SALES, lambda sale: sale["customer"]),
                    len({sale["customer"] for sale in SALES}))

    section("distinct_count requests that must be rejected")
    for name, argument in (
        ("a text field without $exact", "note"),
        ("a field not in the policy", "nope"),
        ("an empty path", {"path": []}),
        ("a path of 4 steps", {"path": SOLD_BY * 4}),
        ("a path step with no type", {"path": [{"type": ""}]}),
        ("an unknown key next to path", {"path": SOLD_BY, "field": "id"}),
        ("a number instead of a field", 5),
    ):
        status, reply = corelamo.call("aggregate", count_body(SALE_FILTER, None, {"x": {"distinct_count": argument}}))
        results.check(f"distinct_count rejected: {name}", 400 <= status < 500, describe(status, reply))


def test_shaping(corelamo, results):
    section("shaping the groups: order, min_count, other, fill_empty (CHA-490)")
    revenue_by_region = per_region(SALES, lambda sale: sale["revenue"], sum)
    product_counts = Counter(sale["product"] for sale in SALES)
    product_revenue = Counter()
    for sale in SALES:
        product_revenue[sale["product"]] += sale["revenue"]

    def keys_in_order(body):
        status, reply = corelamo.call("aggregate", body)
        return status, reply, ordered_keys(reply)

    def by_measure(direction=None):
        order = {"by": "measure", "measure": "revenue"}
        if direction:
            order["direction"] = direction
        return count_body(SALE_FILTER, [{"terms": {"field": "region", "order": order}}], {"revenue": {"sum": "revenue"}})

    for name, body, expected in (
        ("order by measure, default desc: south, north, east", by_measure(),
         sorted(revenue_by_region, key=revenue_by_region.get, reverse=True)),
        ("order by measure asc: east, north, south", by_measure("asc"),
         sorted(revenue_by_region, key=revenue_by_region.get)),
        ("order by key (default asc)", count_body(SALE_FILTER, [{"terms": {"field": "region", "order": {"by": "key"}}}]),
         sorted(revenue_by_region)),
        ("order by key desc", count_body(SALE_FILTER, [{"terms": {"field": "region", "order": {"by": "key", "direction": "desc"}}}]),
         sorted(revenue_by_region, reverse=True)),
        ("order by count asc, equal counts by value: pear, plum, apple",
         count_body(SALE_FILTER, [{"terms": {"field": "product", "order": {"by": "count", "direction": "asc"}}}]),
         sorted(product_counts, key=lambda product: (product_counts[product], product))),
    ):
        status, reply, keys = keys_in_order(body)
        results.check(name, status == 200 and keys == expected, f"expected {expected}, got {keys} ({describe(status, reply)})")

    status, reply, keys = keys_in_order(count_body(SALE_FILTER, [{"terms": {"field": "product", "size": 1, "order": {
        "by": "measure", "measure": "revenue", "direction": "asc"}}}], {"revenue": {"sum": "revenue"}}))
    smallest = min(product_revenue, key=product_revenue.get)
    results.check(f"size 1 cuts by the order, not by count: {smallest} (least revenue)",
                  status == 200 and keys == [smallest], f"got {keys} ({describe(status, reply)})")

    expect_aggregate(results, corelamo, "min_count 3: only apple; total still every sale",
                     count_body(SALE_FILTER, [{"terms": {"field": "product", "min_count": 3}}]),
                     {product: count for product, count in product_counts.items() if count >= 3}, len(SALES))
    kept = max(product_counts, key=lambda product: (product_counts[product], product))
    expect_aggregate(results, corelamo, "size 1 + other: apple and Other (the rest folded in)",
                     count_body(SALE_FILTER, [{"terms": {"field": "product", "size": 1, "other": True}}]),
                     {kept: product_counts[kept], "Other": len(SALES) - product_counts[kept]}, len(SALES))
    status, reply = corelamo.call("aggregate", count_body(SALE_FILTER, [{"terms": {"field": "product", "size": 1, "other": True}}],
                                                          {"revenue": {"sum": "revenue"}, "low": {"min": "revenue"}}))
    groups, _ = groups_of(reply)
    rest = [sale for sale in SALES if sale["product"] != kept]
    results.check("Other's sum and min are exact (merged accumulators)",
                  status == 200 and (groups.get("Other") or {}).get("revenue") == sum(s["revenue"] for s in rest)
                  and (groups.get("Other") or {}).get("low") == min(s["revenue"] for s in rest), describe(status, reply))
    results.check("Other comes after the kept groups", ordered_keys(reply)[-1:] == ["Other"], str(ordered_keys(reply)))
    expect_aggregate(results, corelamo, "min_count 3 + other: labels under min_count go into Other",
                     count_body(SALE_FILTER, [{"terms": {"field": "product", "min_count": 3, "other": True}}]),
                     {"apple": product_counts["apple"], "Other": len(SALES) - product_counts["apple"]}, len(SALES))
    expect_aggregate(results, corelamo, "other with nothing outside the top: no Other group",
                     count_body(SALE_FILTER, [{"terms": {"field": "product", "size": 10, "other": True}}]),
                     dict(product_counts), len(SALES))

    by_seller_country = {"edges": {"path": SOLD_BY, "field": "country"}}
    seller_country = {"seller-lv": "LV", "seller-ee": "EE"}
    sales_per_country = Counter(seller_country.get(sale["seller"]) for sale in SALES)
    status, reply, keys = keys_in_order(count_body(SALE_FILTER, [dict(by_seller_country, edges=dict(
        by_seller_country["edges"], order={"by": "key", "direction": "desc"}))]))
    results.check("edges order by key desc: LV, EE, then blank", status == 200 and keys == ["LV", "EE", None],
                  f"got {keys} ({describe(status, reply)})")
    expect_aggregate(results, corelamo, "edges min_count 4: LV only, blank kept",
                     count_body(SALE_FILTER, [dict(by_seller_country, edges=dict(by_seller_country["edges"], min_count=4))]),
                     {"LV": sales_per_country["LV"], BLANK: sales_per_country[None]}, len(SALES))

    months_spanned = 14  # 2024-02 .. 2025-03
    months_with_sales = len({sale["day"][:7] for sale in SALES})
    status, reply = corelamo.call("aggregate", count_body(
        SALE_FILTER, [{"date_histogram": {"field": "day", "interval": "month", "fill_empty": True}}],
        {"count": {"count": "*"}, "revenue": {"sum": "revenue"}}))
    groups, total = groups_of(reply)
    empty = [values for values in groups.values() if values.get("count") == 0]
    results.check(f"fill_empty by month: {months_spanned} months, {months_spanned - months_with_sales} of them empty",
                  status == 200 and len(groups) == months_spanned and len(empty) == months_spanned - months_with_sales,
                  f"{len(groups)} groups, {len(empty)} empty ({describe(status, reply)})")
    results.check("filled months: count 0 and sum null", all(values.get("revenue") is None for values in empty), str(empty[:2]))
    results.check("filled months come in time order", ordered_keys(reply) == sorted(ordered_keys(reply)), str(ordered_keys(reply)))
    status, reply = corelamo.call("aggregate", count_body(
        SALE_FILTER, [{"date_histogram": {"field": "day", "interval": "month", "fill_empty": True}}] + BY_REGION))
    groups, total = groups_of(reply)
    results.check(f"fill_empty with two levels: every month for each of the 3 regions ({months_spanned * 3} groups)",
                  status == 200 and len(groups) == months_spanned * 3 and total.get("count") == len(SALES),
                  f"{len(groups)} groups ({describe(status, reply)})")
    buckets = Counter((sale["revenue"] // 50) * 50 for sale in SALES)
    status, reply = corelamo.call("aggregate", count_body(
        SALE_FILTER, [{"histogram": {"field": "revenue", "interval": 50, "fill_empty": True}}]))
    groups, _ = groups_of(reply)
    got = {float(key): values.get("count") for key, values in groups.items() if key is not None}
    expected = {float(bucket): buckets.get(bucket, 0) for bucket in range(0, max(buckets) + 1, 50)}
    results.check("fill_empty on a histogram: the empty 250 bucket is there with count 0",
                  status == 200 and got == expected, f"expected {expected}, got {got} ({describe(status, reply)})")
    south_months = Counter(sale["day"][:7] for sale in SALES if sale["region"] == "south")
    expect_aggregate(results, corelamo,
                     "fill_empty only spans the filtered documents: south is 2025-01 to 2025-03, February empty",
                     count_body({"kind": "sale", "region": "south"},
                                [{"date_histogram": {"field": "day", "interval": "month", "fill_empty": True}}]),
                     {"2025-01": south_months["2025-01"], "2025-02": 0, "2025-03": south_months["2025-03"]},
                     sum(south_months.values()))

    section("shaping requests that must be rejected")
    region_level = {"field": "region"}
    for name, level in (
        ("order by a measure that doesn't exist", {"terms": dict(region_level, order={"by": "measure", "measure": "nope"})}),
        ("order by measure without measure", {"terms": dict(region_level, order={"by": "measure"})}),
        ("order by an unknown kind", {"terms": dict(region_level, order={"by": "size"})}),
        ("order with direction up", {"terms": dict(region_level, order={"by": "count", "direction": "up"})}),
        ("order by count with a measure key", {"terms": dict(region_level, order={"by": "count", "measure": "x"})}),
        ("order in the old one-key shape", {"terms": dict(region_level, order={"count": "desc"})}),
        ("fill_empty on terms", {"terms": dict(region_level, fill_empty=True)}),
        ("other on edges", {"edges": {"path": SOLD_BY, "field": "country", "other": True}}),
        ("order on a histogram", {"histogram": {"field": "revenue", "interval": 50, "order": {"by": "key"}}}),
        ("a typo on a level", {"terms": dict(region_level, ordr={"by": "key"})}),
        ("min_count below 0", {"terms": dict(region_level, min_count=-1)}),
    ):
        status, reply = corelamo.call("aggregate", count_body(SALE_FILTER, [level]))
        expect_status(results, name, status, reply, 400)


def test_first_last_and_date_range(corelamo, results):
    section("first / last (CHA-495)")

    def pick(sales, value_key, pick_last):
        rows = sorted((sale for sale in sales if sale.get(value_key) is not None),
                      key=lambda sale: (sale["day"], sale[value_key]))
        if not rows:
            return None
        return rows[-1 if pick_last else 0][value_key]

    def expected_per_region(sales, value_key, pick_last):
        regions = {sale["region"] for sale in SALES}
        return {region: pick([sale for sale in sales if sale["region"] == region], value_key, pick_last)
                for region in regions}

    def expect_ordered(name, kind, value_key, sales=SALES, **measure_options):
        measure = {kind: {"field": value_key, "by": "day"}, **measure_options}
        pick_last = kind == "last"
        return expect_aggregate(results, corelamo, name, count_body(SALE_FILTER, BY_REGION, {"x": measure}),
                                expected_per_region(sales, value_key, pick_last), pick(sales, value_key, pick_last),
                                measure="x")

    expect_ordered("first revenue by day, per region and overall (2024-02-07: 150)", "first", "revenue")
    expect_ordered("last revenue by day, per region and overall (2025-03-10: 40)", "last", "revenue")
    expect_ordered("a sale without the value is skipped: last cost in south is x5's (x6 has none)", "last", "cost")
    apples = [sale for sale in SALES if sale["product"] == "apple"]
    expect_ordered("with a measure filter: the last apple sale's revenue", "last", "revenue", apples,
                   filter={"product": "apple"})
    plums = [sale for sale in SALES if sale["product"] == "plum"]
    expect_ordered("a filter that matches nothing in north: null there", "first", "revenue", plums,
                   filter={"product": "plum"})
    cheapest = min(SALES, key=lambda sale: sale["revenue"])
    expect_aggregate(results, corelamo, "a date as the value: the day of the smallest revenue, in epoch milliseconds",
                     count_body(SALE_FILTER, None, {"x": {"first": {"field": "day", "by": "revenue"}}}),
                     {}, epoch_milliseconds(cheapest["day"]), measure="x")
    status, reply = corelamo.call("aggregate", count_body(SALE_FILTER, BY_REGION, {
        "opening": {"first": {"field": "revenue", "by": "day"}}, "closing": {"last": {"field": "revenue", "by": "day"}},
        "sales": {"count": "*"}, "revenue": {"sum": "revenue"}}))
    groups, total = groups_of(reply)
    results.check("first, last and other measures in one request",
                  status == 200 and {key: values.get("opening") for key, values in groups.items()}
                  == expected_per_region(SALES, "revenue", False)
                  and {key: values.get("closing") for key, values in groups.items()}
                  == expected_per_region(SALES, "revenue", True)
                  and total.get("sales") == len(SALES), describe(status, reply))
    restart(corelamo, results)
    expect_ordered("after restart (values read from disk): last revenue by day", "last", "revenue")

    section("first / last requests that must be rejected")
    for name, measure in (
        ("first of a text field", {"first": {"field": "customer", "by": "day"}}),
        ("last by a text field", {"last": {"field": "revenue", "by": "customer"}}),
        ("first without by", {"first": {"field": "revenue"}}),
        ("last of a field not in the policy", {"last": {"field": "nope", "by": "day"}}),
        ("first written as a plain field name", {"first": "revenue"}),
    ):
        status, reply = corelamo.call("aggregate", count_body(SALE_FILTER, None, {"x": measure}))
        expect_status(results, name, status, reply, 400)

    section("date_range (CHA-514)")
    before = [sale for sale in SALES if sale["day"] < "2025-01-01"]
    first_quarter = [sale for sale in SALES if "2025-01-01" <= sale["day"] < "2025-04-01"]
    expect_aggregate(results, corelamo, "before 2025 and from 2025, with labels",
                     count_body(SALE_FILTER, [{"date_range": {"field": "day", "ranges": [
                         {"to": "2025-01-01", "label": "before"}, {"from": "2025-01-01", "label": "after"}]}}]),
                     {"before": len(before), "after": len(SALES) - len(before)}, len(SALES))
    expect_aggregate(results, corelamo, "default labels show the dates: *..2025-01-01 and 2025-01-01..2025-04-01",
                     count_body(SALE_FILTER, [{"date_range": {"field": "day", "ranges": [
                         {"to": "2025-01-01"}, {"from": "2025-01-01", "to": "2025-04-01"}]}}]),
                     {"*..2025-01-01": len(before), "2025-01-01..2025-04-01": len(first_quarter)}, len(SALES))
    expect_aggregate(results, corelamo,
                     "'from' is included and 'to' is not: 2025-01-10..2025-01-15 holds x1 but not x4; the rest is blank",
                     count_body(SALE_FILTER, [{"date_range": {"field": "day", "ranges": [
                         {"from": "2025-01-10", "to": "2025-01-15", "label": "mid january"}]}}]),
                     {"mid january": 1, BLANK: len(SALES) - 1}, len(SALES))
    status, reply = corelamo.call("aggregate", count_body(SALE_FILTER, [{"date_range": {"field": "day", "ranges": [
        {"to": "2025-01-01", "label": "before"}, {"from": "2025-01-01", "label": "after"}]}}],
        {"revenue": {"sum": "revenue"}}))
    groups, _ = groups_of(reply)
    results.check("sum of revenue per date range",
                  status == 200 and (groups.get("before") or {}).get("revenue") == sum(s["revenue"] for s in before)
                  and (groups.get("after") or {}).get("revenue")
                  == sum(s["revenue"] for s in SALES if s["day"] >= "2025-01-01"), describe(status, reply))
    expect_aggregate(results, corelamo, "date_range next to a terms level: region x before/after",
                     count_body(SALE_FILTER, [{"date_range": {"field": "day", "ranges": [
                         {"to": "2025-01-01", "label": "before"}, {"from": "2025-01-01", "label": "after"}]}}] + BY_REGION),
                     dict(Counter(("before" if sale["day"] < "2025-01-01" else "after", sale["region"]) for sale in SALES)),
                     len(SALES))

    section("date_range requests that must be rejected")
    for name, level in (
        ("date_range on a number field", {"field": "revenue", "ranges": [{"to": "2025-01-01"}]}),
        ("a date that doesn't exist", {"field": "day", "ranges": [{"to": "2025-13-01"}]}),
        ("a date in the wrong format", {"field": "day", "ranges": [{"to": "01.01.2025"}]}),
        ("from after to", {"field": "day", "ranges": [{"from": "2025-02-01", "to": "2025-01-01"}]}),
        ("a range with neither from nor to", {"field": "day", "ranges": [{"label": "all"}]}),
        ("no ranges", {"field": "day", "ranges": []}),
        ("an unknown key in a range", {"field": "day", "ranges": [{"to": "2025-01-01", "until": "x"}]}),
    ):
        status, reply = corelamo.call("aggregate", count_body(SALE_FILTER, [{"date_range": level}]))
        expect_status(results, name, status, reply, 400)


def test_auto_levels(corelamo, results):
    section("auto_histogram and auto_date_histogram (CHA-514)")

    def ask_level(level, filters=SALE_FILTER, extra_levels=()):
        status, reply = corelamo.call("aggregate", count_body(filters, [level, *extra_levels]))
        groups, total = groups_of(reply)
        return status, reply, groups, total, (reply.get("data") or {}).get("intervals")

    def check_level(name, level, expected_groups, expected_intervals, filters=SALE_FILTER):
        status, reply, groups, total, intervals = ask_level(level, filters)
        got = {key: values.get("count") for key, values in groups.items()}
        results.check(name, status == 200 and got == expected_groups and intervals == expected_intervals,
                      f"expected {expected_groups} intervals {expected_intervals}, got {got} intervals {intervals} "
                      f"({describe(status, reply)})")

    revenue_buckets = Counter(str(sale["revenue"] // 100 * 100) for sale in SALES)
    check_level("auto_histogram, 4 buckets: interval 100 (10..300), every sale counted",
                {"auto_histogram": {"field": "revenue", "buckets": 4}}, dict(revenue_buckets), {"revenue": 100})
    check_level("auto_histogram, 1 bucket: interval 500, one group",
                {"auto_histogram": {"field": "revenue", "buckets": 1}}, {"0": len(SALES)}, {"revenue": 500})
    only_x2 = next(sale for sale in SALES if sale["customer"] == "c2")
    check_level("auto_histogram over one value: interval 1, one group at that value",
                {"auto_histogram": {"field": "revenue", "buckets": 10}}, {str(only_x2["revenue"]): 1}, {"revenue": 1},
                filters={"kind": "sale", "customer": "c2"})
    check_level("auto_histogram with no values (a filter that matches nothing): no groups",
                {"auto_histogram": {"field": "revenue"}}, {}, {"revenue": 1},
                filters={"kind": "nothing"})

    years = Counter(sale["day"][:4] for sale in SALES)
    months = Counter(sale["day"][:7] for sale in SALES)
    check_level("auto_date_histogram, 3 buckets: years (2024-02..2025-03 spans 2)",
                {"auto_date_histogram": {"field": "day", "buckets": 3}}, dict(years), {"day": "year"})
    check_level("auto_date_histogram, 14 buckets: months (14 months fit, 57 weeks don't)",
                {"auto_date_histogram": {"field": "day", "buckets": 14}}, dict(months), {"day": "month"})
    status, reply, groups, total, intervals = ask_level(
        {"auto_date_histogram": {"field": "day", "buckets": 14, "fill_empty": True}})
    results.check("auto_date_histogram with fill_empty: all 14 months, 9 of them empty",
                  status == 200 and len(groups) == 14 and sum(1 for values in groups.values() if values["count"] == 0) == 9,
                  f"{len(groups)} groups ({describe(status, reply)})")
    south_days = sorted(sale["day"] for sale in SALES if sale["region"] == "south")
    check_level("auto_date_histogram picks from the filtered documents only: south spans one quarter",
                {"auto_date_histogram": {"field": "day", "buckets": 1}},
                {"2025-Q1": len(south_days)}, {"day": "quarter"}, filters={"kind": "sale", "region": "south"})

    status, reply, groups, total, intervals = ask_level(
        {"auto_histogram": {"field": "revenue", "buckets": 4}}, extra_levels=BY_REGION)
    results.check("next to a terms level: intervals names only the auto level",
                  status == 200 and intervals == {"revenue": 100} and total.get("count") == len(SALES),
                  f"intervals {intervals} ({describe(status, reply)})")
    status, reply = corelamo.call("aggregate", count_body(SALE_FILTER, BY_REGION))
    results.check("no auto level: the response has no intervals",
                  status == 200 and "intervals" not in (reply.get("data") or {}), describe(status, reply))

    section("auto level requests that must be rejected")
    for name, level in (
        ("buckets 0", {"auto_histogram": {"field": "revenue", "buckets": 0}}),
        ("buckets above 10,000", {"auto_histogram": {"field": "revenue", "buckets": 10_001}}),
        ("auto_histogram on a text field", {"auto_histogram": {"field": "customer"}}),
        ("auto_date_histogram on a number field", {"auto_date_histogram": {"field": "revenue"}}),
        ("auto_date_histogram with an unknown time zone", {"auto_date_histogram": {"field": "day", "timezone": "Mars/Base"}}),
        ("an interval on an auto level", {"auto_histogram": {"field": "revenue", "interval": 10}}),
    ):
        status, reply = corelamo.call("aggregate", count_body(SALE_FILTER, [level]))
        expect_status(results, name, status, reply, 400)


# ═════════════════════════════ calc: formulas over measures (CHA-491) ═════════════════════════════
#
# A reference evaluator in Python with the same rules as the server: precedence comparisons <
# + - < * / < unary minus, left-associative; `/` and divide() give null on 0; any null gives null
# except in coalesce; comparisons give 1 or 0; if() is true when its condition isn't 0; round()
# rounds half away from zero; inf and NaN stay inside a formula and only its final result turns
# into null. Every calc the server returns, in every group and the total, is checked against it.

CALC_FUNCTION_ARITY = {"divide": (2, 2), "abs": (1, 1), "round": (1, 2), "min": (2, 2), "max": (2, 2),
                       "coalesce": (1, None), "if": (3, 3)}
CALC_OPERATOR_POWER = {"<": 1, "<=": 1, ">": 1, ">=": 1, "==": 1, "!=": 1, "+": 2, "-": 2, "*": 3, "/": 3}
CALC_UNARY_POWER = 4
CALC_MEASURES = {
    "revenue": {"sum": "revenue"},
    "cost": {"sum": "cost"},
    "sales": {"count": "*"},
    "apples": {"count": "*", "filter": {"product": "apple"}},
    "plum_revenue": {"sum": "revenue", "filter": {"product": "plum"}},  # null where a group has no plum
    "low": {"min": "revenue"},
    "high": {"max": "revenue"},
    "average": {"avg": "revenue"},
    "customers": {"distinct_count": "customer"},
    "closing": {"last": {"field": "revenue", "by": "day"}},
    "lv_revenue": {"sum": "revenue", "edge_filters": [{"path": SOLD_BY, "where": {"country": "LV"}}]},
    "no_cost": {"count_missing": "cost"},
    "nothing": {"count": "*", "filter": {"product": "none"}},  # always 0: material for division by zero
    "abs": {"count": "*"},  # a measure named like a function: `abs` is a name, `abs(` a call
}
CALC_GROUPINGS = [
    ("no group_by", None),
    ("per region", [{"terms": {"field": "region"}}]),
    ("region x product", [{"terms": {"field": "region"}}, {"terms": {"field": "product"}}]),
    ("top product + Other", [{"terms": {"field": "product", "size": 1, "other": True}}]),
    ("months, empty ones filled", [{"date_histogram": {"field": "day", "interval": "month", "fill_empty": True}}]),
    ("seller country, blank for x6", [{"edges": {"path": SOLD_BY, "field": "country"}}]),
]
CALC_NUMBERS = ["0", "1", "2", "0.5", ".25", "10", "100", "3.75", "1000000"]
CALC_OPERATORS = list(CALC_OPERATOR_POWER)
MISSING = object()


def calc_tokens(text):
    tokens, position = [], 0
    while position < len(text):
        character = text[position]
        if character in " \t\n\r":
            position += 1
        elif character in "+-*/(),":
            tokens.append(character)
            position += 1
        elif character in "<>=!":
            if text[position + 1:position + 2] == "=":
                tokens.append(character + "=")
                position += 2
            elif character in "<>":
                tokens.append(character)
                position += 1
            else:
                raise ValueError(f"lone '{character}'")
        elif character.isdigit() or character == ".":
            end = position
            while end < len(text) and (text[end].isdigit() or text[end] == "."):
                end += 1
            tokens.append(("number", float(text[position:end])))  # "1.2.3" and "." raise
            position = end
        elif character.isascii() and (character.isalpha() or character == "_"):
            end = position
            while end < len(text) and text[end].isascii() and (text[end].isalnum() or text[end] == "_"):
                end += 1
            tokens.append(("name", text[position:end]))
            position = end
        else:
            raise ValueError(f"unexpected '{character}'")
    return tokens


def parse_calc(text):
    """The formula as a tree: ("number", x), ("name", n), ("negate", t), ("operator", op, l, r), ("call", f, args)."""
    tokens, position = calc_tokens(text), [0]

    def peek():
        return tokens[position[0]] if position[0] < len(tokens) else None

    def take():
        token = peek()
        position[0] += 1
        return token

    def expression(minimum_power):
        left = operand()
        while isinstance(peek(), str) and peek() in CALC_OPERATOR_POWER and CALC_OPERATOR_POWER[peek()] > minimum_power:
            operator = take()
            left = ("operator", operator, left, expression(CALC_OPERATOR_POWER[operator]))
        return left

    def operand():
        token = take()
        if isinstance(token, tuple) and token[0] == "number":
            return token
        if token == "-":
            return ("negate", expression(CALC_UNARY_POWER))
        if token == "(":
            inner = expression(0)
            if take() != ")":
                raise ValueError("a ')' is missing")
            return inner
        if isinstance(token, tuple) and token[0] == "name":
            if peek() != "(":
                return token
            take()
            if token[1] not in CALC_FUNCTION_ARITY:
                raise ValueError(f"unknown function {token[1]}")
            arguments = []
            if peek() == ")":
                take()
            else:
                while True:
                    arguments.append(expression(0))
                    separator = take()
                    if separator == ")":
                        break
                    if separator != ",":
                        raise ValueError("expected ',' or ')'")
            fewest, most = CALC_FUNCTION_ARITY[token[1]]
            if len(arguments) < fewest or (most is not None and len(arguments) > most):
                raise ValueError(f"{token[1]}() can't take {len(arguments)} arguments")
            return ("call", token[1], arguments)
        raise ValueError(f"unexpected {token!r}")

    tree = expression(0)
    if peek() is not None:
        raise ValueError(f"unexpected {peek()!r} after the end")
    return tree


def calc_names_in(tree, names):
    kind = tree[0]
    if kind == "name":
        names.append(tree[1])
    elif kind == "negate":
        calc_names_in(tree[1], names)
    elif kind == "operator":
        calc_names_in(tree[2], names)
        calc_names_in(tree[3], names)
    elif kind == "call":
        for argument in tree[2]:
            calc_names_in(argument, names)
    return names


def calc_evaluation_order(trees):
    order, finished = [], {}

    def visit(name):
        if finished.get(name) is True:
            return
        if finished.get(name) is False:
            raise ValueError(f"cycle at {name}")
        finished[name] = False
        for used in calc_names_in(trees[name], []):
            if used in trees:
                visit(used)
        finished[name] = True
        order.append(name)

    for name in trees:
        visit(name)
    return order


def round_half_away_from_zero(number, digits):
    scale = 10.0 ** int(digits)
    scaled = number * scale
    if not math.isfinite(scaled):
        return scaled / scale
    whole = math.floor(abs(scaled))
    if abs(scaled) - whole >= 0.5:
        whole += 1
    return math.copysign(whole, scaled) / scale


def evaluate_calc(tree, slots):
    """None is null. inf and NaN are kept: only a formula's final result turns them into null."""
    kind = tree[0]
    if kind == "number":
        return tree[1]
    if kind == "name":
        return slots[tree[1]]
    if kind == "negate":
        value = evaluate_calc(tree[1], slots)
        return None if value is None else -value
    if kind == "operator":
        left, right = evaluate_calc(tree[2], slots), evaluate_calc(tree[3], slots)
        if left is None or right is None:
            return None
        operator = tree[1]
        if operator == "/":
            return None if right == 0 else left / right
        return {"+": lambda: left + right, "-": lambda: left - right, "*": lambda: left * right,
                "<": lambda: float(left < right), "<=": lambda: float(left <= right),
                ">": lambda: float(left > right), ">=": lambda: float(left >= right),
                "==": lambda: float(left == right), "!=": lambda: float(left != right)}[operator]()
    function, values = tree[1], [evaluate_calc(argument, slots) for argument in tree[2]]
    if function == "coalesce":
        return next((value for value in values if value is not None), None)
    if function == "if":
        condition, then, otherwise = values
        return None if condition is None else (then if condition != 0 else otherwise)
    if any(value is None for value in values):
        return None
    if function == "divide":
        return None if values[1] == 0 else values[0] / values[1]
    if function == "abs":
        return abs(values[0])
    if function == "round":
        return round_half_away_from_zero(values[0], values[1] if len(values) == 2 else 0)
    left, right = values  # min / max skip a NaN, like f64::min and f64::max
    if math.isnan(left):
        return right
    if math.isnan(right):
        return left
    return min(left, right) if function == "min" else max(left, right)


def finite_or_null(value):
    return value if value is not None and math.isfinite(value) else None


def same_number(got, expected):
    if got is MISSING:
        return False
    if got is None or expected is None:
        return got is None and expected is None
    return abs(got - expected) <= 1e-9 * max(1.0, abs(expected))


def random_formula(rng, names, depth):
    def space():
        return rng.choice(["", " ", " ", "  ", "\n", "\t"])

    if depth <= 0 or rng.random() < 0.2:
        return rng.choice(names) if rng.random() < 0.65 else rng.choice(CALC_NUMBERS)

    def inner():
        return random_formula(rng, names, depth - 1)

    roll = rng.random()
    if roll < 0.4:
        text = f"{inner()}{space()}{rng.choice(CALC_OPERATORS)}{space()}{inner()}"
        return f"({space()}{text}{space()})" if rng.random() < 0.6 else text
    if roll < 0.5:
        return f"-{inner()}"
    function = rng.choice(list(CALC_FUNCTION_ARITY))
    if function == "round":
        arguments = [inner()] + ([rng.choice(["0", "1", "2", "-1", "3"])] if rng.random() < 0.6 else [])
    elif function == "coalesce":
        arguments = [inner() for _ in range(rng.randint(1, 4))]
    else:
        arguments = [inner() for _ in range(CALC_FUNCTION_ARITY[function][0])]
    return f"{function}({space()}{(',' + space()).join(arguments)}{space()})"


def test_calc(corelamo, results):
    section("calc: formulas over measures (CHA-491)")

    def ask(calc, group_by=None, measures=CALC_MEASURES):
        return corelamo.call("aggregate", count_body(SALE_FILTER, group_by, measures, calculations=calc))

    def rows_of(reply):
        data = reply.get("data") or {}
        rows = [(tuple(group.get("key", {}).values()), group.get("values", {})) for group in data.get("groups") or []]
        return rows + [("total", data.get("total") or {})]

    def check_against_reference(name, calc, group_by=None, measures=CALC_MEASURES):
        """Evaluates every calc in Python on the measures the server returned, group by group."""
        status, reply = ask(calc, group_by, measures)
        if status != 200:
            return results.check(name, False, describe(status, reply))
        trees = {calc_name: parse_calc(formula) for calc_name, formula in calc.items()}
        order = calc_evaluation_order(trees)
        mismatches, checked = [], 0
        for label, values in rows_of(reply):
            slots = {measure: (None if values.get(measure) is None else float(values[measure])) for measure in measures}
            for calc_name in order:
                slots[calc_name] = finite_or_null(evaluate_calc(trees[calc_name], slots))
            for calc_name in calc:
                checked += 1
                got = values.get(calc_name, MISSING)
                if not same_number(got, slots[calc_name]):
                    mismatches.append(f"{label} {calc_name} = {calc[calc_name]!r}: expected {slots[calc_name]}, "
                                      f"got {'(missing)' if got is MISSING else got}")
        return results.check(f"{name} ({checked} values)", not mismatches,
                             f"{len(mismatches)} wrong, first: " + " | ".join(mismatches[:4]))

    section("calc: the rules, one at a time (constants, checked against fixed answers)")
    overflow = " * ".join(["1000000"] * 60)
    constants = {
        "precedence": ("1 + 2 * 3 - 4 / 2", 5),
        "left_associative_minus": ("2 - 3 - 4", -5),
        "left_associative_divide": ("2 / 4 / 2", 0.25),
        "unary_minus_binds_tightest": ("-2 * -3", 6),
        "double_negation": ("--4", 4),
        "brackets_win": ("(1 + 2) * 3", 9),
        "comparison_binds_loosest": ("1 + 2 > 2", 1),
        "comparisons_chain_left": ("3 > 2 > 1", 0),
        "equal_and_not_equal": ("(2 == 2) + (2 != 2) * 10", 1),
        "round_half_up": ("round(2.5)", 3),
        "round_half_negative_away_from_zero": ("round(-2.5)", -3),
        "round_to_two_digits": ("round(0.125, 2)", 0.13),
        "round_to_hundreds": ("round(1234, -2)", 1200),
        "divide_by_zero_is_null": ("divide(1, 0)", None),
        "slash_by_zero_is_null": ("1 / 0", None),
        "zero_by_zero_is_null": ("0 / 0", None),
        "coalesce_skips_nulls": ("coalesce(1 / 0, 0 / 0, 7)", 7),
        "coalesce_of_only_nulls": ("coalesce(1 / 0)", None),
        "if_true": ("if(2 > 1, 10, 20)", 10),
        "if_zero_is_false": ("if(0, 10, 20)", 20),
        "if_negative_is_true": ("if(-0.5, 10, 20)", 10),
        "if_null_condition_is_null": ("if(1 / 0, 10, 20)", None),
        "null_compared_is_null": ("(1 / 0) == (1 / 0)", None),
        "nested_min_max": ("max(min(3, 7), min(9, 4))", 4),
        "abs_of_negative": ("abs(-3.5)", 3.5),
        "decimals_without_leading_zero": (".5 + 0.25", 0.75),
        "whitespace_and_newlines": (" \n ( 1+\t2 ) *3 ", 9),
        "overflow_is_null": (overflow, None),
        "overflow_survives_coalesce_then_null": (f"coalesce({overflow}, 7)", None),
        "deep_brackets": ("(" * 150 + "7" + ")" * 150, 7),
        "long_sum": (" + ".join(["1"] * 400), 400),
    }
    status, reply = ask({name: formula for name, (formula, _) in constants.items()}, measures={"sales": {"count": "*"}})
    total = (reply.get("data") or {}).get("total") or {}
    for name, (formula, expected) in constants.items():
        shown = formula if len(formula) < 50 else formula[:47] + "..."
        results.check(f"{name.replace('_', ' ')}: {shown!r} = {expected}",
                      status == 200 and same_number(total.get(name, MISSING), expected),
                      f"got {total.get(name, '(missing)')} ({describe(status, reply)})")

    section("calc: against measures, in every kind of group")
    sales_revenue = sum(sale["revenue"] for sale in SALES)
    sales_cost = sum(sale.get("cost", 0) for sale in SALES)
    status, reply = ask({"margin": "revenue - cost", "margin_pct": "round(divide(margin, revenue) * 100, 2)"})
    total = (reply.get("data") or {}).get("total") or {}
    expected_pct = round_half_away_from_zero((sales_revenue - sales_cost) / sales_revenue * 100, 2)
    results.check(f"the total's margin % is total margin over total revenue ({expected_pct}), not an average of groups",
                  status == 200 and same_number(total.get("margin_pct", MISSING), expected_pct),
                  f"got {total.get('margin_pct')} ({describe(status, reply)})")

    business = {
        "margin": "revenue - cost",
        "margin_pct": "round(divide(margin, revenue) * 100, 2)",
        "avg_check": "average - divide(revenue, sales)",
        "apple_share": "divide(apples, sales)",
        "lv_share": "round(divide(lv_revenue, revenue), 4)",
        "plum_or_zero": "coalesce(plum_revenue, 0)",
        "plum_plus_one": "plum_revenue + 1",
        "plum_or_closing": "coalesce(plum_revenue, closing, -1)",
        "big_group": "if(revenue >= 300, 1, 0) + if(sales != 3, 10, 0)",
        "spread": "high - low",
        "spread_ratio": "divide(high - low, average)",
        "clamped": "max(min(revenue, 300), 100)",
        "never": "divide(revenue, nothing)",
        "never_slash": "revenue / nothing",
        "fallback": "coalesce(revenue / nothing, -1)",
        "uncosted_share": "divide(no_cost, sales) * 100",
        "per_customer": "round(divide(revenue, customers), 1)",
        "abs_name_and_call": "abs(abs - 100) + abs",
        "negated_margin": "-margin",
        "uses_two_calcs": "margin_pct * 2 - margin / revenue * 100",
        "chain_end": "if(uses_two_calcs > margin_pct, abs(negated_margin), round(spread, -1))",
        "rounded_ratio": "round(revenue / 3, 2) * 3",
        "comparison_value": "(revenue > cost) + (sales >= customers) + (low == high)",
    }
    for grouping_name, group_by in CALC_GROUPINGS:
        check_against_reference(f"{len(business)} business formulas, {grouping_name}", business, group_by)

    chain_length = 300
    chain = {f"step_{number}": (f"step_{number - 1} + 1" if number else "sales") for number in range(chain_length)}
    reversed_chain = dict(reversed(list(chain.items())))
    status, reply = ask(reversed_chain, None, {"sales": {"count": "*"}})
    total = (reply.get("data") or {}).get("total") or {}
    results.check(f"a chain of {chain_length} calcs, each using the one before, written last first",
                  status == 200 and total.get(f"step_{chain_length - 1}") == len(SALES) + chain_length - 1,
                  f"got {total.get(f'step_{chain_length - 1}')} ({describe(status, reply)})")
    check_against_reference(f"the same chain per region", reversed_chain, CALC_GROUPINGS[1][1], {"sales": {"count": "*"}})

    section("calc: random formulas against the reference evaluator")
    rng = random.Random(20261211)
    measure_names = list(CALC_MEASURES)
    batch_count, calcs_per_batch = 36, 25
    for batch in range(batch_count):
        names = [f"f{batch}_{number}" for number in range(calcs_per_batch)]
        formulas = {name: random_formula(rng, measure_names + names[:number], rng.randint(1, 6))
                    for number, name in enumerate(names)}
        shuffled = dict(rng.sample(list(formulas.items()), len(formulas)))  # dependencies written in any order
        grouping_name, group_by = CALC_GROUPINGS[batch % len(CALC_GROUPINGS)]
        check_against_reference(f"random batch {batch + 1} of {batch_count}: {calcs_per_batch} formulas, "
                                f"some using others, {grouping_name}", shuffled, group_by)

    section("calc requests that must be rejected")
    for name, calc, must_mention in (
        ("an unknown name, named in the message", {"bad": "revenue + nope"}, "nope"),
        ("a name in the wrong case", {"bad": "Revenue * 2"}, "Revenue"),
        ("a calc using itself", {"loop": "loop + 1"}, "loop"),
        ("two calcs using each other", {"first": "second + 1", "second": "first + 1"}, None),
        ("a cycle of three", {"a": "c * 2", "b": "a + 1", "c": "b - 1", "ok": "revenue"}, None),
        ("a calc with a measure's name", {"revenue": "1 + 1"}, "revenue"),
        ("an unknown function", {"bad": "sqrt(revenue)"}, "sqrt"),
        ("divide with one argument", {"bad": "divide(revenue)"}, None),
        ("if with two arguments", {"bad": "if(revenue > 1, 1)"}, None),
        ("round with three arguments", {"bad": "round(revenue, 1, 2)"}, None),
        ("coalesce with no arguments", {"bad": "coalesce()"}, None),
        ("an empty formula", {"bad": ""}, None),
        ("only spaces", {"bad": "   "}, None),
        ("a missing ')'", {"bad": "(revenue + 1"}, None),
        ("an extra ')'", {"bad": "revenue + 1)"}, None),
        ("a trailing operator", {"bad": "revenue +"}, None),
        ("two operands in a row", {"bad": "revenue cost"}, None),
        ("a single '='", {"bad": "revenue = cost"}, None),
        ("a lone '!'", {"bad": "!revenue"}, None),
        ("a number with two dots", {"bad": "1.2.3 + revenue"}, None),
        ("a lone dot", {"bad": "revenue + ."}, None),
        ("a character that isn't allowed", {"bad": "revenue × cost"}, None),
        ("a comma outside a call", {"bad": "revenue, cost"}, None),
        ("an empty bracket", {"bad": "()"}, None),
        ("a formula that isn't text", {"bad": 5}, None),
    ):
        status, reply = ask(calc, measures={"revenue": {"sum": "revenue"}, "cost": {"sum": "cost"}})
        mentioned = must_mention is None or must_mention in json.dumps(reply)
        results.check(f"calc rejected: {name}", status == 400 and mentioned, describe(status, reply))


def test_subtotals(corelamo, results):
    section("subtotals: a row per parent group (CHA-489)")
    by_product = {"terms": {"field": "product"}}
    by_seller_country = {"edges": {"path": SOLD_BY, "field": "country"}}
    seller_country = {"seller-lv": "LV", "seller-ee": "EE"}
    # every kind of measure: subtotals keep their own accumulators, so each must equal a request
    # with only the leading levels, not something added up from the children
    every_measure = {
        "count": {"count": "*"},
        "revenue": {"sum": "revenue"},
        "average": {"avg": "revenue"},
        "lowest": {"min": "revenue"},
        "highest": {"max": "revenue"},
        "costs": {"count": "cost"},
        "no_cost": {"count_missing": "cost"},
        "customers": {"distinct_count": "customer"},
        "first_revenue": {"first": {"field": "revenue", "by": "day"}},
        "last_revenue": {"last": {"field": "revenue", "by": "day"}},
        "apple_revenue": {"sum": "revenue", "filter": {"product": "apple"}},
        "latvian_sales": {"count": "*", "edge_filters": [{"path": SOLD_BY, "where": {"country": "LV"}}]},
    }

    def same_values(got, expected):
        return (got.keys() == expected.keys()
                and all(numbers_match(got[name], expected[name]) if isinstance(expected[name], (int, float))
                        and isinstance(got[name], (int, float)) else got[name] == expected[name]
                        for name in expected))

    def subtotal_rows(reply):
        """[(key tuple, values)] in the order the server sent them."""
        return [(tuple(row.get("key", {}).values()), row.get("values", {}))
                for row in (reply.get("data") or {}).get("subtotals") or []]

    def group_rows(reply):
        return [(tuple(group.get("key", {}).values()), group.get("values", {}))
                for group in (reply.get("data") or {}).get("groups") or []]

    def rows_differ(got_rows, expected_rows):
        """'' when both lists have the same keys in the same order and the same values, else what differs."""
        got_keys, expected_keys = [key for key, _ in got_rows], [key for key, _ in expected_rows]
        if got_keys != expected_keys:
            return f"keys {got_keys} instead of {expected_keys}"
        for (key, got), (_, expected) in zip(got_rows, expected_rows):
            if not same_values(got, expected):
                return f"{key}: {got} instead of {expected}"
        return ""

    def check_against_fewer_levels(name, levels, measures=every_measure, filters=SALE_FILTER, **extra):
        """Subtotals at depth d must be the groups of the same request with only the first d levels,
        in the same order; groups and total must be the same as without subtotals."""
        status, reply = corelamo.call("aggregate", count_body(filters, levels, measures,
                                                              totals={"subtotals": True}, **extra))
        if status != 200:
            return results.check(name, False, describe(status, reply))
        rows = subtotal_rows(reply)
        problems = []
        depths = [len(key) for key, _ in rows]
        if depths != sorted(depths):
            problems.append(f"depths not in order: {depths}")
        for depth in range(1, len(levels)):
            _, fewer = corelamo.call("aggregate", count_body(filters, levels[:depth], measures, **extra))
            difference = rows_differ([row for row in rows if len(row[0]) == depth], group_rows(fewer))
            if difference:
                problems.append(f"depth {depth}: {difference}")
        _, without = corelamo.call("aggregate", count_body(filters, levels, measures, **extra))
        if rows_differ(group_rows(reply), group_rows(without)):
            problems.append("groups change when subtotals are asked for: "
                            + rows_differ(group_rows(reply), group_rows(without)))
        if not same_values((reply.get("data") or {}).get("total") or {}, (without.get("data") or {}).get("total") or {}):
            problems.append("total changes when subtotals are asked for")
        if len(levels) > 1 and not rows:
            problems.append("no subtotals at all")
        return results.check(name, not problems, "; ".join(problems)[:600])

    check_against_fewer_levels("region x product with calculations: they run on the subtotal rows too",
                               BY_REGION + [by_product], calculations={"margin": "revenue - apple_revenue",
                                                                       "per_customer": "revenue / customers"})
    check_against_fewer_levels("region x product: each region row equals a request by region alone (every measure)",
                               BY_REGION + [by_product])
    check_against_fewer_levels("product x region: the other way round", [by_product] + BY_REGION)
    check_against_fewer_levels("three levels region x product x seller country: depth 1 and depth 2 rows",
                               BY_REGION + [by_product, by_seller_country])
    check_against_fewer_levels("seller country (edges, with a blank) x region", [by_seller_country] + BY_REGION)
    check_against_fewer_levels("region x month with fill_empty on the inner level: parents are not filled",
                               BY_REGION + [{"date_histogram": {"field": "day", "interval": "month", "fill_empty": True}}])
    check_against_fewer_levels("parents ordered by key desc: the subtotal rows follow that order",
                               [{"terms": {"field": "product", "order": {"by": "key", "direction": "desc"}}}] + BY_REGION)
    check_against_fewer_levels("parents ordered by a measure",
                               [{"terms": {"field": "product", "order": {"by": "measure", "measure": "revenue"}}}]
                               + BY_REGION)
    check_against_fewer_levels("size 1 + other on the parent level: apple and Other rows",
                               [{"terms": {"field": "product", "size": 1, "other": True}}] + BY_REGION)
    check_against_fewer_levels("min_count 3 on the parent level: only apple has a row",
                               [{"terms": {"field": "product", "min_count": 3}}] + BY_REGION)
    check_against_fewer_levels("with a request filter (customer c1 only)", BY_REGION + [by_product],
                               filters={"kind": "sale", "customer": "c1"})
    # shaping on the inner level never changes the parent rows: they are what a request without that level gives
    check_against_fewer_levels("inner size 1 without other: region rows still hold every sale",
                               BY_REGION + [{"terms": {"field": "product", "size": 1}}])
    check_against_fewer_levels("inner size 1 + other", BY_REGION + [{"terms": {"field": "product", "size": 1, "other": True}}])
    check_against_fewer_levels("inner min_count 3", BY_REGION + [{"terms": {"field": "product", "min_count": 3}}])
    check_against_fewer_levels("inner size 1 by a measure (cut after the scan)",
                               BY_REGION + [{"terms": {"field": "product", "size": 1, "order": {
                                   "by": "measure", "measure": "revenue", "direction": "asc"}}}])
    check_against_fewer_levels("three levels, size 1 on the middle one: depth 1 keeps every sale, depth 2 only apples",
                               BY_REGION + [{"terms": {"field": "product", "size": 1}}, by_seller_country])
    check_against_fewer_levels("with request edge_filters (Latvian sellers only)", BY_REGION + [by_product],
                               edge_filters=[{"path": SOLD_BY, "where": {"country": "LV"}}])

    # independent of the server: worked out in Python
    def region_totals(sales):
        totals = defaultdict(lambda: {"count": 0, "revenue": 0})
        for sale in sales:
            totals[sale["region"]]["count"] += 1
            totals[sale["region"]]["revenue"] += sale["revenue"]
        return dict(totals)

    two_measures = {"count": {"count": "*"}, "revenue": {"sum": "revenue"}}
    status, reply = corelamo.call("aggregate", count_body(SALE_FILTER, BY_REGION + [by_product], two_measures,
                                                          totals={"subtotals": True}))
    got = {key[0]: values for key, values in subtotal_rows(reply)}
    results.check("region x product: one row per region, keyed by region only, with count and sum",
                  status == 200 and got == region_totals(SALES)
                  and all(len(key) == 1 for key, _ in subtotal_rows(reply)),
                  f"expected {region_totals(SALES)}, got {subtotal_rows(reply)} ({describe(status, reply)})")
    north = [sale for sale in SALES if sale["region"] == "north"]
    status, reply = corelamo.call("aggregate", count_body(SALE_FILTER, BY_REGION + [by_product],
                                                          {"x": {"avg": "revenue"}}, totals={"subtotals": True}))
    got = {key[0]: values.get("x") for key, values in subtotal_rows(reply)}
    results.check(f"avg of north is {sum(s['revenue'] for s in north)}/{len(north)}, not the avg of its products' avgs",
                  status == 200 and numbers_match(got.get("north"), sum(s["revenue"] for s in north) / len(north)),
                  f"got {got}")
    status, reply = corelamo.call("aggregate", count_body(SALE_FILTER, BY_REGION + [by_product],
                                                          {"x": {"distinct_count": "customer"}}, totals={"subtotals": True}))
    got = {key[0]: values.get("x") for key, values in subtotal_rows(reply)}
    expected = {region: len({sale["customer"] for sale in SALES if sale["region"] == region})
                for region in {sale["region"] for sale in SALES}}
    results.check("distinct_count of customers per region: c1 bought apples and pears in north but counts once",
                  status == 200 and got == expected, f"expected {expected}, got {got}")

    # many-to-many: overlapping ranges put one sale in two groups of the inner level
    overlapping = {"range": {"field": "revenue", "ranges": [{"to": 150, "label": "under 150"},
                                                            {"from": 50, "label": "50 and up"}]}}
    status, reply = corelamo.call("aggregate", count_body(SALE_FILTER, BY_REGION + [overlapping], two_measures,
                                                          totals={"subtotals": True}))
    got = {key[0]: values for key, values in subtotal_rows(reply)}
    groups, total = groups_of(reply)
    counted_in_groups = sum(values.get("count", 0) for values in groups.values())
    in_both = sum(1 for sale in SALES if 50 <= sale["revenue"] < 150)
    results.check(f"a sale in two inner groups counts once in its region's row ({in_both} sales are in both ranges)",
                  status == 200 and got == region_totals(SALES) and counted_in_groups == len(SALES) + in_both
                  and total.get("count") == len(SALES),
                  f"rows {got}, {counted_in_groups} counted in groups ({describe(status, reply)})")

    # documents whose inner label is cut by size (no Other) leave the groups, but stay in their parent's row
    status, reply = corelamo.call("aggregate", count_body(SALE_FILTER, BY_REGION + [{"terms": {"field": "product", "size": 1}}],
                                                          two_measures, totals={"subtotals": True}))
    got = {key[0]: values for key, values in subtotal_rows(reply)}
    groups, _ = groups_of(reply)
    apples = [sale for sale in SALES if sale["product"] == "apple"]
    results.check("inner size 1 without other: groups hold only apples, region rows still hold every sale",
                  status == 200 and got == region_totals(SALES)
                  and sum(values.get("count", 0) for values in groups.values()) == len(apples),
                  f"rows {got} ({describe(status, reply)})")

    # calculations run on every subtotal row too
    status, reply = corelamo.call("aggregate", count_body(
        SALE_FILTER, BY_REGION + [by_product], {"revenue": {"sum": "revenue"}, "cost": {"sum": "cost"}},
        totals={"subtotals": True}, calculations={"margin": "revenue - cost"}))
    got = {key[0]: values.get("margin") for key, values in subtotal_rows(reply)}
    expected = {region: sum(s["revenue"] for s in SALES if s["region"] == region)
                - sum(s.get("cost", 0) for s in SALES if s["region"] == region)
                for region in {sale["region"] for sale in SALES}}
    results.check("calculations on subtotal rows: margin = revenue - cost per region",
                  status == 200 and values_match(got, expected), f"expected {expected}, got {got} ({describe(status, reply)})")

    # when there are no subtotals
    for name, levels, filters in (
        ("one level: no subtotals (no parent level)", BY_REGION, SALE_FILTER),
        ("no group_by: no subtotals", None, SALE_FILTER),
        ("two levels but nothing matches: no subtotals", BY_REGION + [by_product], {"kind": "nothing"}),
    ):
        status, reply = corelamo.call("aggregate", count_body(filters, levels, two_measures, totals={"subtotals": True}))
        results.check(name, status == 200 and not subtotal_rows(reply), describe(status, reply))
    for name, totals in (("subtotals false", {"subtotals": False}), ("an empty totals object", {})):
        status, reply = corelamo.call("aggregate", count_body(SALE_FILTER, BY_REGION + [by_product], two_measures,
                                                              totals=totals))
        results.check(f"{name}: no subtotals key", status == 200 and "subtotals" not in (reply.get("data") or {}),
                      describe(status, reply))

    section("subtotals requests that must be rejected")
    for name, totals in (
        ("a typo in totals (subtotal)", {"subtotal": True}),
        ("subtotals as text", {"subtotals": "yes"}),
        ("an unknown option in totals", {"subtotals": True, "grand": True}),
    ):
        status, reply = corelamo.call("aggregate", count_body(SALE_FILTER, BY_REGION + [by_product], totals=totals))
        expect_status(results, name, status, reply, 400)


def test_planned(corelamo, results):
    """One TODO check per Linear feature not built yet. Request shapes follow the issues and
    'Aggregations: how to use' (Planned); if you build one with another shape, change the request here."""
    section("planned features (TODO until built)")
    revenue_by_region = per_region(SALES, lambda sale: sale["revenue"], sum)
    total_revenue = sum(revenue_by_region.values())

    def ask(name, issue, body, condition_of):
        status, reply = corelamo.call("aggregate", body)
        groups, total = groups_of(reply)
        try:
            passed = status == 200 and condition_of(groups, total, reply.get("data") or {})
        except (KeyError, TypeError, ValueError, AttributeError, ZeroDivisionError):
            passed = False
        return results.todo_check(name, passed, issue, describe(status, reply))

    def per_group(measure):
        return lambda groups: {key: values.get(measure) for key, values in groups.items()}

    # CHA-494 median and percentile (north and south have 3 values each: no ambiguity)
    ask("median revenue: north 100, south 80", "CHA-494",
        count_body(SALE_FILTER, BY_REGION, {"x": {"median": "revenue"}}),
        lambda groups, total, data: groups["north"]["x"] == 100 and groups["south"]["x"] == 80)
    ask("percentile 0 is the min and 100 the max", "CHA-494",
        count_body(SALE_FILTER, None, {"low": {"percentile": {"field": "revenue", "percent": 0}},
                                       "high": {"percentile": {"field": "revenue", "percent": 100}}}),
        lambda groups, total, data: total["low"] == 10 and total["high"] == 300)
    ask("percentile 50 equals median", "CHA-494",
        count_body(SALE_FILTER, BY_REGION, {"p": {"percentile": {"field": "revenue", "percent": 50}},
                                            "m": {"median": "revenue"}}),
        lambda groups, total, data: all(values["p"] == values["m"] for values in groups.values()))
    status, reply = corelamo.call("aggregate", count_body(SALE_FILTER, None,
                                                          {"x": {"percentile": {"field": "revenue", "percent": 101}}}))
    results.todo_check("percentile above 100 is rejected with a message about percent",
                       status == 400 and "percent" in json.dumps(reply) and "not supported" not in json.dumps(reply),
                       "CHA-494", describe(status, reply))

    # CHA-492 window measures
    ask("window percent_of_total of revenue per region", "CHA-492",
        count_body(SALE_FILTER, BY_REGION, {"revenue": {"sum": "revenue"}},
                   window={"share": {"percent_of_total": "revenue"}}),
        lambda groups, total, data: all(numbers_match(groups[region]["share"],
                                                      100 * revenue_by_region[region] / total_revenue)
                                         for region in revenue_by_region))
    ranked = sorted(revenue_by_region, key=revenue_by_region.get, reverse=True)
    ask("window rank of regions by revenue (biggest is 1)", "CHA-492",
        count_body(SALE_FILTER, BY_REGION, {"revenue": {"sum": "revenue"}}, window={"rank": {"rank": "revenue"}}),
        lambda groups, total, data: {region: groups[region]["rank"] for region in ranked}
        == {region: position + 1 for position, region in enumerate(ranked)})
    by_month = Counter()
    for sale in SALES:
        by_month[sale["day"][:7]] += sale["revenue"]
    ask("window running_total over months ends at the total revenue", "CHA-492",
        count_body(SALE_FILTER, [{"date_histogram": {"field": "day", "interval": "month"}}],
                   {"revenue": {"sum": "revenue"}}, window={"running": {"running_total": "revenue"}}),
        lambda groups, total, data: data["groups"][-1]["values"]["running"] == total_revenue
        and [g["values"]["running"] for g in data["groups"]] == sorted(g["values"]["running"] for g in data["groups"]))
    ask("window difference and moving_avg answer one value per month", "CHA-492",
        count_body(SALE_FILTER, [{"date_histogram": {"field": "day", "interval": "month"}}],
                   {"revenue": {"sum": "revenue"}},
                   window={"change": {"difference": "revenue"}, "smooth": {"moving_avg": {"of": "revenue", "size": 2}}}),
        lambda groups, total, data: all("change" in g["values"] and "smooth" in g["values"] for g in data["groups"]))
    ask("window percent_of_parent: product share inside each region", "CHA-492",
        count_body(SALE_FILTER, BY_REGION + [{"terms": {"field": "product"}}], {"revenue": {"sum": "revenue"}},
                   window={"share": {"percent_of_parent": "revenue"}}),
        lambda groups, total, data: numbers_match(groups[("north", "apple")]["share"], 100 * 300 / 350))

    # CHA-496 time comparisons
    ask("same_period_last_year per month: 2025-02 has 150 (x8), 2025-03 has 10 (x7)", "CHA-496",
        count_body(SALE_FILTER, [{"date_histogram": {"field": "day", "interval": "month"}}],
                   {"revenue": {"sum": "revenue"}}, window={"last_year": {"same_period_last_year": "revenue"}}),
        lambda groups, total, data: sorted(value for value in (g["values"].get("last_year") for g in data["groups"])
                                           if value) == [10, 150])
    ask("growth and ytd answer one value per month", "CHA-496",
        count_body(SALE_FILTER, [{"date_histogram": {"field": "day", "interval": "month"}}],
                   {"revenue": {"sum": "revenue"}},
                   window={"growth": {"growth": "revenue"}, "ytd": {"ytd": "revenue"}}),
        lambda groups, total, data: all("growth" in g["values"] and "ytd" in g["values"] for g in data["groups"]))

    # CHA-487 follow-up: exact integer sums past 2^53 (i128)
    status, reply = corelamo.call("insert", [{"id": f"big{number}", "kind": "big", "amount": amount}
                                            for number, amount in enumerate(BIG_AMOUNTS)])
    results.check("insert integers past 2^53", status == 200, describe(status, reply))
    expect_aggregate(results, corelamo, "big integers indexed", count_body({"kind": "big"}), {}, len(BIG_AMOUNTS))
    ask("sum of integers past 2^53 is exact (no f64 rounding)", "CHA-487 follow-up",
        count_body({"kind": "big"}, None, {"x": {"sum": "amount"}}),
        lambda groups, total, data: total["x"] == sum(BIG_AMOUNTS))


# ═════════════════════════════ scale: generated data (big_test, rewritten) ═════════════════════════════

COUNTRIES = ["US", "GB", "FR", "DE", "IN", "JP", "KR", "IT", "ES", "CA",
             "AU", "BR", "MX", "SE", "NO", "DK", "PL", "LV", "LT", "EE"]
COUNTRY_WEIGHTS = [30, 12, 8, 7, 10, 6, 5, 4, 4, 3, 2, 2, 2, 1, 1, 1, 1, 0.5, 0.3, 0.2]
GENRES = ["Drama", "Comedy", "Action", "Horror", "Thriller", "Romance", "Documentary", "Animation", "Sci-Fi", "Crime"]
SCALE_POLICY = {
    "document": {
        "id": {"$type": "id", "$searchable": True, "$exact": "case-sensitive"},
        "kind": {"$type": "text", "$exact": "case-insensitive"},
        "name": {"$type": "text"},
        "country": {"$type": "text", "$exact": "case-sensitive"},
        "gender": {"$type": "text", "$exact": "case-insensitive"},
        "birth_year": {"$type": "int", "$searchable": True},
        "title": {"$type": "text"},
        "year": {"$type": "int", "$searchable": True},
        "runtime": {"$type": "int", "$searchable": True},
        "rating": {"$type": "float", "$searchable": True},
        "genre": {"$type": "text", "$exact": "case-insensitive"},
    }
}
RUNTIME_INTERVAL = 20


def make_actors(actor_count, rng):
    actors = []
    for number in range(actor_count):
        actor = {"id": f"a-{number}", "kind": "actor", "name": f"Actor {number}",
                 "country": rng.choices(COUNTRIES, COUNTRY_WEIGHTS)[0],
                 "gender": rng.choice(["female", "male"]), "birth_year": rng.randint(1930, 2010)}
        if rng.random() < 0.02:  # 2% have no country
            del actor["country"]
        actors.append(actor)
    return actors


def make_movies(movie_count, actor_count, rng, max_cast):
    movies = []
    for number in range(movie_count):
        cast = []
        if rng.random() > 0.01:  # 1% have no cast
            for _ in range(rng.randint(1, max_cast)):
                if rng.random() < 0.03:  # 3% point at an actor that doesn't exist: a placeholder
                    target = f"a-missing-{rng.randint(0, 1000)}"
                else:  # popular actors get many more movies
                    target = f"a-{int(actor_count * rng.random() ** 2)}"
                if target not in cast:
                    cast.append(target)
        movie = {"id": f"m-{number}", "kind": "movie", "title": f"Movie {number}",
                 "year": rng.randint(1950, 2025), "runtime": rng.randint(60, 200),
                 "rating": round(rng.uniform(1.0, 10.0), 1),
                 "genre": rng.choice(GENRES) if rng.random() > 0.01 else rng.choice(GENRES).upper(),
                 "relationships": [{"target": target, "type": "ACTED_IN"} for target in cast]}
        if rng.random() < 0.05:  # 5% have no runtime: avg ignores them, histogram puts them in blank
            del movie["runtime"]
        movies.append(movie)
    return movies


class Expected:
    """Answers worked out in Python from the generated documents."""

    def __init__(self, actors, movies):
        self.actor_by_id = {actor["id"]: actor for actor in actors}
        self.movies = movies

    def actor_countries(self, movie, actor_filter=None):
        countries = set()
        for edge in movie["relationships"]:
            actor = self.actor_by_id.get(edge["target"])
            if actor is None or (actor_filter and not actor_filter(actor)):
                continue
            if "country" in actor:
                countries.add(actor["country"])
        return countries

    def by_country(self, actor_filter=None, movie_filter=None):
        """count and avg(runtime) per actor country; a movie counts once per group."""
        counts, runtime_sums, runtime_counts = Counter(), defaultdict(float), Counter()
        total = [0, 0.0, 0]
        for movie in self.movies:
            if movie_filter and not movie_filter(movie):
                continue
            if actor_filter:
                passing = [self.actor_by_id.get(edge["target"]) for edge in movie["relationships"]]
                if not any(actor and actor_filter(actor) for actor in passing):
                    continue
            groups = self.actor_countries(movie, actor_filter) or {None}
            runtime = movie.get("runtime")
            total[0] += 1
            if runtime is not None:
                total[1] += runtime
                total[2] += 1
            for group in groups:
                counts[group] += 1
                if runtime is not None:
                    runtime_sums[group] += runtime
                    runtime_counts[group] += 1
        averages = {group: (runtime_sums[group] / runtime_counts[group] if runtime_counts[group] else None)
                    for group in counts}
        return dict(counts), averages, total[0], (total[1] / total[2] if total[2] else None)

    def by_genre(self, movie_filter=None):
        return dict(Counter(movie["genre"].lower() for movie in self.movies if not movie_filter or movie_filter(movie)))

    def by_runtime_bucket(self):
        def label(movie):
            runtime = movie.get("runtime")
            return None if runtime is None else str((runtime // RUNTIME_INTERVAL) * RUNTIME_INTERVAL)
        return dict(Counter(label(movie) for movie in self.movies))

    def movies_of(self, actor_id):
        return {movie["id"] for movie in self.movies if any(edge["target"] == actor_id for edge in movie["relationships"])}


def test_scale(corelamo, results, shard_count, movie_count, actor_count, max_cast, seed):
    section(f"scale: {movie_count:,} movies, {actor_count:,} actors, {shard_count} shards")
    rng = random.Random(seed)
    actors = make_actors(actor_count, rng)
    movies = make_movies(movie_count, actor_count, rng, max_cast)
    edge_count = sum(len(movie["relationships"]) for movie in movies)
    print(f"  [INFO] {edge_count:,} ACTED_IN edges")
    create_database(corelamo, results, shard_count, SCALE_POLICY)
    started = time.time()
    insert_in_batches(corelamo, results, f"insert {movie_count:,} movies before their actors (placeholders first)", movies)
    insert_in_batches(corelamo, results, f"insert {actor_count:,} actors", actors)
    print(f"  [INFO] inserted in {time.time() - started:.1f}s")
    wait_seconds = max(VISIBLE_WITHIN_SECONDS, movie_count // 2_000)
    expected = Expected(actors, movies)

    def check_by_country(name, actor_filter=None, movie_filter=None, **extra):
        counts, averages, total, total_average = expected.by_country(actor_filter, movie_filter)
        body = count_body(extra.pop("filters", MOVIE_FILTER), [{"edges": {"path": ACTED_IN, "field": "country"}}],
                          {"count": {"count": "*"}, "runtime": {"avg": "runtime"}}, **extra)
        started_at = time.time()
        ok = expect_aggregate(results, corelamo, f"{name}: counts", body, counts, total, wait_seconds=wait_seconds)
        elapsed_ms = (time.time() - started_at) * 1000
        status, reply = corelamo.call("aggregate", body)
        groups, got_total = groups_of(reply)
        got_averages = {key: values.get("runtime") for key, values in groups.items()}
        results.check(f"{name}: avg runtime per group", values_match(got_averages, averages)
                      and numbers_match(got_total.get("runtime"), total_average),
                      f"first differences: {[key for key in averages if not numbers_match(got_averages.get(key), averages[key])][:5]}")
        if ok:
            print(f"  [INFO] {len(counts)} groups in {elapsed_ms:.0f} ms (including polling)")

    check_by_country("movies per actor country")
    check_by_country("horror movies per actor country", movie_filter=lambda movie: movie["genre"].lower() == "horror",
                     filters={"kind": "movie", "genre": "Horror"})
    baltic = {"LV", "LT", "EE"}
    check_by_country("edge filter: movies with a Baltic actor, grouped by those actors only",
                     actor_filter=lambda actor: actor.get("country") in baltic,
                     edge_filters=[{"path": ACTED_IN, "where": {"country": {"OR": [{"exact": c} for c in sorted(baltic)]}}}])
    expect_aggregate(results, corelamo, "terms per genre (1% spelled in upper case, folded in)",
                     count_body(MOVIE_FILTER, [{"terms": {"field": "genre"}}]), expected.by_genre(), movie_count,
                     wait_seconds=wait_seconds)
    expect_aggregate(results, corelamo, f"histogram of runtime, interval {RUNTIME_INTERVAL}",
                     count_body(MOVIE_FILTER, [{"histogram": {"field": "runtime", "interval": RUNTIME_INTERVAL}}]),
                     expected.by_runtime_bucket(), movie_count, wait_seconds=wait_seconds)
    popular_actor = "a-0"
    popular_movies = expected.movies_of(popular_actor)
    expect_aggregate(results, corelamo, f"restrict to {popular_actor}'s {len(popular_movies)} movies, terms per genre",
                     count_body(MOVIE_FILTER, [{"terms": {"field": "genre"}}],
                                restrict={"from": [popular_actor], "direction": "in", "types": ["ACTED_IN"],
                                          "max_nodes": 100_000}),
                     expected.by_genre(lambda movie: movie["id"] in popular_movies), len(popular_movies),
                     wait_seconds=wait_seconds)

    section("scale: the newer features on generated data")
    existing_actors = expected.actor_by_id
    distinct_actors = defaultdict(set)
    for movie in movies:
        for edge in movie["relationships"]:
            if edge["target"] in existing_actors:
                distinct_actors[movie["genre"].lower()].add(edge["target"])
    genre_counts = Counter(movie["genre"].lower() for movie in movies)
    expect_aggregate(results, corelamo, "distinct_count of actors per genre through ACTED_IN (placeholders not counted)",
                     count_body(MOVIE_FILTER, [{"terms": {"field": "genre"}}],
                                {"x": {"distinct_count": {"path": ACTED_IN}}}),
                     {genre: len(distinct_actors.get(genre, ())) for genre in genre_counts},
                     len(set().union(*distinct_actors.values())), measure="x", wait_seconds=wait_seconds)
    top_three = dict(top_counts(genre_counts, 3))
    expect_aggregate(results, corelamo, "top 3 genres + Other",
                     count_body(MOVIE_FILTER, [{"terms": {"field": "genre", "size": 3, "other": True}}]),
                     {**top_three, "Other": movie_count - sum(top_three.values())}, movie_count, wait_seconds=wait_seconds)
    well_rated = Counter(movie["genre"].lower() for movie in movies if movie["rating"] >= 8.0)
    expect_aggregate(results, corelamo, "a measure filter: movies rated 8 or more, per genre",
                     count_body(MOVIE_FILTER, [{"terms": {"field": "genre"}}],
                                {"x": {"count": "*", "filter": {"rating": "8..11"}}}),
                     {genre: well_rated.get(genre, 0) for genre in genre_counts}, sum(well_rated.values()),
                     measure="x", wait_seconds=wait_seconds)
    runtime_ranked = sorted(genre_counts, key=lambda genre: sum(
        movie.get("runtime", 0) for movie in movies if movie["genre"].lower() == genre), reverse=True)
    status, reply = corelamo.call("aggregate", count_body(MOVIE_FILTER, [{"terms": {"field": "genre", "order": {
        "by": "measure", "measure": "runtime"}}}], {"runtime": {"sum": "runtime"}}))
    results.check("genres ordered by total runtime", status == 200 and ordered_keys(reply) == runtime_ranked,
                  f"expected {runtime_ranked}, got {ordered_keys(reply)}")

    moved = [dict(actor, country="LV") for actor in actors[:500]]
    status, reply = corelamo.call("replace", moved)
    results.check("replace 500 actors with country LV (new DocIds)", status == 200, describe(status, reply))
    for actor in moved:
        expected.actor_by_id[actor["id"]] = actor
    check_by_country("after replace, movies per actor country")
    deleted = [actor["id"] for actor in actors[500:1000]]
    status, reply = corelamo.call("delete", deleted, method="DELETE")
    results.check("delete 500 actors (their movies' edges now end at placeholders)", status == 200, describe(status, reply))
    for actor_id in deleted:
        expected.actor_by_id.pop(actor_id, None)
    check_by_country("after delete, movies per actor country")
    restart(corelamo, results)
    check_by_country("after restart, movies per actor country")


# ═════════════════════════════ graph/verify and repair (CHA-513) ═════════════════════════════
#
# verify compares the live graph with what it is built from: embedded edges with the documents'
# `relationships`, explicit edges with the graph journal (snapshot + WAL). Repair rebuilds the
# graph from those two, the same way a start does. A test can't make the graph drift from the
# outside, so these checks show that every database the run made is consistent after everything
# it went through (restarts, restore, unlinks, placeholders, replace and delete), and that verify and
# repair answer correctly.

def verify(corelamo, body=None):
    status, reply = corelamo.call("graph/verify", body)
    return status, reply, reply.get("data") or {}


def drift_counts(data):
    return {kind: ((data.get(kind) or {}).get("missing_from_graph"), (data.get(kind) or {}).get("extra_in_graph"))
            for kind in ("embedded", "explicit")}


def test_verify(databases_used, results):
    section("graph/verify and repair (CHA-513)")
    first = next(iter(databases_used.values()), None)
    if first is None:
        results.skip("graph/verify", "no section made a database to check")
        return
    status, reply, data = verify(first)
    if status in (404, 405):
        results.todo_check("graph/verify route exists", False, "CHA-513")
        return

    for name, corelamo in databases_used.items():
        status, reply, data = verify(corelamo)
        results.check(f"{name}: consistent (embedded and explicit edges match their sources)",
                      status == 200 and data.get("consistent") is True and data.get("repaired") is False,
                      f"{describe(status, reply)} drift {drift_counts(data)}")

    status, reply, data = verify(first)
    results.check("an empty body means a check without repair", status == 200 and data.get("repaired") is False,
                  describe(status, reply))
    status, reply, data = verify(first, {})
    results.check("{} means a check without repair", status == 200 and data.get("repaired") is False,
                  describe(status, reply))
    results.check("the reply has both kinds with counts and examples",
                  all(isinstance(data.get(kind), dict) and {"missing_from_graph", "extra_in_graph", "missing", "extra"}
                      <= set(data[kind]) for kind in ("embedded", "explicit")), json.dumps(data)[:300])
    status, reply, data = verify(first, {"repair": True})
    results.check("repair with nothing to fix: consistent, nothing rebuilt",
                  status == 200 and data.get("consistent") is True and data.get("repaired") is False,
                  describe(status, reply))
    for name, body in (("verify rejected: unknown field", {"fix": True}),
                       ("verify rejected: repair is not a bool", {"repair": "yes"})):
        status, reply, _ = verify(first, body)
        expect_status(results, name, status, reply, 400)

    # a repair must not lose anything: link an explicit edge, repair, and the edge is still there
    status, reply = first.call("graph/link", [{"from": "verify_a", "to": "verify_b", "type": "VERIFY"}])
    results.check("link verify_a -> verify_b", status == 200, describe(status, reply))
    status, reply, data = verify(first)
    results.check("still consistent right after a link (journal and graph agree)",
                  status == 200 and data.get("consistent") is True, f"drift {drift_counts(data)}")
    status, reply, data = verify(first, {"repair": True})
    results.check("repair keeps the new explicit edge",
                  status == 200 and any(edge["to"] == "verify_b" for edge in edges_of(first, "verify_a", relation_types=["VERIFY"])),
                  describe(status, reply))
    first.call("graph/unlink", [{"from": "verify_a", "to": "verify_b", "type": "VERIFY"}])
    status, reply, data = verify(first)
    results.check("still consistent after the unlink", status == 200 and data.get("consistent") is True,
                  f"drift {drift_counts(data)}")


# ═════════════════════════════ main ═════════════════════════════

def chosen_sections(only, skip):
    sections = only.split(",") if only else list(ALL_SECTIONS)
    unknown = [name for name in sections + (skip.split(",") if skip else []) if name not in ALL_SECTIONS]
    if unknown:
        raise SystemExit(f"[ERROR] unknown section(s) {unknown}; choose from {ALL_SECTIONS}")
    return [name for name in sections if not skip or name not in skip.split(",")]


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--base-url", default=DEFAULT_BASE_URL)
    parser.add_argument("--shards", type=int, default=DEFAULT_SHARD_COUNT, help="shard count of every test database")
    parser.add_argument("--only", help=f"comma-separated sections to run: {','.join(ALL_SECTIONS)}")
    parser.add_argument("--skip", help="comma-separated sections to leave out")
    parser.add_argument("--strict", action="store_true", help="count TODO checks (features not built yet) as failures")
    parser.add_argument("--keep", action="store_true", help="keep the test databases afterwards")
    parser.add_argument("--prefix", default="suite_", help="prefix of the test databases' names")
    parser.add_argument("--scale-movies", type=int, default=100_000)
    parser.add_argument("--scale-actors", type=int, default=20_000)
    parser.add_argument("--scale-max-cast", type=int, default=6)
    parser.add_argument("--seed", type=int, default=42)
    parser.add_argument("--token", help="X-Corelamo-Key, if auth is on")
    parser.add_argument("--user", help="log in with this user instead of passing --token")
    parser.add_argument("--password")
    arguments = parser.parse_args()

    sections = chosen_sections(arguments.only, arguments.skip)
    server = Corelamo(arguments.base_url, "", arguments.token)
    if arguments.user:
        server.login(arguments.user, arguments.password or "")
    databases = {name: server.other(f"{arguments.prefix}{name}")
                 for name in ("graph", "people", "movies", "search", "deletes", "measures", "sales", "scale")}
    results = Results(arguments.strict)
    shards = arguments.shards
    orders = make_orders()
    started = time.time()

    if "writes" in sections:
        test_writes(databases["graph"], results, shards)
    if "backup" in sections:
        test_backup(databases["graph"], results, shards, writes_ran="writes" in sections)
    if "walks" in sections or "restrict" in sections:
        setup_people(databases["people"], results, shards)
        if "walks" in sections:
            test_walks(databases["people"], results)
        if "restrict" in sections:
            test_restrict(databases["people"], results)
    if "aggregate" in sections or "terms" in sections:
        setup_movies(databases["movies"], results, shards, orders)
        if "terms" in sections:
            test_terms(databases["movies"], results, orders)
        if "aggregate" in sections:
            if "terms" in sections:  # terms deleted m2: put it back for the edge checks
                databases["movies"].call("insert", [MOVIES[1]])
            test_aggregate(databases["movies"], results)
    if "search" in sections:
        setup_search(databases["search"], results, shards)
        test_search(databases["search"], results)
    if "deletes" in sections:
        test_deletes(databases["deletes"], results, shards)
    if "measures" in sections:
        test_measures(databases["measures"], results, shards)
    if {"filters", "distinct", "shaping", "ordered", "auto", "calc", "subtotals", "planned"} & set(sections):
        setup_sales(databases["sales"], results, shards)
        if "filters" in sections:
            test_measure_filters(databases["sales"], results)
        if "distinct" in sections:
            test_distinct_count(databases["sales"], results)
        if "shaping" in sections:
            test_shaping(databases["sales"], results)
        if "ordered" in sections:
            test_first_last_and_date_range(databases["sales"], results)
        if "auto" in sections:
            test_auto_levels(databases["sales"], results)
        if "calc" in sections:
            test_calc(databases["sales"], results)
        if "subtotals" in sections:
            test_subtotals(databases["sales"], results)
        if "planned" in sections:
            test_planned(databases["sales"], results)
    if "scale" in sections:
        test_scale(databases["scale"], results, shards, arguments.scale_movies, arguments.scale_actors,
                   arguments.scale_max_cast, arguments.seed)
    if "verify" in sections:
        made = {"graph": {"writes", "backup"}, "people": {"walks", "restrict"}, "movies": {"aggregate", "terms"},
                "search": {"search"}, "deletes": {"deletes"}, "measures": {"measures"}, "sales": {"filters", "distinct", "shaping", "ordered", "auto", "calc", "subtotals", "planned"}, "scale": {"scale"}}
        test_verify({name: databases[name] for name, owners in made.items() if owners & set(sections)}, results)

    if not arguments.keep:
        for database in databases.values():
            drop_database(database)

    print(f"\n{results.passed} passed, {len(results.failed)} failed, {len(results.skipped)} skipped, "
          f"{len(results.todo)} todo  ({time.time() - started:.0f}s)")
    for name in results.failed:
        print(f"  failed: {name}")
    for name in results.todo:
        print(f"  todo:   {name}")
    sys.exit(1 if results.failed else 0)


if __name__ == "__main__":
    main()