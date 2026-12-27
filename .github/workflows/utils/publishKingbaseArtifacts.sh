#!/usr/bin/env bash
set -euo pipefail

artifacts=$(realpath "${1:?Artifacts directory is required}")
mirror=$(realpath "${2:?Mirror repository is required}")
revision=${3:?Engine revision is required}

if [[ ! "$revision" =~ ^[0-9a-f]{40}$ ]]; then
  echo 'Expected a full engine commit hash.' >&2
  exit 1
fi
if [[ "$(git -C "$mirror" rev-parse --show-toplevel)" != "$mirror" ]]; then
  echo 'Mirror directory must be the root of its own Git repository.' >&2
  exit 1
fi
if [[ -n "$(git -C "$mirror" status --porcelain)" ]]; then
  echo 'Mirror checkout must be clean before publishing.' >&2
  exit 1
fi

for platform in debian-openssl-3.0.x windows; do
  binaries=(schema-engine query-engine libquery_engine.so.node)
  if [[ "$platform" == windows ]]; then
    binaries=(schema-engine.exe query-engine.exe query_engine.dll.node)
  fi
  for binary in "${binaries[@]}"; do
    source_dir="$artifacts/$platform"
    destination="$mirror/all_commits/$revision/$platform"
    (
      cd "$source_dir"
      # Accept checksum files produced with Windows line endings.
      tr -d '\r' < "$binary.gz.sha256" | sha256sum -c -
      expected_hash=$(awk 'NR == 1 { print $1 }' "$binary.sha256")
      if [[ ! "$expected_hash" =~ ^[0-9a-f]{64}$ ]]; then
        echo "Invalid uncompressed checksum for $platform/$binary." >&2
        exit 1
      fi
      decoded_hash=$(gzip -dc "$binary.gz" | sha256sum)
      if [[ "${decoded_hash%% *}" != "$expected_hash" ]]; then
        echo "Uncompressed checksum mismatch for $platform/$binary." >&2
        exit 1
      fi
    )
    for file in "$binary.gz" "$binary.gz.sha256" "$binary.sha256"; do
      if [[ -e "$destination/$file" ]] && ! cmp -s "$source_dir/$file" "$destination/$file"; then
        echo "Refusing to replace published artifact: $revision/$platform/$file" >&2
        exit 1
      fi
    done
  done
done

for platform in debian-openssl-3.0.x windows; do
  binaries=(schema-engine query-engine libquery_engine.so.node)
  if [[ "$platform" == windows ]]; then
    binaries=(schema-engine.exe query-engine.exe query_engine.dll.node)
  fi
  destination="$mirror/all_commits/$revision/$platform"
  mkdir -p "$destination"
  for binary in "${binaries[@]}"; do
    for file in "$binary.gz" "$binary.gz.sha256" "$binary.sha256"; do
      cp "$artifacts/$platform/$file" "$destination/$file"
    done
  done
done

git -C "$mirror" add -- "all_commits/$revision"
if git -C "$mirror" diff --cached --quiet; then
  echo "Artifacts for $revision are already published."
  exit 0
fi
git -C "$mirror" -c user.name='github-actions[bot]' \
  -c user.email='41898282+github-actions[bot]@users.noreply.github.com' \
  commit -m "Publish Prisma 5 Kingbase Engines for $revision"

# The v7 workflow also writes to this mirror repository.
for attempt in 1 2 3; do
  if git -C "$mirror" push origin HEAD:main; then
    exit 0
  fi
  if [[ "$attempt" == 3 ]]; then
    exit 1
  fi
  git -C "$mirror" fetch origin main
  git -C "$mirror" -c user.name='github-actions[bot]' \
    -c user.email='41898282+github-actions[bot]@users.noreply.github.com' rebase origin/main
done
