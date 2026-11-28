# sdlc plugin — dev recipes
set fallback := true
set shell := ["bash", "-euo", "pipefail", "-c"]

# Start Gemini in YOLO approval mode
gemini:
    @agy --model top --dangerously-skip-permissions

# Start Claude (Opus) in auto permission mode with this plugin loaded
opus: build
    @claude --permission-mode auto --model opus --plugin-dir plugin

# Start Claude (Fable) in auto permission mode with this plugin loaded
fable: build
    @claude --permission-mode auto --model fable --plugin-dir plugin

# Build the release binary into plugin/bin/sdlc (gitignored), so local runs never download one
build:
    @cargo build --release -p sdlc && cp target/release/sdlc plugin/bin/sdlc

# Run the test suite
test:
    @cargo test --workspace

# Lint and format check
lint:
    @cargo clippy --workspace --all-targets -- -D warnings && cargo fmt --all --check

# Install the git pre-commit hooks
hooks:
    @pre-commit install

# Run every pre-commit hook against the whole tree
precommit:
    @pre-commit run --all-files

# Full gate: tests, lint, plugin manifest
check: test lint
    @claude plugin validate --strict plugin && claude plugin validate --strict .
