#!/usr/bin/env bash
set -euo pipefail
umask 077
cd "$(dirname "$0")/.."
core="${DISCOURSE_SOURCE:-$HOME/discourse/discourse}"
dv_bin="${DV_BIN:-$HOME/discourse/dv/dv}"
agent="${DISCORD_MIGRATION_TEST_AGENT:-discord-migration-test}"
mkdir -p artifacts
scratch=$(mktemp -d "$PWD/artifacts/native-loader-XXXXXXXX")
remote="/tmp/$(basename "$scratch")"
cargo build --locked
replay_args=()
if [[ "${NATIVE_HISTORY_MESSAGES:-0}" != 0 ]]; then
  python3 scripts/synthetic_history.py --output "$scratch/history" --messages "$NATIVE_HISTORY_MESSAGES" --seed 3
  replay_args=(--history "$scratch/history/history.sqlite")
fi
python3 scripts/replay.py --output "$scratch/replay" "${replay_args[@]}"
python3 scripts/native_fixture.py "$scratch/replay/bundle"
python3 scripts/convert_intermediate.py --bundle "$scratch/replay/bundle" --output "$scratch/native" --validator target/debug/discord-migration
python3 scripts/prepare_native.py --bundle "$scratch/replay/bundle" --artifact "$scratch/native" --output "$scratch/prepared" --validator target/debug/discord-migration
python3 scripts/native_runtime.py --core "$core" --output "$scratch/runtime"
"$dv_bin" run --name "$agent" -- mkdir -p "$remote"
"$dv_bin" copy importer "$agent:$remote/importer"
"$dv_bin" copy "$scratch/prepared" "$agent:$remote/prepared"
"$dv_bin" copy "$scratch/runtime" "$agent:$remote/runtime"
"$dv_bin" copy "$(command -v minio)" "$agent:/tmp/discord-migration-minio"
"$dv_bin" run --name "$agent" -- env DISCORD_MIGRATION_SQLITE_LIB=/tmp/discord-index-gems/gems/sqlite3-2.9.6-x86_64-linux-gnu/lib LOAD_PLUGINS=1 "DISCORD_NATIVE_PREPARED=$remote/prepared" "DISCORD_NATIVE_RUNTIME=$remote/runtime" "DISCORD_NATIVE_SQLITE_LIB=/tmp/discord-intermediate-gems/gems/extralite-bundle-3.1.1/lib" bundle exec rspec "$remote/importer/native_spec.rb" --format progress --format json --out "$remote/results.json"
"$dv_bin" run --name "$agent" -- cat "$remote/results.json" > "$scratch/results.json"
printf 'Native loader evidence: %s\n' "$scratch"
