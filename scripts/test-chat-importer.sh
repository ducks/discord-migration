#!/usr/bin/env bash
set -euo pipefail
umask 077
cd "$(dirname "$0")/.."
dv_bin="${DV_BIN:-$HOME/discourse/dv/dv}"
agent="${DISCORD_MIGRATION_TEST_AGENT:-discord-migration-test}"
mkdir -p artifacts
scratch=$(mktemp -d "$PWD/artifacts/chat-XXXXXXXX")
container_root="/tmp/$(basename "$scratch")"
DISCORD_MIGRATION_CHAT_BUNDLE="$scratch/bundle" cargo test --locked --test chat
"$dv_bin" copy importer "$agent:$container_root"
"$dv_bin" copy "$scratch/bundle" "$agent:$container_root/bundle"
"$dv_bin" copy "$scratch/bundle-text" "$agent:$container_root/bundle-text"
"$dv_bin" copy "$(command -v minio)" "$agent:/tmp/discord-migration-minio"
"$dv_bin" run --name "$agent" -- env DISCORD_MIGRATION_SQLITE_LIB=/tmp/discord-index-gems/gems/sqlite3-2.9.6-x86_64-linux-gnu/lib LOAD_PLUGINS=1 "DISCORD_MIGRATION_CHAT_BUNDLE=$container_root/bundle" bundle exec rspec "$container_root/chat_spec.rb"
printf 'Chat test artifacts: %s\n' "$scratch"
