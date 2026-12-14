#!/usr/bin/env bash
set -euo pipefail
umask 077
cd "$(dirname "$0")/.."
core="${DISCOURSE_SOURCE:-$HOME/discourse/discourse}"
dv_bin="${DV_BIN:-$HOME/discourse/dv/dv}"
agent="${DISCORD_MIGRATION_TEST_AGENT:-discord-migration-test}"
gems="${DISCOURSE_MIGRATIONS_TEST_GEMS:-/tmp/discord-intermediate-gems}"
expected=$(python3 -c 'import json; print(json.load(open("vendor/discourse/schema.json"))["revision"])')
if [[ "$(git -C "$core" rev-parse HEAD)" != "$expected" ]]; then
  echo "Native reader source must be at $expected; set DISCOURSE_SOURCE to that checkout." >&2
  exit 1
fi
if [[ -n "$(git -C "$core" status --porcelain -- migrations)" ]]; then
  echo "Native reader source has local migration changes; use a clean pinned checkout." >&2
  exit 1
fi
mkdir -p artifacts
scratch=$(mktemp -d "$PWD/artifacts/intermediate-XXXXXXXX")
container_root="/tmp/$(basename "$scratch")"
cargo build --locked
DISCORD_INTERMEDIATE_TEST_OUTPUT="$scratch/converted" python3 -m unittest discover -s tests/intermediate -v
"$dv_bin" run --name "$agent" -- mkdir -p "$container_root"
"$dv_bin" copy "$core/migrations/core" "$agent:$container_root/core"
"$dv_bin" copy "$core/migrations/importer/lib/migrations/importer" "$agent:$container_root/importer"
"$dv_bin" copy "$scratch/converted" "$agent:$container_root/converted"
"$dv_bin" copy scripts/check_intermediate.rb "$agent:$container_root/check.rb"
bundle_gems=$("$dv_bin" run --name "$agent" -- bundle exec ruby -e 'puts Gem.path.join(File::PATH_SEPARATOR)')
"$dv_bin" run --name "$agent" -- ruby "$container_root/check.rb" "$gems" "$container_root/core" "$container_root/importer" "$container_root/converted" "$bundle_gems" | tee "$scratch/native-reader.json"
printf 'Native reader evidence: %s\n' "$scratch"
