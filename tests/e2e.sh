#!/usr/bin/env bash
# E2E tests for sqlite-incremental-backup
# Dependencies: bash, sqlite3 CLI, cargo (to build the binary)
set -euo pipefail

# --- Configuration ---
SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
PROJECT_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
BINARY="$PROJECT_ROOT/target/debug/sqlite-backup"
TEST_TMPDIR=""

# --- Colors for output ---
RED='\033[0;31m'
GREEN='\033[0;32m'
YELLOW='\033[1;33m'
NC='\033[0m' # No Color

# --- Counters ---
TESTS_RUN=0
TESTS_PASSED=0
TESTS_FAILED=0

# --- Helpers ---
log() { echo -e "${YELLOW}[INFO]${NC} $*"; }

assert_eq() {
    local desc="$1" expected="$2" actual="$3"
    TESTS_RUN=$((TESTS_RUN + 1))
    if [[ "$expected" == "$actual" ]]; then
        echo -e "  ${GREEN}PASS${NC}: $desc"
        TESTS_PASSED=$((TESTS_PASSED + 1))
    else
        echo -e "  ${RED}FAIL${NC}: $desc"
        echo -e "         expected: '$expected'"
        echo -e "         actual:   '$actual'"
        TESTS_FAILED=$((TESTS_FAILED + 1))
    fi
}

assert_contains() {
    local desc="$1" output="$2" needle="$3"
    TESTS_RUN=$((TESTS_RUN + 1))
    if [[ "$output" == *"$needle"* ]]; then
        echo -e "  ${GREEN}PASS${NC}: $desc"
        TESTS_PASSED=$((TESTS_PASSED + 1))
    else
        echo -e "  ${RED}FAIL${NC}: $desc"
        echo -e "         output does not contain: '$needle'"
        echo -e "         output was: '$output'"
        TESTS_FAILED=$((TESTS_FAILED + 1))
    fi
}

assert_not_contains() {
    local desc="$1" output="$2" needle="$3"
    TESTS_RUN=$((TESTS_RUN + 1))
    if [[ "$output" != *"$needle"* ]]; then
        echo -e "  ${GREEN}PASS${NC}: $desc"
        TESTS_PASSED=$((TESTS_PASSED + 1))
    else
        echo -e "  ${RED}FAIL${NC}: $desc"
        echo -e "         output unexpectedly contains: '$needle'"
        TESTS_FAILED=$((TESTS_FAILED + 1))
    fi
}

assert_exit_code() {
    local desc="$1" expected="$2" actual="$3"
    TESTS_RUN=$((TESTS_RUN + 1))
    if [[ "$expected" == "$actual" ]]; then
        echo -e "  ${GREEN}PASS${NC}: $desc"
        TESTS_PASSED=$((TESTS_PASSED + 1))
    else
        echo -e "  ${RED}FAIL${NC}: $desc"
        echo -e "         expected exit code: $expected, actual: $actual"
        TESTS_FAILED=$((TESTS_FAILED + 1))
    fi
}

assert_file_exists() {
    local desc="$1" filepath="$2"
    TESTS_RUN=$((TESTS_RUN + 1))
    if [[ -f "$filepath" ]]; then
        echo -e "  ${GREEN}PASS${NC}: $desc"
        TESTS_PASSED=$((TESTS_PASSED + 1))
    else
        echo -e "  ${RED}FAIL${NC}: $desc (file not found: $filepath)"
        TESTS_FAILED=$((TESTS_FAILED + 1))
    fi
}

assert_dir_exists() {
    local desc="$1" dirpath="$2"
    TESTS_RUN=$((TESTS_RUN + 1))
    if [[ -d "$dirpath" ]]; then
        echo -e "  ${GREEN}PASS${NC}: $desc"
        TESTS_PASSED=$((TESTS_PASSED + 1))
    else
        echo -e "  ${RED}FAIL${NC}: $desc (dir not found: $dirpath)"
        TESTS_FAILED=$((TESTS_FAILED + 1))
    fi
}

run_cmd() {
    local output rc
    output=$("$@" 2>&1) && rc=0 || rc=$?
    echo "$output"
    return $rc
}

# Create a test SQLite DB with some data
create_test_db() {
    local dbpath="$1" rows="${2:-100}"
    sqlite3 "$dbpath" "CREATE TABLE users (id INTEGER PRIMARY KEY, name TEXT, email TEXT, created_at TEXT); CREATE INDEX idx_users_email ON users(email);"
    local i
    for ((i = 1; i <= rows; i++)); do
        sqlite3 "$dbpath" "INSERT INTO users VALUES ($i, 'user$i', 'user$i@example.com', datetime('now', '-$i days'));"
    done
}

# Modify a test DB to generate page changes
modify_test_db() {
    local dbpath="$1" extra_rows="${2:-10}"
    local i
    for ((i = 1; i <= extra_rows; i++)); do
        sqlite3 "$dbpath" "INSERT OR IGNORE INTO users VALUES ($((10000 + i)), 'new_user$i', 'new$i@test.org', datetime('now'));"
    done
    sqlite3 "$dbpath" "UPDATE users SET name = 'updated_' || name WHERE id % 3 = 0;"
}

# Get row count from a SQLite DB
row_count() {
    sqlite3 "$1" "SELECT COUNT(*) FROM users;"
}

# --- Setup & Teardown ---
setup() {
    log "Building debug binary..."
    cd "$PROJECT_ROOT"
    cargo build --quiet 2>&1
    TEST_TMPDIR="$(mktemp -d)"
    log "Test temp dir: $TEST_TMPDIR"
}

teardown() {
    if [[ -n "${TEST_TMPDIR:-}" && -d "$TEST_TMPDIR" ]]; then
        rm -rf "$TEST_TMPDIR"
    fi
}

# =====================================================================
# TEST CASES
# =====================================================================

test_full_backup_creates_files() {
    echo "===> test_full_backup_creates_files"
    local db="$TEST_TMPDIR/full_test.db"
    create_test_db "$db" 50

    local output
    output=$(run_cmd "$BINARY" "$db" backup)

    local backup_dir="${db}-backup"
    assert_dir_exists "backup directory created" "$backup_dir"
    assert_file_exists "manifest.json exists" "$backup_dir/manifest.json"

    # Should have exactly 1 full backup, 0 deltas
    local full_count delta_count
    full_count=$(ls "$backup_dir/full/" 2>/dev/null | wc -l | tr -d ' ')
    delta_count=$(ls "$backup_dir/delta/" 2>/dev/null | wc -l | tr -d ' ') || true
    assert_eq "exactly 1 full backup file" "1" "$full_count"
    assert_eq "no delta files yet" "0" "$delta_count"

    assert_contains "output mentions full backup" "$output" "full"
    echo ""
}

test_incremental_backup_after_change() {
    echo "===> test_incremental_backup_after_change"
    local db="$TEST_TMPDIR/incr_test.db"
    create_test_db "$db" 50

    # Full backup
    run_cmd "$BINARY" "$db" backup >/dev/null

    # Modify data
    modify_test_db "$db" 20

    # Incremental backup
    local output
    output=$(run_cmd "$BINARY" "$db" backup)

    local backup_dir="${db}-backup"
    local full_count delta_count
    full_count=$(ls "$backup_dir/full/" 2>/dev/null | wc -l | tr -d ' ')
    delta_count=$(ls "$backup_dir/delta/" 2>/dev/null | wc -l | tr -d ' ') || true
    assert_eq "still 1 full backup" "1" "$full_count"
    assert_eq "1 delta created" "1" "$delta_count"
    assert_contains "output mentions incremental/delta" "$output" "delta"
    echo ""
}

test_multiple_incrementals() {
    echo "===> test_multiple_incrementals"
    local db="$TEST_TMPDIR/multi_incr.db"
    create_test_db "$db" 30

    run_cmd "$BINARY" "$db" backup >/dev/null  # full #1

    local i
    for i in 1 2 3; do
        modify_test_db "$db" 5
        run_cmd "$BINARY" "$db" backup >/dev/null  # delta #$i
    done

    local backup_dir="${db}-backup"
    local full_count delta_count
    full_count=$(ls "$backup_dir/full/" 2>/dev/null | wc -l | tr -d ' ')
    delta_count=$(ls "$backup_dir/delta/" 2>/dev/null | wc -l | tr -d ' ') || true

    assert_eq "1 full backup" "1" "$full_count"
    assert_eq "3 deltas created" "3" "$delta_count"
    echo ""
}

test_restore_latest() {
    echo "===> test_restore_latest"
    local db="$TEST_TMPDIR/restore_latest.db"
    create_test_db "$db" 50
    local original_count
    original_count=$(row_count "$db")

    run_cmd "$BINARY" "$db" backup >/dev/null

    modify_test_db "$db" 15
    local modified_count
    modified_count=$(row_count "$db")

    run_cmd "$BINARY" "$db" backup >/dev/null

    # Restore to latest (should match modified state)
    local restored="$TEST_TMPDIR/restored_latest.db"
    local output
    output=$(run_cmd "$BINARY" "$db" restore --output "$restored")

    assert_file_exists "restored file exists" "$restored"
    local restored_count
    restored_count=$(row_count "$restored")
    assert_eq "restored row count matches latest backup" "$modified_count" "$restored_count"
    assert_contains "restore output mentions path" "$output" "Restored"
    echo ""
}

test_restore_to_specific_id() {
    echo "===> test_restore_to_specific_id"
    local db="$TEST_TMPDIR/restore_id.db"
    create_test_db "$db" 40
    local count_after_create
    count_after_create=$(row_count "$db")

    run_cmd "$BINARY" "$db" backup >/dev/null  # backup #1 (full)

    # Capture backup ID from status
    local status_output
    status_output=$("$BINARY" "$db" status 2>&1)
    local first_backup_id
    first_backup_id=$(echo "$status_output" | grep '^#' | head -1 | awk '{print $1}' | tr -d '#')

    modify_test_db "$db" 10
    run_cmd "$BINARY" "$db" backup >/dev/null  # backup #2 (delta)

    # Restore to first backup ID
    local restored="$TEST_TMPDIR/restored_id.db"
    run_cmd "$BINARY" "$db" restore --target-id "$first_backup_id" --output "$restored" >/dev/null

    local restored_count
    restored_count=$(row_count "$restored")
    assert_eq "restored to backup #1 has original row count" "$count_after_create" "$restored_count"
    echo ""
}

test_status_command() {
    echo "===> test_status_command"
    local db="$TEST_TMPDIR/status_test.db"
    create_test_db "$db" 20

    run_cmd "$BINARY" "$db" backup >/dev/null

    modify_test_db "$db" 5
    run_cmd "$BINARY" "$db" backup >/dev/null

    local output
    output=$(run_cmd "$BINARY" "$db" status)

    assert_contains "status shows backup history" "$output" "ID"
    assert_contains "status shows type info" "$output" "Type"
    # Should show both full and delta entries
    assert_contains "status shows full entry" "$output" "full"
    assert_contains "status shows delta entry" "$output" "delta"
    echo ""
}

test_verify_command() {
    echo "===> test_verify_command"
    local db="$TEST_TMPDIR/verify_test.db"
    create_test_db "$db" 30

    run_cmd "$BINARY" "$db" backup >/dev/null
    modify_test_db "$db" 5
    run_cmd "$BINARY" "$db" backup >/dev/null

    # Verify latest only
    local output
    output=$(run_cmd "$BINARY" "$db" verify)
    assert_contains "verify passes for valid backups" "$output" "OK"

    # Verify all
    output=$(run_cmd "$BINARY" "$db" verify --all)
    assert_contains "verify --all passes" "$output" "OK"
    echo ""
}

test_no_changes_detection() {
    echo "===> test_no_changes_detection"
    local db="$TEST_TMPDIR/nochange_test.db"
    create_test_db "$db" 25

    run_cmd "$BINARY" "$db" backup >/dev/null

    # Backup again without any changes
    local output
    output=$(run_cmd "$BINARY" "$db" backup)
    assert_contains "backup succeeds on unchanged db" "$output" "Backup created"
    echo ""
}

test_delta_chain_rotation() {
    echo "===> test_delta_chain_rotation"
    local db="$TEST_TMPDIR/rotation_test.db"
    create_test_db "$db" 20

    # Set max delta chain to 2, so every 3rd backup forces a full
    run_cmd "$BINARY" "$db" --max-delta-chain 2 backup >/dev/null  # full #1

    local i
    for i in 1 2; do
        modify_test_db "$db" 3
        run_cmd "$BINARY" "$db" --max-delta-chain 2 backup >/dev/null  # delta #$i
    done

    local backup_dir="${db}-backup"
    local full_count delta_count
    full_count=$(ls "$backup_dir/full/" 2>/dev/null | wc -l | tr -d ' ')
    delta_count=$(ls "$backup_dir/delta/" 2>/dev/null | wc -l | tr -d ' ') || true

    assert_eq "1 full backup (chain not exceeded yet)" "1" "$full_count"
    assert_eq "2 deltas" "2" "$delta_count"

    # One more backup should trigger a new full backup (chain would be 3 > max 2)
    modify_test_db "$db" 3
    run_cmd "$BINARY" "$db" --max-delta-chain 2 backup >/dev/null  # should be full #2

    full_count=$(ls "$backup_dir/full/" 2>/dev/null | wc -l | tr -d ' ')
    delta_count=$(ls "$backup_dir/delta/" 2>/dev/null | wc -l | tr -d ' ') || true
    assert_eq "2 full backups after rotation" "2" "$full_count"
    assert_eq "deltas preserved after rotation" "2" "$delta_count"
    echo ""
}

test_compression_level_option() {
    echo "===> test_compression_level_option"
    local db="$TEST_TMPDIR/compression_test.db"
    create_test_db "$db" 50

    run_cmd "$BINARY" "$db" --compression-level 1 backup >/dev/null
    modify_test_db "$db" 10

    # Should not error with valid compression level
    local output rc
    output=$("$BINARY" "$db" --compression-level 21 backup 2>&1) && rc=0 || rc=$?
    assert_exit_code "high compression level accepted" "0" "$rc"
    echo ""
}

test_empty_database_backup() {
    echo "===> test_empty_database_backup"
    local db="$TEST_TMPDIR/empty_test.db"
    sqlite3 "$db" "CREATE TABLE empty_table (id INTEGER PRIMARY KEY);"

    local output rc
    output=$("$BINARY" "$db" backup 2>&1) && rc=0 || rc=$?
    assert_exit_code "empty DB backup succeeds" "0" "$rc"

    local backup_dir="${db}-backup"
    assert_file_exists "manifest created for empty DB" "$backup_dir/manifest.json"
    echo ""
}

test_nonexistent_database_fails() {
    echo "===> test_nonexistent_database_fails"
    local db="$TEST_TMPDIR/no_such_database.db"

    local output rc
    output=$("$BINARY" "$db" backup 2>&1) && rc=0 || rc=$?
    assert_exit_code "non-existent DB returns error" "1" "$rc"
    assert_contains "error message for missing DB" "$output" "not found"
    echo ""
}

test_restore_without_backups_fails() {
    echo "===> test_restore_without_backups_fails"
    local db="$TEST_TMPDIR/nobackup_test.db"
    create_test_db "$db" 5

    local output rc
    output=$("$BINARY" "$db" restore 2>&1) && rc=0 || rc=$?
    assert_exit_code "restore without backups fails" "1" "$rc"
    assert_contains "error mentions no backups" "$output" "no backups"
    echo ""
}

test_status_without_backups() {
    echo "===> test_status_without_backups"
    local db="$TEST_TMPDIR/nostatus_test.db"
    create_test_db "$db" 5

    local output
    output=$(run_cmd "$BINARY" "$db" status)
    assert_contains "status shows no backups message" "$output" "No backups"
    echo ""
}

test_verify_without_backups_fails() {
    echo "===> test_verify_without_backups_fails"
    local db="$TEST_TMPDIR/noverify_test.db"
    create_test_db "$db" 5

    local output rc
    output=$("$BINARY" "$db" verify 2>&1) && rc=0 || rc=$?
    assert_exit_code "verify without backups fails" "1" "$rc"
    echo ""
}

test_default_command_is_backup() {
    echo "===> test_default_command_is_backup"
    local db="$TEST_TMPDIR/default_cmd.db"
    create_test_db "$db" 10

    # Running without explicit subcommand should default to backup
    local output rc
    output=$("$BINARY" "$db" 2>&1) && rc=0 || rc=$?
    assert_exit_code "default command (no subcommand) succeeds" "0" "$rc"

    local backup_dir="${db}-backup"
    assert_dir_exists "backup dir created by default command" "$backup_dir"
    echo ""
}

test_verbose_flag_does_not_crash() {
    echo "===> test_verbose_flag_does_not_crash"
    local db="$TEST_TMPDIR/verbose_test.db"
    create_test_db "$db" 10

    local output rc
    output=$("$BINARY" "$db" -v backup 2>&1) && rc=0 || rc=$?
    assert_exit_code "-v flag works" "0" "$rc"

    output=$("$BINARY" "$db" -vv backup 2>&1) && rc=0 || rc=$?
    assert_exit_code "-vv flag works" "0" "$rc"

    output=$("$BINARY" "$db" -vvv backup 2>&1) && rc=0 || rc=$?
    assert_exit_code "-vvv flag works" "0" "$rc"
    echo ""
}

test_roundtrip_data_integrity() {
    echo "===> test_roundtrip_data_integrity"
    local db="$TEST_TMPDIR/roundtrip.db"
    create_test_db "$db" 100

    # Record original data checksum
    local original_hash
    original_hash=$(sqlite3 "$db" "SELECT group_concat(hex(name), '|') FROM users ORDER BY id;")
    local original_count
    original_count=$(row_count "$db")

    # Backup
    run_cmd "$BINARY" "$db" backup >/dev/null

    # Modify heavily
    modify_test_db "$db" 50
    run_cmd "$BINARY" "$db" backup >/dev/null

    # Restore to first backup (the clean 100-row state)
    local restored="$TEST_TMPDIR/roundtrip_restored.db"
    run_cmd "$BINARY" "$db" restore --target-id 1 --output "$restored" >/dev/null

    local restored_hash restored_count
    restored_hash=$(sqlite3 "$restored" "SELECT group_concat(hex(name), '|') FROM users ORDER BY id;")
    restored_count=$(row_count "$restored")

    assert_eq "roundtrip row count matches" "$original_count" "$restored_count"
    assert_eq "roundtrip data content matches" "$original_hash" "$restored_hash"
    echo ""
}

test_wal_mode_database() {
    echo "===> test_wal_mode_database"
    local db="$TEST_TMPDIR/wal_test.db"
    create_test_db "$db" 30

    # Enable WAL mode
    sqlite3 "$db" "PRAGMA journal_mode=WAL;"

    local output rc
    output=$("$BINARY" "$db" backup 2>&1) && rc=0 || rc=$?
    assert_exit_code "WAL mode backup succeeds" "0" "$rc"

    local backup_dir="${db}-backup"
    assert_file_exists "backup created from WAL mode DB" "$backup_dir/manifest.json"
    echo ""
}

# =====================================================================
# MAIN
# =====================================================================

main() {
    setup
    trap teardown EXIT

    echo "============================================"
    echo "  sqlite-incremental-backup E2E Tests"
    echo "============================================"
    echo ""

    test_full_backup_creates_files
    test_incremental_backup_after_change
    test_multiple_incrementals
    test_restore_latest
    test_restore_to_specific_id
    test_status_command
    test_verify_command
    test_no_changes_detection
    test_delta_chain_rotation
    test_compression_level_option
    test_empty_database_backup
    test_nonexistent_database_fails
    test_restore_without_backups_fails
    test_status_without_backups
    test_verify_without_backups_fails
    test_default_command_is_backup
    test_verbose_flag_does_not_crash
    test_roundtrip_data_integrity
    test_wal_mode_database

    echo "============================================"
    echo -e "  Results: ${GREEN}$TESTS_PASSED passed${NC}, ${RED}$TESTS_FAILED failed${NC}, $TESTS_RUN total"
    echo "============================================"

    if [[ "$TESTS_FAILED" -gt 0 ]]; then
        exit 1
    fi
}

main "$@"
