#!/usr/bin/env bash
set -euo pipefail
umask 077
cd "$(dirname "$0")/.."
dv_bin="${DV_BIN:-$HOME/discourse/dv/dv}"
agent="${DISCORD_MIGRATION_TEST_AGENT:-discord-migration-test}"
mkdir -p artifacts
scratch=$(mktemp -d "$PWD/artifacts/importer-XXXXXXXX")
container_root="/tmp/$(basename "$scratch")"
cargo build --locked
python3 scripts/synthetic_history.py --output "$scratch/history" --messages 240 --seed 3
python3 scripts/replay.py --output "$scratch/replay" --history "$scratch/history/history.sqlite"
DISCORD_MIGRATION_FIXTURE_BUNDLE="$scratch/bundle" cargo test --locked --test bundle
"$dv_bin" copy importer "$agent:$container_root"
"$dv_bin" copy "$scratch/replay/bundle" "$agent:$container_root/replay-bundle"
"$dv_bin" copy "$scratch/bundle" "$agent:$container_root/bundle"
"$dv_bin" copy "$scratch/bundle-text" "$agent:$container_root/bundle-text"
"$dv_bin" copy "$(command -v minio)" "$agent:/tmp/discord-migration-minio"
"$dv_bin" run --name "$agent" -- env DISCORD_MIGRATION_SQLITE_LIB=/tmp/discord-index-gems/gems/sqlite3-2.9.6-x86_64-linux-gnu/lib LOAD_PLUGINS=1 "DISCORD_MIGRATION_REPLAY_BUNDLE=$container_root/replay-bundle" "DISCORD_MIGRATION_TEST_BUNDLE=$container_root/bundle" bundle exec rspec "$container_root/import_spec.rb" "$container_root/secure_media_spec.rb" "$container_root/fidelity_spec.rb" "$container_root/claim_spec.rb" "$container_root/compatibility_spec.rb"
printf 'Test artifacts: %s\n' "$scratch"
if [[ "${DISCORD_MIGRATION_RECOVERY_DRILL:-0}" == 1 ]]; then
  "$dv_bin" run --name "$agent" -- env DISCORD_MIGRATION_SQLITE_LIB=/tmp/discord-index-gems/gems/sqlite3-2.9.6-x86_64-linux-gnu/lib "DISCORD_MIGRATION_TEST_BUNDLE=$container_root/bundle" bundle exec ruby "$container_root/recovery_drill.rb" | tee "$scratch/recovery.json"
fi
