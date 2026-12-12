# List available recipes
default:
    @just --list

# Debug build
build:
    cargo build --workspace --locked

# Release build
release:
    cargo build --workspace --locked --release

# Run all tests
test:
    cargo test --workspace --locked

# Format all code
fmt:
    cargo fmt --all

# Check formatting without writing
fmt-check:
    cargo fmt --all --check

# Clippy with warnings as errors
lint:
    cargo clippy --workspace --locked --all-targets -- -D warnings

# Pre-commit gate: formatting, Clippy, all tests/doctests, and warning-free rustdoc
check: fmt-check lint test doc

# Check the hosted channel policy proofs and examples
verify-lean:
    cd verification && lake build Telegram

# Replay the executable Lean model against disposable hosted HTTP fixtures
verify-conformance: verify-lean
    #!/usr/bin/env bash
    set -euo pipefail
    (cd verification && lake build grant_cases)
    # Cargo normally succeeds when an exact filter matches no tests.
    cargo test --locked -p telegram-api --features service --lib -- \
        --ignored --exact service::accounts::tests::lean_grants::lean_grant_conformance \
        --format pretty --color never | \
        awk '{print} /^test result: ok\. 1 passed;/ {passed=1} END {exit !passed}'

# Run the MCP server binary
run:
    cargo run --locked -p telegram-connector --bin telegram-mcp

# Fresh security and full dependency declaration/source policy (tools installed separately)
security:
    cargo audit --deny unsound --deny yanked
    cargo deny --locked check sources advisories
    python3 scripts/check_dependency_policy.py

# Dependency policy's behavior fixtures (no dependency resolution required)
policy-test:
    python3 -m unittest discover -s scripts -p test_dependency_policy.py

# Warning-free public API documentation
doc:
    RUSTDOCFLAGS="-D warnings" cargo doc --workspace --locked --no-deps

# Public API documentation and executable examples
check-docs: doc
    cargo test --workspace --locked --doc
