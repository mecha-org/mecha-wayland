# `just` with no arguments lists the recipes.
default:
    @just --list

# Format every crate in the workspace.
fmt:
    cargo fmt --all

# Fail if any file is not formatted.
fmt-check:
    cargo fmt --all --check

# Run every test in the workspace.
test:
    cargo test --workspace

# Fail on any clippy warning.
clippy:
    cargo clippy --workspace --all-targets --all-features -- -D warnings

# What must pass before a commit: formatting, clippy, then tests.
check: fmt-check clippy test

# Install the git pre-commit hook.
setup:
    ln -sf ../../scripts/pre-commit.sh .git/hooks/pre-commit
    @echo "pre-commit hook installed"

# Run the resource bench on the Comet. Needs SYSROOT (aarch64 sysroot);
# COMET picks the host.
bench-comet *FILTER:
    scripts/bench-comet.sh {{FILTER}}
