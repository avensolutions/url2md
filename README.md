# build
cargo build
cargo build --release

# run
cargo run -- https://docs.databricks.com/api/workspace/postgres/generatedatabasecredential -o ./output
cargo run -- https://example.com -o ./output -r 2


./target/release/url2md \
https://docs.databricks.com/sap/en/lakehouse-monitoring \
-o ./output

# check (compile without producing binary - faster feedback)
cargo check

# tests (when you add tests)
cargo test

# linting
cargo clippy
cargo clippy -- -D warnings   # treat warnings as errors

# formatting
cargo fmt
cargo fmt -- --check          # check only, don't modify (good for CI)

# all-in-one pre-commit check
cargo fmt -- --check && cargo clippy -- -D warnings && cargo test