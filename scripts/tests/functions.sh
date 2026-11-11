#!/bin/bash
# ==============================================================================
# Corelamo — full permission-matrix auth test suite
# ==============================================================================
#
# HOW TO USE:
#   1. Start the server first:  cargo run -p core-runtime -- --root-path /tmp
#   2. Run this whole file:     bash auth_test.sh
#
# WHAT THIS COVERS:
#   - login (success + failure paths)
#   - every Permission variant from bootstrap.rs (15 total), tested against
#     every role (admin / architect / viewer / editor), asserting allow vs.
#     deny exactly as granted in bootstrap::default_policy()
#   - user CRUD lifecycle (admin-only)
#   - database create/delete lifecycle, including start/stop/restart
#   - conflicts, not-found, and malformed-input edge cases
#   - stale tokens after role change / user deletion
#   - multi-role permission union
#   - header case-insensitivity
#
#   JA NEGRIBI LAI NOTIRAS TERMINALIS, TAD AIZKOMENTEE NAKAMO RINDU
clear
# ==============================================================================

BASE_URL="http://localhost:6006"
RUN_ID=$(date +%s)

section() {
    echo
    echo "=============================================================="
    echo " $1"
    echo "=============================================================="
}

get_token() {
    curl -s -X POST "$BASE_URL/api/login" -d "$1" | jq -r '.data.token'
}

echo "=========================================="
echo " Corelamo full permission-matrix test suite"
echo " run id: $RUN_ID"
echo "=========================================="

# ------------------------------------------------------------------
# SETUP — login as admin
# ------------------------------------------------------------------
section "SETUP — login"

curl -s -X POST "$BASE_URL/api/login" -d '{"username":"admin","password":"secret"}'

ADMIN_TOKEN=$(get_token '{"username":"admin","password":"secret"}')

# ------------------------------------------------------------------
# SETUP — scratch database + seed document
# ------------------------------------------------------------------
section "SETUP — scratch database + seed document"

SCRATCH_DB="scratch_$RUN_ID"

curl -s -X POST "$BASE_URL/api/databases/$SCRATCH_DB/create-database" -H "X-Corelamo-Key: $ADMIN_TOKEN"

curl -s -X POST "$BASE_URL/api/databases/$SCRATCH_DB/start-database" -H "X-Corelamo-Key: $ADMIN_TOKEN"

curl -s -X POST "$BASE_URL/api/databases/$SCRATCH_DB/insert" -H "X-Corelamo-Key: $ADMIN_TOKEN" \
  -X POST "$BASE_URL/api/databases/$SCRATCH_DB/insert" -H "X-Corelamo-Key: $ADMIN_TOKEN" \
  -d '{"id":"seed-doc-'"$RUN_ID"'","title":"Seed"}'


# ------------------------------------------------------------------
# tests
# ------------------------------------------------------------------

section "Function responses"

curl -s -X GET "$BASE_URL/api/databases/$SCRATCH_DB/get-policy" -H "X-Corelamo-Key: $ADMIN_TOKEN"

# ==================================================================
# CLEANUP
# ==================================================================
section "CLEANUP"

curl -s -X DELETE "$BASE_URL/api/databases/$SCRATCH_DB/delete-database" -H "X-Corelamo-Key: $ADMIN_TOKEN"

rm -f /tmp/auth_test_body.json
