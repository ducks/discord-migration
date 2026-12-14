#!/usr/bin/env bash
set -euo pipefail
umask 077
cd "$(dirname "$0")/.."
: "${PACKAGE:?Set PACKAGE to the candidate tar.gz}"
package=$(realpath "$PACKAGE")
dv_bin="${DV_BIN:-$HOME/discourse/dv/dv}"
agent="${DISCORD_MIGRATION_TEST_AGENT:-discord-migration-test}"
mkdir -p artifacts
scratch=$(mktemp -d "$PWD/artifacts/package-replay-XXXXXXXX")
python3 scripts/package.py --verify "$package"
python3 - "$package" "$scratch" <<'PY'
import sys, tarfile
from pathlib import Path
with tarfile.open(sys.argv[1]) as archive:
    archive.extractall(Path(sys.argv[2])/'unpacked', filter='data')
PY
roots=("$scratch"/unpacked/*)
[[ "${#roots[@]}" == 1 ]]
root="${roots[0]}"
binary="$root/bin/discord-migration"
source="$root/source"
# From this point all migration code and fixtures come from the candidate.
python3 "$source/scripts/synthetic_history.py" --output "$scratch/history" --messages 240 --seed 3
python3 "$source/scripts/replay.py" --output "$scratch/replay" --history "$scratch/history/history.sqlite" --binary "$binary"
python3 "$source/scripts/convert_intermediate.py" --bundle "$scratch/replay/bundle" --output "$scratch/converted" --validator "$binary"
container_root="/tmp/$(basename "$scratch")"
"$dv_bin" run --name "$agent" -- mkdir -p "$container_root"
"$dv_bin" copy "$source/importer" "$agent:$container_root/importer"
"$dv_bin" copy "$scratch/replay/bundle" "$agent:$container_root/bundle"
"$dv_bin" copy "$(command -v minio)" "$agent:/tmp/discord-migration-minio"
"$dv_bin" run --name "$agent" -- env DISCORD_MIGRATION_SQLITE_LIB=/tmp/discord-index-gems/gems/sqlite3-2.9.6-x86_64-linux-gnu/lib LOAD_PLUGINS=1 "DISCORD_MIGRATION_PACKAGE_BUNDLE=$container_root/bundle" "DISCORD_MIGRATION_PACKAGE_REPORT=$container_root/report.json" bundle exec rspec "$container_root/importer/package_spec.rb"
"$dv_bin" run --name "$agent" -- cat "$container_root/report.json" > "$scratch/target-report.json"
if [[ "${PACKAGE_NATIVE:-0}" == 1 ]]; then
  cp -R "$scratch/replay/bundle" "$scratch/native-source"
  python3 "$source/scripts/native_fixture.py" "$scratch/native-source"
  python3 "$source/scripts/convert_intermediate.py" --bundle "$scratch/native-source" --output "$scratch/native-artifact" --validator "$binary"
  python3 "$source/scripts/prepare_native.py" --bundle "$scratch/native-source" --artifact "$scratch/native-artifact" --output "$scratch/native-prepared" --validator "$binary"
  python3 "$source/scripts/native_runtime.py" --core "${DISCOURSE_SOURCE:-$HOME/discourse/discourse}" --output "$scratch/runtime"
  "$dv_bin" copy "$scratch/native-prepared" "$agent:$container_root/native-prepared"
  "$dv_bin" copy "$scratch/runtime" "$agent:$container_root/runtime"
  "$dv_bin" run --name "$agent" -- env DISCORD_MIGRATION_SQLITE_LIB=/tmp/discord-index-gems/gems/sqlite3-2.9.6-x86_64-linux-gnu/lib LOAD_PLUGINS=1 "DISCORD_NATIVE_PREPARED=$container_root/native-prepared" "DISCORD_NATIVE_RUNTIME=$container_root/runtime" "DISCORD_NATIVE_SQLITE_LIB=/tmp/discord-intermediate-gems/gems/extralite-bundle-3.1.1/lib" bundle exec rspec "$container_root/importer/native_spec.rb" --format progress --format json --out "$container_root/native-results.json"
  "$dv_bin" run --name "$agent" -- cat "$container_root/native-results.json" > "$scratch/native-results.json"
fi
python3 "$source/scripts/replay.py" --output "$scratch/chat-replay" --binary "$binary" --destination chat
"$dv_bin" copy "$scratch/chat-replay/bundle" "$agent:$container_root/chat-bundle"
"$dv_bin" run --name "$agent" -- env DISCORD_MIGRATION_SQLITE_LIB=/tmp/discord-index-gems/gems/sqlite3-2.9.6-x86_64-linux-gnu/lib LOAD_PLUGINS=1 "DISCORD_MIGRATION_PACKAGE_CHAT_BUNDLE=$container_root/chat-bundle" "DISCORD_MIGRATION_PACKAGE_CHAT_REPORT=$container_root/chat-report.json" bundle exec rspec "$container_root/importer/package_chat_spec.rb"
"$dv_bin" run --name "$agent" -- cat "$container_root/chat-report.json" > "$scratch/chat-report.json"
python3 - "$package" "$root" "$scratch" <<'PY'
import hashlib, json, sys
from pathlib import Path
package, root, output = map(Path, sys.argv[1:])
evidence = {'package_sha256': hashlib.file_digest(package.open('rb'), 'sha256').hexdigest(),
            'manifest': json.loads((root/'manifest.json').read_text()),
            'source_replay': json.loads((output/'replay/replay.json').read_text()),
            'target': json.loads((output/'target-report.json').read_text()),
            'intermediate_counts': json.loads((output/'converted/manifest.json').read_text())['counts'],
            'chat_source_replay': json.loads((output/'chat-replay/replay.json').read_text()),
            'chat_target': json.loads((output/'chat-report.json').read_text()),
            'rebuilt': False, 'live_discord': False}
if (output/'native-results.json').exists():
    evidence['native_loader'] = json.loads((output/'native-results.json').read_text())['summary']
(output/'evidence.json').write_text(json.dumps(evidence, indent=2)+'\n')
PY
printf 'Packaged workflow evidence: %s\n' "$scratch/evidence.json"
