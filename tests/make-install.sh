#!/bin/sh
# Cargo の出力先を変更し、古い target/release のファイルを取り違えないことを確認する。
set -eu
make_cmd=$1
makefile=$PWD/Makefile
fixture=$(mktemp -d)
trap 'rm -rf "$fixture"' 0
trap 'exit 1' HUP INT TERM
cd "$fixture"
unset CARGO_TARGET_DIR CARGO_BUILD_TARGET_DIR
mkdir -p src target/release .cargo
cat >Cargo.toml <<'TOML'
[package]
name = "git-sc"
version = "0.1.0"
edition = "2024"
[features]
apple-ai = []
TOML
cat >.cargo/config.toml <<'TOML'
[build]
target-dir = "build cache"
TOML
printf '%s\n' 'fn main() { println!("fresh"); }' >src/main.rs
printf '%s\n' 'stale' >target/release/git-sc
cargo generate-lockfile --offline

install_fixture() {
    "$make_cmd" -f "$makefile" install SYSTEM_TOOLS=1 CARGO_FLAGS=--locked INSTALL_PATH="$fixture/bin dir"
}

install_fixture
installed="$fixture/bin dir/git-sc"
test "$("$installed")" = fresh

# ロックファイルがなければビルドを中止し、インストール済みのバイナリを保持する。
rm Cargo.lock
if install_fixture >failure.log 2>&1; then
    exit 1
fi
test "$("$installed")" = fresh
